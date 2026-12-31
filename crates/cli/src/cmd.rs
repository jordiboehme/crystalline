//! Implementations of the data and domain-management subcommands.
//!
//! Every one of these that touches the derived index reaches it through
//! [`reach_index`] and nowhere else: a running daemon owns the index file, so a
//! verb that opens the database on its own answers a person with a lock error
//! on exactly the machines the daemon is there to serve. `crates/cli/tests/knowledge/index_access.rs`
//! guards the rule.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use crystalline_core::config::{
    self, DatabaseBackend, DomainEntry, EmbeddingsConfig, GlobalConfig,
    registration::validate_domain_name,
};
use crystalline_core::names::NameTable;
use crystalline_core::text::plural;
use crystalline_core::time;
use crystalline_index::{
    ChunkParams, DomainKind, HostClaim, RebuildKind, Store, StoreLock, apply_scan,
    configured_model_id, download_local_model, provider_from_config, reindex_domains,
    resolve_forward_refs, run_embedding_pass, scan_domain,
};

/// The embeddings config to use: the configured one, or the local default.
pub(crate) fn embeddings_config(cfg: &GlobalConfig) -> EmbeddingsConfig {
    cfg.embeddings.clone().unwrap_or_else(|| EmbeddingsConfig {
        provider: "local".to_string(),
        model: crystalline_index::embed::DEFAULT_MODEL_ID.to_string(),
        endpoint: None,
        api_key_env: None,
        region: None,
        dimensions: None,
        background_requests_per_minute: None,
        acceleration: Default::default(),
    })
}

/// Chunk parameters fingerprinted for the active model, so chunks written at
/// sync time match the provider that later embeds them.
fn chunk_params(cfg: &GlobalConfig) -> ChunkParams {
    ChunkParams::for_model(configured_model_id(cfg.embeddings.as_ref()))
}

/// Build the provider and embed every chunk that needs it, printing one progress
/// line per batch to stderr.
async fn embed_pass(store: &dyn Store, cfg: &GlobalConfig) -> Result<()> {
    let ecfg = embeddings_config(cfg);
    // No engine here, so the setting is taken before the model loads.
    crystalline_index::device::set_acceleration_setting(cfg.acceleration_off());
    let provider = provider_from_config(&ecfg).await.map_err(|e| {
        anyhow!(
            "could not initialize the '{}' embedding provider: {e}",
            ecfg.provider
        )
    })?;
    let report = run_embedding_pass(store, provider.as_ref(), |done, total| {
        eprintln!("  embedding {done}/{total} chunks");
    })
    .await
    .map_err(|e| anyhow!("embedding failed: {e}"))?;
    if report.chunks == 0 {
        eprintln!("  embeddings already up to date");
    } else {
        eprintln!(
            "  embedded {} chunks in {} batches with model '{}'",
            report.chunks,
            report.batches,
            provider.model_id()
        );
    }
    Ok(())
}

/// Load the effective config through the service's single load chokepoint: the
/// config file resolved from the `--config` override, then `CRYSTALLINE_CONFIG`,
/// then the default global path, with the environment overlay parsed and
/// applied. Readers use `loaded.effective`; the file mutators (`domain add`,
/// `domain remove`) mutate `loaded.file` and save it back to `loaded.path`, so
/// no environment value ever bakes into `config.yaml`.
pub(crate) fn load(config_override: Option<&Path>) -> Result<crystalline_service::LoadedConfig> {
    let loaded = crystalline_service::overlay::load(config_override)?;
    // On Postgres no CLI path reads the keychain or the state folder for a
    // secret (spec section D).
    crystalline_service::keep_secrets_off_local_stores(&loaded.effective);
    Ok(loaded)
}

/// Resolve the index database path from an optional override.
pub(crate) fn db_path(override_path: Option<&Path>) -> Result<PathBuf> {
    match override_path {
        Some(p) => Ok(p.to_path_buf()),
        None => config::index_db_path()
            .map_err(|e| anyhow!("could not resolve the default database path: {e}")),
    }
}

// --- one way to reach the index -----------------------------------------------

/// How a verb wants the index opened when it opens one directly.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpenAs {
    /// A read. On the Turso backend an absent index file means nothing has
    /// been synced on this machine yet, and the verb answers that rather than
    /// creating an empty database to read no rows from.
    Read,
    /// A write. The index is created when it is not there yet.
    Write,
    /// `reindex --wipe`'s corruption-recovery open, which rebuilds a Turso
    /// database that will not open at all. Creates like [`OpenAs::Write`],
    /// and a no-op distinction on Postgres, which has no local file.
    Rebuild,
}

/// Where a CLI verb reached the index, and how.
pub(crate) enum IndexRoute {
    /// A running daemon owns the index and answered the verb's control
    /// request; this is its reply, in the daemon's own JSON.
    Daemon(serde_json::Value),
    /// No daemon was asked, or none answered, and the index opened here.
    Direct(Arc<StoreLock<dyn Store>>),
    /// There is no index on this machine yet, so there is nothing to read.
    /// Only an [`OpenAs::Read`] ever lands here; a write creates the file.
    Absent(PathBuf),
    /// There is an index and this command could not reach it: a daemon owns
    /// the file and answered nothing, or the open failed outright. The string
    /// says which, naming the daemon and a remedy, and carries the raw error
    /// at its end rather than on its own.
    Unreachable(String),
}

/// The one way a CLI verb reaches the index.
///
/// Ask a running daemon first, since on any machine with one the daemon owns
/// the index file and a second opener gets a lock error rather than an answer;
/// open the index directly when there is no daemon to ask; and where neither
/// is possible say so in words that name the daemon and the remedy, so that a
/// verb which can answer part of its question from configuration alone
/// degrades (see [`domain_list`]) and one which cannot refuses readably (see
/// [`index_unreachable`]).
///
/// `request` is the verb's ctl request, or `None` for a verb whose caller has
/// already asked the daemon under a different verb (`domain add`, which asks
/// for a sync of the one domain it just registered). An explicit `--db` or
/// `--config` override names an exact index the running daemon may not serve,
/// so it bypasses the daemon entirely; that is
/// [`crystalline_service::use_daemon`]'s rule and this is the only place the
/// CLI applies it to the index.
pub(crate) async fn reach_index(
    request: Option<serde_json::Value>,
    cfg: &mut GlobalConfig,
    config_override: Option<&Path>,
    db_override: Option<&Path>,
    open_as: OpenAs,
) -> Result<IndexRoute> {
    let bypassed = !crystalline_service::use_daemon(db_override, config_override);
    if !bypassed
        && let Some(request) = request
        && let Some(data) = crystalline_service::ctl_routed(request).await?
    {
        return Ok(IndexRoute::Daemon(data));
    }
    // Inside an app package the index is never opened here, not even for a
    // read or with an override outside AppData: the open would create a
    // private index and ownership record (see `ctl_routed`).
    if crystalline_service::runs_in::PackageContext::here().is_packaged() {
        bail!(crystalline_service::client::packaged_local_engine_refusal());
    }
    let db = db_path(db_override)?;
    let turso = backend_is_turso(cfg);
    if open_as == OpenAs::Read && turso && !db.exists() {
        return Ok(IndexRoute::Absent(db));
    }
    // Postgres has no local file, so naming one in a failure would point at a
    // path nothing lives at, and its advice would send a person to the wrong
    // place.
    let location = crystalline_service::instance::IndexLocation::of(cfg, &db);
    // On Postgres the database is claimed for this command first, or refused
    // with the owner's name when another instance has it (spec section L); a
    // read-only report never opens it there. A read hands the refusal on as
    // the reason it could not reach the index, so a listing still degrades;
    // a write fails with it as it is.
    match crystalline_service::open_store_for_command(cfg, db_override, open_as == OpenAs::Rebuild)
        .await
    {
        Ok(store) => {
            // With the configuration in the database, the domains this
            // command walks are the document's too: read under the claim the
            // open just took.
            if crystalline_service::overlay::config_mode(cfg)
                == crystalline_service::overlay::ConfigMode::Document
            {
                *cfg = crystalline_service::claim::owned_config(config_override)
                    .await?
                    .effective;
            }
            Ok(IndexRoute::Direct(store))
        }
        Err(e) if crystalline_service::claim::refused_by_cli_rule(&e) => match open_as {
            OpenAs::Read => Ok(IndexRoute::Unreachable(e.to_string())),
            OpenAs::Write | OpenAs::Rebuild => Err(e),
        },
        Err(e) => Ok(IndexRoute::Unreachable(
            crystalline_service::instance::index_unreachable_words(
                &location,
                &e.to_string(),
                bypassed,
            ),
        )),
    }
}

/// The "ownership and durable state" block of `cfg` for `status` and
/// `doctor`: its lines and its JSON. Only on Postgres; Turso has no block.
/// Read from the owner row, never from the store (a report opens nothing).
/// `role` is what the caller knows of the instance it talked to.
pub(crate) async fn durable_state_block(
    cfg: &GlobalConfig,
    role: &str,
    config_path: Option<&Path>,
) -> Option<(Vec<String>, serde_json::Value)> {
    #[cfg(feature = "postgres")]
    {
        let report =
            crystalline_service::durable::durable_state_for_command(cfg, role, config_path).await?;
        Some((report.block_lines(), report.to_json()))
    }
    #[cfg(not(feature = "postgres"))]
    {
        let _ = (cfg, role, config_path);
        None
    }
}

/// Print a block from [`durable_state_block`] under its heading.
pub(crate) fn print_durable_state(lines: &[String]) {
    println!("Ownership and durable state:");
    for line in lines {
        println!("  {line}");
    }
}

/// The words a listing uses when the daemon it asked answered badly: an error
/// envelope, or a reply that did not arrive whole. Its own sentence rather
/// than the shared lock wording in
/// [`crystalline_service::instance::words_for_holder`], because nothing here
/// is about a lock: the daemon is reachable and the answer is not usable.
fn daemon_answered_badly(what: &str, error: &str) -> String {
    format!(
        "the running Crystalline daemon answered {what} with an error instead of the counts. Look at it with: crystalline doctor --fix, or stop it with: crystalline ctl shutdown and run this again. The daemon reported: {error}"
    )
}

/// The words a listing uses when it never reached a daemon at all: the only
/// other way [`reach_index`] fails is [`db_path`], which resolves the default
/// database location and fails on a home directory it cannot read. Its own
/// sentence rather than [`daemon_answered_badly`]'s, because that one asserts a
/// daemon answered, and sending somebody to `crystalline ctl shutdown` over a
/// failed path resolution points at the wrong machine entirely.
fn listing_not_reached(what: &str, error: &str) -> String {
    format!(
        "{what} could not reach the index, so the per-domain counts are missing. Look at this machine's configuration with: crystalline doctor. The failure was: {error}"
    )
}

/// The opened store a verb needs, or the error it fails with. Total over
/// every route, so no caller has to write a panicking arm for a variant its
/// own call cannot produce: a verb that sent no ctl request never sees
/// `Daemon`, and one whose dispatch already rendered the daemon's reply never
/// reaches here with it, but a future caller that does gets a sentence rather
/// than a crash.
pub(crate) fn local_store(route: IndexRoute, verb: &str) -> Result<Arc<StoreLock<dyn Store>>> {
    match route {
        IndexRoute::Direct(store) => Ok(store),
        IndexRoute::Absent(db) => Err(index_absent(verb, &db)),
        IndexRoute::Unreachable(why) => Err(index_unreachable(verb, &why)),
        IndexRoute::Daemon(_) => Err(index_unreachable(
            verb,
            "a running Crystalline daemon answered a request this command does not know how to read. Look at it with: crystalline doctor --fix",
        )),
    }
}

/// The error a verb fails with when it needs the index and
/// [`reach_index`] could not reach it. One wording for every verb, so a
/// person meets the same sentence wherever they hit the same state.
pub(crate) fn index_unreachable(verb: &str, reason: &str) -> anyhow::Error {
    anyhow!("`crystalline {verb}` needs the index and could not reach it: {reason}")
}

/// The error a verb fails with when there is no index on this machine at all
/// and it has nothing to answer from.
pub(crate) fn index_absent(verb: &str, db: &Path) -> anyhow::Error {
    anyhow!(
        "`crystalline {verb}` needs the index and there is none at {} yet: nothing has been synced on this machine. Run: crystalline sync",
        db.display()
    )
}

/// Whether the effective backend is the local Turso file (so an absent file
/// means "no index yet"). Postgres has no local file and is always opened.
pub(crate) fn backend_is_turso(cfg: &GlobalConfig) -> bool {
    cfg.database().backend == DatabaseBackend::Turso
}

/// The absolute, tilde-expanded filesystem root a file domain points at, or
/// `None` for a virtual domain (which has no path).
pub(crate) fn resolve_domain_path(entry: &DomainEntry) -> Option<PathBuf> {
    entry.file_path().filter(|_| !entry.is_virtual())
}

// --- relative time -------------------------------------------------------------

/// Bucket a duration in seconds into a compact human string: `42s`, `12m`,
/// `3h` or `4d`. The single-unit sibling of `main.rs`'s `format_uptime`
/// (which keeps its own `3h07m` minute precision for a live daemon's "up"
/// line); this is the coarser granularity a "how long ago" reading wants.
pub(crate) fn humanize_duration(secs: u64) -> String {
    if secs >= 86_400 {
        format!("{}d", secs / 86_400)
    } else if secs >= 3_600 {
        format!("{}h", secs / 3_600)
    } else if secs >= 60 {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

/// Render an ISO-8601 timestamp as `<duration> ago` for human output
/// (`5m ago`, `2h ago`, `3d ago`). Used for `status`'s last-sync column, the
/// domain list's host heartbeat and `origin status`'s last-checked line - every
/// place a raw timestamp reads worse to a person than how long ago it was.
/// Falls back to the value unchanged when it does not parse as a timestamp,
/// or names a future instant (clock skew, a deliberately future value, where
/// "ago" would mislead), so a caller can pass any string straight through
/// without an `Option` dance. `--json` output always keeps the raw ISO
/// string; this is for human rendering only.
pub(crate) fn relative_time(value: &str) -> String {
    let Some(parsed) = time::parse_rfc3339(value) else {
        return value.to_string();
    };
    let secs = time::now().since(parsed.stamp()).num_seconds();
    if secs < 0 {
        return value.to_string();
    }
    format!("{} ago", humanize_duration(secs as u64))
}

// --- domain init -------------------------------------------------------------

/// Scaffold a MANIFEST.md at a domain root if one is absent. Never touches the
/// global config.
pub fn domain_init(path: &Path, name: Option<&str>, json: bool) -> Result<()> {
    if let Some(n) = name {
        validate_domain_name(n).map_err(|e| anyhow!(e))?;
    }
    std::fs::create_dir_all(path)
        .with_context(|| format!("creating domain directory {}", path.display()))?;
    let manifest = path.join("MANIFEST.md");
    let domain_name = name
        .map(str::to_string)
        .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "domain".to_string());

    let created = if manifest.exists() {
        false
    } else {
        let today = time::today_utc().ymd();
        std::fs::write(
            &manifest,
            crystalline_core::manifest_template(&domain_name, &today),
        )
        .with_context(|| format!("writing {}", manifest.display()))?;
        true
    };

    if json {
        println!(
            "{}",
            serde_json::json!({
                "manifest": manifest.display().to_string(),
                "created": created,
                "name": domain_name,
            })
        );
    } else if created {
        println!("Scaffolded {}", manifest.display());
        println!(
            "Edit the Scope and When to Use sections, then run: crystalline domain add {domain_name} {}",
            path.display()
        );
    } else {
        println!("MANIFEST.md already exists at {}", manifest.display());
    }
    Ok(())
}

// --- domain add --------------------------------------------------------------

/// Register a domain in the global config. Refuses without a MANIFEST.md.
/// Indexing is a separate step (see [`sync_domain_direct`]) so the
/// daemon-dispatch decision stays in `main.rs`, alongside `sync` and
/// `reindex`'s own dispatch.
///
/// Returns the name it registered under, the canonicalized domain root,
/// whether an existing registration was adopted rather than written, and -
/// when a MANIFEST-declared name collided with one already registered
/// elsewhere and had to step to a fresh one - that shadowed canonical name,
/// for the caller to mention.
///
/// **`name` given**: today's flow. An absent `path` defaults to
/// `<domains_root>/<name>` through [`crystalline_service::default_domain_folder`],
/// the same placement rule the MCP `add_domain` tool's local-domain path uses
/// (`Engine::domain_add_local`), so both entry points agree on where an
/// unrooted domain ends up. A name already registered to this folder is
/// adopted as it is (origin, provision and review untouched, `name_origin`
/// included); one registered elsewhere, or as a virtual domain, is refused
/// naming what holds it; only a new name is checked against the naming
/// rules and recorded `name_origin: explicit` - so a name registered before
/// that field existed can still be re-added.
///
/// **`name` absent**: `path` is required - there is neither a repository nor
/// a given name to place a default folder under. The folder's existing
/// registration is adopted by its canonical root, whichever name it holds;
/// otherwise the name comes from
/// [`crystalline_core::config::registration::choose_domain_name`]: the
/// MANIFEST's own `domain_name` (stepped with a numeric suffix when
/// something else here already answers to it), else the folder's basename
/// run through [`crystalline_core::config::registration::derive_domain_name`] -
/// checked, either way, against every name and MANIFEST-declared spelling
/// this machine's config already holds ([`build_name_table`]), one shared
/// "taken" rule with the engine's own registration.
///
/// **The MANIFEST write-back only ever happens for a genuinely new
/// registration** (the `Register` arm of each branch above, never `Adopt`):
/// there the entry is always fresh - no origin, no review - and the name
/// has just been validated or derived, so [`crystalline_core::config::registration::needs_manifest_write_back`]
/// can only ever say yes when the MANIFEST does not already declare it. An
/// ADOPTED entry is left alone even when it declares no name and would
/// otherwise qualify: it may be a team domain (writing there directly would
/// bypass the pull it shares changes through) or a review-mode domain
/// (a raw write bypasses the draft it is owed) or simply a grandfathered
/// name this path never validated (writing it into the MANIFEST could plant
/// an invalid `domain_name`). The engine's own `write_back_domain_name`
/// affords itself the broader, unconditional best effort because it always
/// goes through `apply_source_edit`, which already routes a team or
/// review-mode domain to a draft; this path has no engine and writes raw
/// bytes, so it only ever does that to an entry it just created itself.
/// Best effort even there: a MANIFEST write that fails after the
/// registration already landed is logged, not propagated, since undoing a
/// registration that already saved would tell the caller their `domain add`
/// failed when it did not.
pub(crate) fn domain_add_register(
    name: Option<&str>,
    path: Option<&Path>,
    config_override: Option<&Path>,
) -> Result<(String, PathBuf, bool, Option<String>)> {
    let kept = crate::kept::root().ok();
    let state = crystalline_core::config::state_dir().ok();
    let done = crystalline_service::registration::register_file_domain(
        name,
        path,
        config_override,
        kept.as_deref(),
        state.as_deref(),
    )?;
    print_notes(&done.notes);
    let root = done
        .root
        .ok_or_else(|| anyhow!("the registration of '{}' named no folder", done.name))?;
    Ok((done.name, root, done.adopted, done.shadowed))
}

/// Print a registration's notes to stderr, where they always went.
pub(crate) fn print_notes(notes: &[String]) {
    for note in notes {
        eprintln!("{note}");
    }
}

pub(crate) use crystalline_service::registration::{build_name_table, existing_file_domain_at};

/// Whether `domain add` registers through the daemon's `domain_register`
/// ctl command instead of writing the config itself: inside an app package
/// (Claude Desktop's on Windows), where a new file under AppData lands in
/// the package's private copy, and only without a `--config` or `--db`
/// override, which names an exact file the daemon does not serve. Outside
/// a package the registration stays local, as it always was.
pub(crate) fn registers_through_daemon(db: Option<&Path>, config: Option<&Path>) -> bool {
    crystalline_service::runs_in::PackageContext::here().is_packaged()
        && crystalline_service::use_daemon(db, config)
}

/// The `domain_register` ctl request for a `kind` (`file` or `virtual`)
/// registration. A path is made absolute against this process's folder
/// first: the daemon works in a folder of its own.
pub(crate) fn register_request(
    kind: &str,
    name: Option<&str>,
    path: Option<&Path>,
) -> Result<serde_json::Value> {
    let path = path
        .map(|p| {
            std::path::absolute(p).map_err(|e| anyhow!("could not resolve {}: {e}", p.display()))
        })
        .transpose()?;
    Ok(serde_json::json!({
        "v": 1,
        "cmd": "domain_register",
        "kind": kind,
        "name": name,
        "path": path.map(|p| p.to_string_lossy().into_owned()),
    }))
}

/// Register through the daemon (see [`registers_through_daemon`]) and
/// print the registration's notes, as the local path does.
pub(crate) async fn register_through_daemon(
    kind: &str,
    name: Option<&str>,
    path: Option<&Path>,
) -> Result<crystalline_service::registration::Registered> {
    let request = register_request(kind, name, path)?;
    let data = crystalline_service::ctl_routed(request)
        .await
        .map_err(|e| crystalline_service::client::older_daemon_words(e, "domain_register"))?
        .ok_or_else(|| anyhow!("no Crystalline daemon answered the registration"))?;
    let done: crystalline_service::registration::Registered = serde_json::from_value(data)
        .map_err(|e| anyhow!("could not read the daemon's registration answer: {e}"))?;
    print_notes(&done.notes);
    Ok(done)
}

/// `domain add`'s registration when the configuration lives in the
/// database: over the daemon when one answers, else under this command's
/// claim on the database (see [`crystalline_service::register_in_document`]),
/// with the notes printed as the local path prints them. `None` in file
/// mode.
pub(crate) async fn register_in_document(
    kind: &str,
    name: Option<&str>,
    path: Option<&Path>,
    db: Option<&Path>,
    config_override: Option<&Path>,
) -> Result<Option<crystalline_service::registration::Registered>> {
    let kept = crate::kept::root().ok();
    let state = crystalline_core::config::state_dir().ok();
    let done = crystalline_service::register_in_document(
        kind,
        name,
        path,
        db,
        config_override,
        kept.as_deref(),
        state.as_deref(),
    )
    .await?;
    if let Some(done) = &done {
        print_notes(&done.notes);
    }
    Ok(done)
}

/// Register a virtual domain in the global config (database-backed, no path).
/// Returns the MANIFEST markdown to scaffold into the database and whether an
/// existing registration of this name was adopted rather than written. The
/// rules are [`crystalline_service::registration::register_virtual_domain`]'s.
pub(crate) fn domain_add_register_virtual(
    name: &str,
    config_override: Option<&Path>,
) -> Result<(String, bool)> {
    let kept = crate::kept::root().ok();
    let state = crystalline_core::config::state_dir().ok();
    let done = crystalline_service::registration::register_virtual_domain(
        name,
        config_override,
        kept.as_deref(),
        state.as_deref(),
    )?;
    print_notes(&done.notes);
    Ok((done.manifest.unwrap_or_default(), done.adopted))
}

/// Print the `domain add --virtual` result.
pub(crate) fn print_domain_add_virtual(
    name: &str,
    adopted: bool,
    scaffold: &serde_json::Value,
    json: bool,
) {
    if json {
        println!(
            "{}",
            serde_json::json!({
                "registered": name,
                "kind": "virtual",
                "adopted": adopted,
                "manifest": scaffold,
            })
        );
    } else {
        if adopted {
            println!("Virtual domain '{name}' was already registered (database-backed, no files)");
        } else {
            println!("Registered virtual domain '{name}' (database-backed, no files)");
        }
        let created = scaffold
            .get("created")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if created {
            println!("Scaffolded MANIFEST.md into the database");
        } else {
            println!("MANIFEST.md already present in the database");
        }
        println!("Capture engrams with: crystalline write {name} \"<title>\" --content \"...\"");
    }
}

/// Sync a single, just-registered domain directly and return its report.
/// Parse failures in individual files land in the report's `failed` list
/// rather than aborting; only a harder error (the index cannot be reached,
/// the transaction fails) is propagated.
///
/// Reaches the index with no ctl request of its own: `domain add`'s dispatch
/// has already asked the daemon to sync this one domain and only falls through
/// to here when none answered, so asking a second time would ask the same
/// question twice.
pub(crate) async fn sync_domain_direct(
    name: &str,
    root: &Path,
    config_override: Option<&Path>,
    db_override: Option<&Path>,
) -> Result<crystalline_index::SyncReport> {
    let mut cfg = load(config_override)?.effective;
    let route = reach_index(None, &mut cfg, config_override, db_override, OpenAs::Write).await?;
    let store = local_store(route, "domain add")?;
    let params = chunk_params(&cfg);
    let host = DirectHost::of(&store, &cfg).await?;
    let mut claimed = Vec::new();
    let applied = async {
        // First lock window: resolve the domain id, claim the host lock on a
        // shared database and snapshot its stamps. The scan then runs with no
        // lock held; the second window applies transactionally.
        let (domain, snapshot) = {
            let store = store.lock().await;
            let domain = store
                .upsert_domain(name, Some(&root.to_string_lossy()), DomainKind::File)
                .await?;
            if let Some(host) = &host {
                match host.claim(&*store, domain, false).await? {
                    DirectClaim::Taken(lease) => claimed.push((domain, lease)),
                    DirectClaim::Refused(holder) => bail!(direct_host_refusal(name, &holder)),
                }
            }
            let snapshot = store.file_stamps(domain).await?;
            (domain, snapshot)
        };
        let mut scan = scan_domain(name, root, snapshot, &params, false).await?;
        if let Some(host) = &host {
            scan.walked_by(&host.instance_id);
        }
        let mut report = {
            let store = store.lock().await;
            apply_scan(&*store, domain, scan).await
        }
        .map_err(|e| anyhow!("sync of '{name}' failed: {e}"))?;
        let mut reparsed = crystalline_index::SyncReport::default();
        direct_reparse(&store, name, domain, Some(root), &params, host.as_ref())
            .await
            .run(&mut reparsed)
            .await
            .map_err(|e| anyhow!("sync of '{name}' failed: {e}"))?;
        report.add_reparse(reparsed);
        Ok(report)
    }
    .await;
    if let Some(host) = &host {
        host.release(&store, &claimed).await;
    }
    applied
}

/// The reparse a sync without a daemon runs after a parser change, `root` the
/// folder of a file domain. It does nothing where the rows are this parser's.
async fn direct_reparse<'a>(
    store: &'a Arc<StoreLock<dyn Store>>,
    name: &'a str,
    domain: crystalline_index::DomainId,
    root: Option<&'a Path>,
    chunk_params: &'a crystalline_index::ChunkParams,
    host: Option<&'a DirectHost>,
) -> crystalline_index::Reparse<'a, dyn Store> {
    crystalline_index::Reparse {
        store: crystalline_index::ReparseStore::locked(&**store).await,
        name,
        domain,
        root,
        chunk_params,
        walker: root.and(host).map(|host| host.instance_id.as_str()),
    }
}

/// Say what a finished reparse did, the way a sync without a daemon says it.
fn print_reparsed(name: &str, run: crystalline_index::Reparsed) {
    println!(
        "reparsed {} of '{name}' after a parser change, {} rewritten",
        plural(run.checked, "engram", "engrams"),
        run.rewritten
    );
}

/// The host lock a sync without a daemon takes on a shared database, as
/// this machine's instance: the id this machine's daemon claims under too,
/// so a daemon and a one-shot command here are one instance to the lock
/// and to the host move it marks. `None` off a shared database, where one
/// instance owns the index and nothing is claimed.
///
/// A one-shot command sends no heartbeat, so it releases the locks it took
/// when its walk is done: the domain row keeps this instance as the last
/// host, and this machine's daemon claims the free lock again without
/// marking a move. A lock this instance already held live before the
/// claim is this machine's running daemon's (a sync with `--db` or
/// `--config` runs here even while one runs) or another command's: the
/// release hands it back to that claim instead of deleting it.
pub(crate) struct DirectHost {
    instance_id: String,
    /// This machine's name for people, recorded as the lock's label.
    name: String,
    stale_secs: i64,
}

impl DirectHost {
    pub(crate) async fn of(
        store: &Arc<StoreLock<dyn Store>>,
        cfg: &GlobalConfig,
    ) -> Result<Option<DirectHost>> {
        if !store.lock().await.shares_database() {
            return Ok(None);
        }
        let instance_id = crystalline_core::config::read_or_create_instance_id()
            .map_err(|e| anyhow!("could not read this machine's instance id: {e}"))?;
        let name = cfg.instance_name().unwrap_or_default();
        Ok(Some(DirectHost {
            instance_id,
            name,
            stale_secs: crystalline_index::stale_secs(),
        }))
    }

    /// Claim `domain` as the daemon's sync claims it, marking a host move
    /// when the domain comes from another instance or from none known.
    pub(crate) async fn claim(
        &self,
        store: &dyn Store,
        domain: crystalline_index::DomainId,
        take_over: bool,
    ) -> Result<DirectClaim> {
        let (now, stale_before) = crystalline_index::claim_window(self.stale_secs);
        let claimed = crystalline_index::claim_host_marking_moves(
            store,
            domain,
            &self.instance_id,
            &self.name,
            &now,
            &stale_before,
            take_over,
        )
        .await?;
        Ok(match (claimed.lease(), claimed.claim) {
            (Some(lease), _) => DirectClaim::Taken(lease),
            (None, HostClaim::HeldByOther(holder)) => DirectClaim::Refused(holder),
            (None, HostClaim::Acquired { .. }) => unreachable!("an acquired claim has a lease"),
        })
    }

    /// Give back the locks this command took, each through its lease: a
    /// lock a later claim under this id took (this machine's daemon, another
    /// command) stays, and one this command took from such a live claim is
    /// handed back to it. Best effort: a lock left behind goes stale and is
    /// taken over by the next claim.
    pub(crate) async fn release(
        &self,
        store: &Arc<StoreLock<dyn Store>>,
        leases: &[(crystalline_index::DomainId, crystalline_index::HostLease)],
    ) {
        let store = store.lock().await;
        for (domain, lease) in leases {
            if let Err(e) =
                crystalline_index::give_back(&*store, *domain, &self.instance_id, lease).await
            {
                tracing::debug!("could not release a host lock after the sync: {e}");
            }
        }
    }
}

/// The daemonless reindex's per-domain business on a shared database: the
/// claim [`DirectHost`] makes for a sync, with the same refusal and the same
/// release. Off a shared database (`host` is `None`) it claims nothing.
struct DirectReindexHooks<'a> {
    host: Option<&'a DirectHost>,
    /// The locks this run took and gives back when it is done.
    claimed: std::sync::Mutex<Vec<(crystalline_index::DomainId, crystalline_index::HostLease)>>,
}

#[async_trait::async_trait]
impl crystalline_index::ReindexHooks for DirectReindexHooks<'_> {
    async fn before_domain(
        &self,
        store: &dyn Store,
        name: &str,
        root: &Path,
    ) -> crystalline_index::Result<bool> {
        let Some(host) = self.host else {
            return Ok(true);
        };
        let domain = store
            .upsert_domain(name, Some(&root.to_string_lossy()), DomainKind::File)
            .await?;
        let claim = host
            .claim(store, domain, false)
            .await
            .map_err(|e| crystalline_index::IndexError::db(e.to_string()))?;
        match claim {
            DirectClaim::Taken(lease) => {
                self.claimed.lock().unwrap().push((domain, lease));
                Ok(true)
            }
            DirectClaim::Refused(holder) => {
                eprintln!("skipped: {}", direct_host_refusal(name, &holder));
                Ok(false)
            }
        }
    }

    async fn not_applied(&self, _name: &str, why: &str, _host_lost: bool) {
        eprintln!("skipped: {why}");
    }

    fn walker(&self) -> Option<String> {
        self.host.map(|host| host.instance_id.clone())
    }
}

/// What [`DirectHost::claim`] found.
pub(crate) enum DirectClaim {
    /// This instance holds the lock, under this lease, which the command
    /// gives back after its walk ([`DirectHost::release`]).
    Taken(crystalline_index::HostLease),
    /// Another live instance hosts the domain.
    Refused(crystalline_index::DomainHost),
}

/// Why a sync without a daemon leaves `name` alone: another live instance
/// hosts it on this shared database.
pub(crate) fn direct_host_refusal(name: &str, holder: &crystalline_index::DomainHost) -> String {
    format!(
        "domain '{name}' is hosted by {} (last heartbeat {}); run crystalline sync --domain {name} --take-over, or run this on the host",
        holder.label, holder.heartbeat_at
    )
}

/// Print `domain add`'s combined registration-and-index output. `shadowed`
/// is the MANIFEST-declared canonical name a nameless add had to step away
/// from because it was already taken here, when that happened.
pub(crate) fn print_domain_add(
    name: &str,
    path: &Path,
    adopted: bool,
    shadowed: Option<&str>,
    report: &crystalline_index::SyncReport,
    json: bool,
) {
    if json {
        let mut value = serde_json::json!({
            "registered": name,
            "path": path.display().to_string(),
            "adopted": adopted,
            "synced": true,
            "sync": report,
        });
        if let Some(shadowed) = shadowed {
            value["note"] =
                serde_json::json!(crystalline_core::names::shadowed_note(shadowed, name));
        }
        println!("{value}");
    } else {
        if adopted {
            println!(
                "Domain '{name}' was already registered at {}",
                path.display()
            );
        } else {
            println!("Registered domain '{name}' at {}", path.display());
        }
        if let Some(shadowed) = shadowed {
            println!("{}", crystalline_core::names::shadowed_note(shadowed, name));
        }
        print_report(report);
    }
}

/// Print `domain add --no-sync`'s registration-only output. `shadowed` is
/// [`print_domain_add`]'s note input, unchanged.
pub(crate) fn print_domain_add_no_sync(
    name: &str,
    path: &Path,
    adopted: bool,
    shadowed: Option<&str>,
    json: bool,
) {
    if json {
        let mut value = serde_json::json!({
            "registered": name,
            "path": path.display().to_string(),
            "adopted": adopted,
            "synced": false,
        });
        if let Some(shadowed) = shadowed {
            value["note"] =
                serde_json::json!(crystalline_core::names::shadowed_note(shadowed, name));
        }
        println!("{value}");
    } else {
        if adopted {
            println!(
                "Domain '{name}' was already registered at {}",
                path.display()
            );
        } else {
            println!("Registered domain '{name}' at {}", path.display());
        }
        if let Some(shadowed) = shadowed {
            println!("{}", crystalline_core::names::shadowed_note(shadowed, name));
        }
        println!(
            "Not synced (--no-sync). A running daemon indexes it soon; without one run: crystalline sync --domain {name}"
        );
    }
}

// --- domain add --origin ------------------------------------------------------

/// Parses a `domain add --origin owner/repo[/subpath...]` value into
/// `(owner/repo, subpath)`. A thin `anyhow` wrapper over the shared
/// [`crystalline_service::parse_origin_spec`] the environment overlay also
/// parses origins through, so the CLI flag and `CRYSTALLINE_DOMAIN_*_ORIGIN`
/// agree on the grammar; the `--origin` framing is re-attached here.
pub(crate) fn parse_origin_spec(spec: &str) -> Result<(String, Option<String>)> {
    crystalline_service::parse_origin_spec(spec).map_err(|e| anyhow!("--origin {e}"))
}

/// Validates the `owner/name` [`parse_origin_spec`] read out of `--origin`,
/// through the same check the JSON API's team-domain create and
/// domain-name peek use and the `add_domain` MCP tool checks before it asks
/// the engine (`crystalline_remote::validate_repo`), so a malformed repo
/// answers the same one refusal wherever a caller catches it.
pub(crate) fn validate_origin_repo(repo: &str) -> Result<()> {
    crystalline_remote::validate_repo(repo).map_err(|e| anyhow!("--origin {e}"))
}

/// [`validate_origin_repo`], for the optional subpath half of `--origin`.
pub(crate) fn validate_origin_path(path: &str) -> Result<()> {
    crystalline_remote::validate_repo_path(path).map_err(|e| anyhow!("--origin {e}"))
}

/// Resolves `path` to an absolute path against the current directory,
/// without requiring it to exist (`std::fs::canonicalize` refuses a path
/// that is not there yet, which is exactly the common case for a team
/// domain's destination folder before it has been downloaded into).
pub(crate) fn absolute_path(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let cwd = std::env::current_dir().context("resolving the current directory")?;
    Ok(cwd.join(path))
}

/// Print `domain add --origin`'s result: the connected team domain, its
/// root, how many engrams it holds and the base commit it is synced to.
/// For a target adopted in place, also how many local files were kept as
/// local changes against the origin.
pub(crate) fn print_origin_add(repo: &str, data: &serde_json::Value, json: bool) {
    if json {
        println!("{data}");
        return;
    }
    if data["already_connected"].as_bool().unwrap_or(false) {
        let name = data["domain"].as_str().unwrap_or("");
        println!("Domain '{name}' is already connected to {repo}");
        println!("  root: {}", data["root"].as_str().unwrap_or(""));
        println!(
            "  {} engrams at {}",
            data["engrams"].as_u64().unwrap_or(0),
            data["base_commit"].as_str().unwrap_or("")
        );
        return;
    }
    let name = data["domain"].as_str().unwrap_or("");
    println!("Connected team domain '{name}' to {repo}");
    // The name the repository's MANIFEST declares was already taken here, so
    // the domain stepped to another one: said plainly, in the engine's words.
    if let Some(note) = data["note"].as_str() {
        println!("  {note}");
    }
    println!("  root: {}", data["root"].as_str().unwrap_or(""));
    println!(
        "  {} engrams at {}",
        data["engrams"].as_u64().unwrap_or(0),
        data["base_commit"].as_str().unwrap_or("")
    );
    // Who may read it, on an instance with a GitHub App.
    match data["readers"].as_str() {
        Some("private") => println!("  readers: only people with access on GitHub"),
        Some("shared") => println!("  readers: everyone signed in"),
        _ => {}
    }
    if let Some(note) = data["readers_note"].as_str() {
        println!("  {note}");
    }
    if data["adopted"].as_bool().unwrap_or(false) {
        let changes = data["local_changes"].as_u64().unwrap_or(0);
        println!(
            "  connected in place: existing files kept, {} added from the origin",
            data["files_added"].as_u64().unwrap_or(0)
        );
        if changes > 0 {
            println!(
                "  {} from the origin, ready to share or update",
                plural(changes as usize, "local file differs", "local files differ")
            );
        }
    }
    println!("Run: crystalline origin status --domain {name}");
}

// --- origin share, withdraw and resolve ---------------------------------------

/// What a draft's conflict is, in plain words, for a line about it: `None`
/// for a conflict of the folder, which carries no `draft: true`.
pub(crate) fn draft_kind_words(conflict: &serde_json::Value) -> Option<String> {
    if conflict["draft"] != true {
        return None;
    }
    let file = conflict["file"] == true;
    let words = match conflict["kind"].as_str().unwrap_or("") {
        "EditEdit" if file => "you and the team both changed this file".to_string(),
        "EditEdit" => match conflict["moved_from"].as_str() {
            Some(from) => format!("you moved it from {from}, and the team changed it"),
            None => "you and the team changed the same lines".to_string(),
        },
        "EditDelete" => "you changed it, the team deleted it".to_string(),
        "DeleteEdit" => "you deleted it, the team changed it".to_string(),
        "AddAdd" if file => "you and the team both have a file here".to_string(),
        "AddAdd" => "you and the team both have a file here, with different text".to_string(),
        "UnknownStart" if file => {
            "an older draft of this file; keep yours or take the team's".to_string()
        }
        "UnknownStart" => "a draft from an older version; compare the two texts".to_string(),
        "AddressTaken" => format!(
            "the team's file {} now uses the same address",
            conflict["other"].as_str().unwrap_or("")
        ),
        other => other.to_string(),
    };
    // Under an address clash the page itself may have changed on the team's
    // side too, which a new address does not settle.
    let page = match conflict["page_kind"].as_str() {
        None => "",
        Some("EditDelete") => {
            "; the team also deleted the page, which a new address does not settle"
        }
        Some("UnknownStart") => {
            "; we cannot tell what the team changed in the page since your draft started"
        }
        Some(_) => "; the team also changed the page itself, which a new address does not settle",
    };
    Some(format!("{words}{page}"))
}

/// The lines `origin update` and `origin status` print about the caller's own
/// drafts in one domain: each draft that took the team's change, and why her
/// conflicts could not be listed when they could not.
pub(crate) fn own_draft_lines(domain: &serde_json::Value) -> Vec<String> {
    let mut lines = Vec::new();
    for path in domain["drafts_merged"].as_array().into_iter().flatten() {
        lines.push(format!(
            "  merged into your draft: {}",
            path.as_str().unwrap_or("")
        ));
    }
    if let Some(sentence) = domain["conflicts_unreadable_reason"].as_str() {
        lines.push(format!("  {sentence}"));
    }
    lines
}

/// The line `origin update` prints for one conflict of `name`: how to compare
/// and the ways out for a draft, the resolve command for the folder's own.
pub(crate) fn update_conflict_lines(name: &str, conflict: &serde_json::Value) -> Vec<String> {
    let path = conflict["path"].as_str().unwrap_or("");
    let Some(words) = draft_kind_words(conflict) else {
        return vec![format!(
            "  conflict: {path} (resolve with: crystalline origin resolve {name} {path} --keep mine|theirs)"
        )];
    };
    let first = if conflict["kind"] == "AddressTaken" {
        // Keep mine is refused here: two pages cannot share one address.
        format!(
            "  conflict: {path} (compare: crystalline origin diff {name} --path {path}; resolve: crystalline origin resolve {name} {path} --keep theirs, or --content-file <f> with another address)"
        )
    } else if conflict["file"] == true {
        format!(
            "  conflict: {path} (a file: resolve: crystalline origin resolve {name} {path} --keep mine|theirs)"
        )
    } else {
        format!(
            "  conflict: {path} (compare: crystalline origin diff {name} --path {path}; resolve: crystalline origin resolve {name} {path} --keep mine|theirs, or --content-file <f>)"
        )
    };
    vec![first, format!("    {words}")]
}

/// Print `origin share`'s result: the proposal URL and change summary when
/// one was opened or an already-open one was updated in place, the friendly
/// "nothing to share" line when the team already has everything the domain
/// knows, the refusal when a reviewer amended the proposal's branch, or
/// (when conflicts are still pending) every conflicting path plus a pointer
/// at `origin resolve`. A proposal that stands in a chain of two or more open
/// layers also says where it sits, through [`stack_line`]; a share that also
/// carried refreshed folder listings says so in one line of its own, through
/// [`change_count_lines`]. A direct domain's commit is reported with its
/// branch and page (`committed`). A share that fell back to a proposal, or a
/// direct commit that works again, adds the receipt's `note` under its first
/// line. The three direct refusals are reported too: a proposal still open
/// (the sharer's own, or another person's), a branch whose rules refuse the
/// commit, a branch that moved twice.
pub(crate) fn print_origin_share(domain: &str, data: &serde_json::Value, json: bool) {
    if json {
        println!("{data}");
        return;
    }
    for line in origin_share_lines(domain, data) {
        println!("{line}");
    }
}

/// The lines [`print_origin_share`] prints, built rather than printed so the
/// wording of every outcome is a unit test rather than a subprocess.
pub(crate) fn origin_share_lines(domain: &str, data: &serde_json::Value) -> Vec<String> {
    let empty = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    match data["outcome"].as_str().unwrap_or("") {
        "proposed" => {
            lines.push(format!(
                "Opened proposal: {}",
                data["url"].as_str().unwrap_or("")
            ));
            if let Some(note) = data["note"].as_str() {
                lines.push(format!("  {note}"));
            }
            if let Some(summary) = data["summary"].as_str() {
                lines.push(format!("  {summary}"));
            }
            lines.extend(change_count_lines(data));
            if let Some(line) = stack_line(data) {
                lines.push(format!("  {line}"));
            }
            lines.extend(skipped_large_lines(&data["skipped_large"]));
        }
        "updated" => {
            let prop = &data["proposal"];
            // A note on an update says the team merged the proposal while the
            // change was on its way: that is the headline, not "Updated".
            match data["note"].as_str() {
                Some(note) => {
                    lines.push(note.to_string());
                    lines.push(format!(
                        "  Proposal #{}: {}",
                        prop["number"].as_u64().unwrap_or(0),
                        prop["url"].as_str().unwrap_or("")
                    ));
                }
                None => lines.push(format!(
                    "Updated proposal #{}: {}",
                    prop["number"].as_u64().unwrap_or(0),
                    prop["url"].as_str().unwrap_or("")
                )),
            }
            if let Some(summary) = prop["summary"].as_str() {
                lines.push(format!("  {summary}"));
            }
            lines.extend(change_count_lines(prop));
            if let Some(line) = stack_line(prop) {
                lines.push(format!("  {line}"));
            }
            lines.extend(skipped_large_lines(&prop["skipped_large"]));
        }
        "committed" => {
            let sha = data["sha"].as_str().unwrap_or("");
            let short: String = sha.chars().take(7).collect();
            let at = data["url"].as_str().map(str::to_string).unwrap_or(short);
            lines.push(format!(
                "Committed to {}: {at}",
                data["branch"].as_str().unwrap_or("")
            ));
            if let Some(note) = data["note"].as_str() {
                lines.push(format!("  {note}"));
            }
            if let Some(summary) = data["summary"].as_str() {
                lines.push(format!("  {summary}"));
            }
            lines.extend(change_count_lines(data));
            lines.extend(skipped_large_lines(&data["skipped_large"]));
        }
        "proposal_open" => {
            let prop = &data["proposal"];
            let number = prop["number"].as_u64().unwrap_or(0);
            let url = prop["url"].as_str().unwrap_or("");
            // An older daemon sends no `own`; its proposal_open was always
            // the sharer's own.
            // The server's own sentence when it sends one: it says whose the
            // proposal is, which this side cannot know.
            if data["own"].as_bool() == Some(false)
                && let Some(guidance) = data["guidance"].as_str()
            {
                lines.push(format!("Cannot share '{domain}': {guidance}"));
            } else if data["own"].as_bool() == Some(false) {
                lines.push(format!(
                    "Cannot share '{domain}': proposal #{number} ({url}) is another person's and is still open. Share again once it is merged or closed."
                ));
            } else {
                lines.push(format!(
                    "Cannot share '{domain}': proposal #{number} ({url}) is still open; merge or withdraw it first."
                ));
            }
        }
        // With no proposal on offer (another person's proposal is open), the
        // engine's own sentence says what to do, and it is shown as given.
        "branch_protected" => match (data["fallback"].as_str(), data["guidance"].as_str()) {
            (None, Some(guidance)) => lines.push(guidance.to_string()),
            _ => lines.push(format!(
                "The branch {} does not accept direct commits from you ({}). Share the same changes as a proposal instead: crystalline origin share {domain} --proposal.",
                data["branch"].as_str().unwrap_or(""),
                data["message"].as_str().unwrap_or("")
            )),
        },
        "branch_moved" => {
            lines.push(format!(
                "The branch {} moved while sharing; run: crystalline origin update --domain {domain} and share again.",
                data["branch"].as_str().unwrap_or("")
            ));
        }
        "proposal_diverged" => {
            let prop = &data["proposal"];
            lines.push(format!(
                "Cannot update proposal #{} ({}): a reviewer amended its branch.",
                prop["number"].as_u64().unwrap_or(0),
                prop["url"].as_str().unwrap_or("")
            ));
            if let Some(guidance) = data["guidance"].as_str() {
                lines.push(format!("  {guidance}"));
            }
        }
        "nothing_to_share" => {
            // Not "already matches" when a change of letter case did not travel.
            lines.push(if data["spelling_note"].is_string() {
                format!("Nothing to share in '{domain}'.")
            } else {
                format!("Nothing to share: '{domain}' already matches its origin.")
            });
            lines.extend(skipped_large_lines(&data["skipped_large"]));
        }
        "conflicts_pending" => {
            lines.push(format!(
                "Cannot share '{domain}': {} to be resolved first.",
                plural(
                    data["count"].as_u64().unwrap_or(0) as usize,
                    "conflict needs",
                    "conflicts need"
                )
            ));
            let conflicts = data["conflicts"].as_array().unwrap_or(&empty);
            for c in conflicts {
                let path = c["path"].as_str().unwrap_or("");
                // A draft's line names only the ways out its kind leaves: a
                // file merges no text, a taken address cannot keep its own.
                match draft_kind_words(c) {
                    Some(_) => lines.extend(update_conflict_lines(domain, c)),
                    None => lines.push(format!("  conflict: {path}")),
                }
            }
            // A draft's conflict is settled on her draft, and her other files
            // can still be shared meanwhile.
            if conflicts.iter().any(|c| c["draft"] == true) {
                lines.push(
                    "These drafts of yours do not fit the team's text. Settle each one as its \
                     line says."
                        .to_string(),
                );
                lines.push(format!(
                    "You can still share your other files: crystalline origin share {domain} \
                     --file <path>"
                ));
            } else {
                lines.push(format!(
                    "Run: crystalline origin resolve {domain} <path> --keep mine|theirs"
                ));
            }
        }
        other => lines.push(format!(
            "origin share '{domain}': unexpected outcome '{other}'"
        )),
    }
    if let Some(note) = data["spelling_note"].as_str() {
        lines.push(note.to_string());
    }
    lines
}

/// Where a shared proposal sits in its chain, or `None` when there is no
/// chain worth naming.
///
/// `stack_position` is what decides that, never `stack_number`: a chain whose
/// linking call failed carries real positions with a null number, and saying
/// "stack #null" would be worse than saying nothing about the number at all.
/// So the position is the gate and the number is named only when there is
/// one, with `(stack link pending)` standing in otherwise - the same debt
/// `origin status` reports until a share or a probing status settles it.
///
/// A chain of one open layer is not a chain a reader needs told about, so a
/// lone proposal renders exactly as it always did: no "layer 1 of 1" noise.
fn stack_line(proposal: &serde_json::Value) -> Option<String> {
    let number = proposal["number"].as_u64()?;
    let position = proposal["stack_position"].as_array()?;
    let layer = position.first()?.as_u64()?;
    let open = position.get(1)?.as_u64()?;
    if open < 2 {
        return None;
    }
    Some(match proposal["stack_number"].as_u64() {
        Some(stack) => format!("proposal #{number}, layer {layer} of {open} on stack #{stack}"),
        None => format!("proposal #{number}, layer {layer} of {open} (stack link pending)"),
    })
}

/// A shared proposal's or a direct commit's change mix: one line of counts for
/// the work somebody wrote, and one quiet line for the folder listings that
/// rode along with it.
///
/// The listings are `index.md` files, generated from the engrams beside them.
/// They travel with a share only in a domain that declares
/// `generated_indexes: shared`, and they say nothing on their own, so counting
/// them among the engrams would inflate every number a reader uses to
/// recognize their own work. The second line is skipped entirely when there
/// are none, which is most shares and all of them in a domain that keeps its
/// listings local.
fn change_count_lines(proposal: &serde_json::Value) -> Vec<String> {
    let (added, added_indexes) = split_indexes(&proposal["added"]);
    let (updated, updated_indexes) = split_indexes(&proposal["updated"]);
    let (deleted, deleted_indexes) = split_indexes(&proposal["deleted"]);
    let mut lines = vec![format!(
        "  {added} added, {updated} updated, {deleted} deleted"
    )];
    let indexes = added_indexes + updated_indexes + deleted_indexes;
    if indexes > 0 {
        let noun = if indexes == 1 { "index" } else { "indexes" };
        lines.push(format!("  also refreshes {indexes} folder {noun}"));
    }
    lines
}

/// How many of a path list are real work and how many are generated folder
/// listings, classified by filename since that is what a listing is.
fn split_indexes(paths: &serde_json::Value) -> (usize, usize) {
    let empty = Vec::new();
    let mut work = 0usize;
    let mut indexes = 0usize;
    for path in paths.as_array().unwrap_or(&empty) {
        match path.as_str() {
            Some(path) if crystalline_core::is_index_path(path) => indexes += 1,
            _ => work += 1,
        }
    }
    (work, indexes)
}

fn skipped_large_lines(skipped_large: &serde_json::Value) -> Vec<String> {
    let empty = Vec::new();
    skipped_large
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .map(|s| {
            format!(
                "  skipped (too large): {} ({} bytes)",
                s[0].as_str().unwrap_or(""),
                s[1].as_u64().unwrap_or(0)
            )
        })
        .collect()
}

/// Print `origin withdraw`'s result: what was closed, what was restored,
/// what was left alone because it diverged since sharing, what no revert
/// could bring back, and what became of the chain the withdrawn layer stood
/// in - repaired under a new stack number, or dissolved when too few layers
/// survived to be a stack at all.
pub(crate) fn print_origin_withdraw(data: &serde_json::Value, json: bool) {
    if json {
        println!("{data}");
        return;
    }
    let number = data["number"].as_u64().unwrap_or(0);
    if data["closed"].as_bool().unwrap_or(false) {
        println!("Withdrew proposal #{number}: closed on GitHub.");
    } else {
        println!("Withdrew proposal #{number} (already closed).");
    }
    let empty = Vec::new();
    for p in data["restored"].as_array().unwrap_or(&empty) {
        println!("restored: {}", p.as_str().unwrap_or(""));
    }
    for p in data["deleted"].as_array().unwrap_or(&empty) {
        println!("deleted: {}", p.as_str().unwrap_or(""));
    }
    for p in data["skipped_diverged"].as_array().unwrap_or(&empty) {
        println!(
            "left alone (diverged since sharing): {}",
            p.as_str().unwrap_or("")
        );
    }
    for p in data["skipped_reverts"].as_array().unwrap_or(&empty) {
        println!(
            "could not restore (no reachable copy): {}",
            p.as_str().unwrap_or("")
        );
    }
    for p in data["skipped_reflection"].as_array().unwrap_or(&empty) {
        println!(
            "left alone (in the Reflection folder): {}",
            p.as_str().unwrap_or("")
        );
    }
    // A repair either recreated the stack under a new number (stack numbers
    // come off the same sequence as pull request numbers, so the old one
    // never comes back) or found too few survivors to be a stack at all.
    if data["repaired"].as_bool().unwrap_or(false) {
        match data["restacked"].as_u64() {
            Some(stack) => println!("stack repaired; now stack #{stack}"),
            None => println!("stack dissolved"),
        }
    }
}

/// A size a person reads: bytes up to a kilobyte, then one decimal until
/// ten, whole above, in KB and MB.
pub(crate) fn human_size(bytes: u64) -> String {
    let kb = bytes as f64 / 1024.0;
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let (value, unit) = if kb < 1024.0 {
        (kb, "KB")
    } else {
        (kb / 1024.0, "MB")
    };
    if value < 10.0 {
        format!("{value:.1} {unit}")
    } else {
        format!("{} {unit}", value.round() as u64)
    }
}

/// `origin diff`: one unified diff per changed path, in path order, with the
/// sides named; a binary change and a withheld side print one line each.
pub(crate) fn print_origin_diff(domain: &str, data: &serde_json::Value, json: bool) {
    if json {
        println!("{data}");
        return;
    }
    let empty = Vec::new();
    let changes = data["changes"].as_array().unwrap_or(&empty);
    if changes.is_empty() {
        println!("Nothing has changed in {domain}.");
        return;
    }
    for change in changes {
        let path = change["path"].as_str().unwrap_or("");
        let kind = change["kind"].as_str().unwrap_or("");
        let before = change["size_before"].as_u64();
        let after = change["size_after"].as_u64();
        if change["binary"].as_bool().unwrap_or(false) {
            let sizes = match (before, after) {
                (Some(b), Some(a)) => format!("{} to {}", human_size(b), human_size(a)),
                (None, Some(a)) => human_size(a),
                (Some(b), None) => human_size(b),
                (None, None) => String::new(),
            };
            println!("{path}: {kind}, {sizes}");
            continue;
        }
        let base = change["base"].as_str().unwrap_or("");
        let current = change["current"].as_str().unwrap_or("");
        let diff = similar::TextDiff::from_lines(base, current);
        print!(
            "{}",
            diff.unified_diff()
                .context_radius(3)
                .header(&format!("a/{path} (team)"), &format!("b/{path} (mine)"))
        );
    }
    if let Some(line) = draft_conflict_resolve_line(domain, &data["draft_conflict"]) {
        println!();
        println!("{line}");
    }
}

/// The resolve line `origin diff --path` ends with for a draft in conflict:
/// the ways out its kind leaves, with `--expect-upstream` and the team side's
/// digest, so the resolve is refused if the team's text moves before it runs:
/// nobody settles against a team text they were not shown. `None` for anything that is not a draft conflict.
fn draft_conflict_resolve_line(domain: &str, conflict: &serde_json::Value) -> Option<String> {
    let path = conflict["path"].as_str()?;
    let digest = conflict["upstream_sha256"].as_str()?;
    let ways = if conflict["kind"] == "AddressTaken" {
        "--keep theirs, or --content-file <f> with another address"
    } else if conflict["file"] == true {
        "--keep mine|theirs"
    } else {
        "--keep mine|theirs, or --content-file <f>"
    };
    Some(format!(
        "Your draft does not fit the team's text. To settle it against the team's text as it is \
         now: crystalline origin resolve {domain} {path} {ways}, with --expect-upstream {digest}"
    ))
}

/// `origin discard`'s preview: one line per named path saying what the
/// discard would do, and the `(path, sha)` targets for the ones that are
/// changes. Unknown paths print as refused and are not among the targets.
pub(crate) fn print_discard_preview(
    listed: &serde_json::Value,
    paths: &[String],
    json: bool,
) -> Vec<(String, Option<String>)> {
    let empty = Vec::new();
    let changes = listed["changes"].as_array().unwrap_or(&empty);
    let mut targets = Vec::new();
    for path in paths {
        let Some(change) = changes
            .iter()
            .find(|c| c["path"].as_str() == Some(path.as_str()))
        else {
            if !json {
                println!("{path}  refused: not among this domain's unshared changes");
            }
            continue;
        };
        let sha = change["sha"].as_str().map(str::to_string);
        if !json {
            let before = change["size_before"].as_u64();
            let after = change["size_after"].as_u64();
            let line = match change["kind"].as_str().unwrap_or("") {
                "added" => format!(
                    "A {path}  {}  delete",
                    after.map(human_size).unwrap_or_default()
                ),
                "modified" => format!(
                    "M {path}  {} -> {}  restore the team's copy",
                    before.map(human_size).unwrap_or_default(),
                    after.map(human_size).unwrap_or_default()
                ),
                "deleted" => format!(
                    "D {path}  {}  restore the team's copy",
                    before.map(human_size).unwrap_or_default()
                ),
                other => format!("{other} {path}"),
            };
            println!("{line}");
        }
        targets.push((path.clone(), sha));
    }
    targets
}

/// Print `origin discard`'s report; true when at least one path was acted on.
pub(crate) fn print_origin_discard(data: &serde_json::Value, json: bool) -> bool {
    let empty = Vec::new();
    let acted = data["restored"].as_array().unwrap_or(&empty).len()
        + data["deleted"].as_array().unwrap_or(&empty).len()
        + data["cleared"].as_array().unwrap_or(&empty).len();
    if json {
        println!("{data}");
        return acted > 0;
    }
    for p in data["restored"].as_array().unwrap_or(&empty) {
        println!("restored: {}", p.as_str().unwrap_or(""));
    }
    for p in data["deleted"].as_array().unwrap_or(&empty) {
        println!("deleted: {}", p.as_str().unwrap_or(""));
    }
    for p in data["cleared"].as_array().unwrap_or(&empty) {
        println!("cleared: {}", p["path"].as_str().unwrap_or(""));
    }
    for p in data["refused"].as_array().unwrap_or(&empty) {
        println!(
            "refused: {} ({})",
            p["path"].as_str().unwrap_or(""),
            p["reason"].as_str().unwrap_or("")
        );
        if let Some(why) = discard_refusal_sentence(p) {
            println!("  {why}");
        }
    }
    if let Some(n) = data["reindexed"].as_u64().filter(|n| *n > 0) {
        println!("re-indexed {}", plural(n as usize, "file", "files"));
    }
    acted > 0
}

/// The sentence a refused discard path prints under its line, the same
/// words Fluid shows; `None` for a reason whose code says enough.
fn discard_refusal_sentence(refusal: &serde_json::Value) -> Option<String> {
    match refusal["reason"].as_str()? {
        "no_base_copy" => Some(discard_detail_sentence(refusal["detail"].as_str()).to_string()),
        "share_pending" => Some(match refusal["proposal"].as_u64() {
            Some(number) => format!(
                "The last share into proposal #{number} did not finish. Share into it again, then discard this file."
            ),
            None => "The last share into this file's proposal did not finish. Share into it again, then discard this file.".to_string(),
        }),
        _ => None,
    }
}

/// The sentence for a `no_base_copy` refusal by its `detail`, the same
/// words Fluid shows. No detail is a team path whose base copy is gone.
fn discard_detail_sentence(detail: Option<&str>) -> &'static str {
    match detail {
        None => {
            "The team's copy of this file is missing on this machine, so it cannot be put back."
        }
        Some("no_blob_recorded") => {
            "This proposal was shared by an older version and keeps no copy of this file. Withdraw the proposal to undo it."
        }
        Some("digest_mismatch") => {
            "The proposal's copy of this file on GitHub does not match what was shared. Nothing was changed."
        }
        Some("not_fetched") => {
            "The proposal's copy of this file is not on this machine, and there is no GitHub connection to fetch it. Connect GitHub, then try again."
        }
        Some("fetch_failed") => {
            "The proposal's copy of this file is not on this machine and could not be fetched from GitHub. Try again when you are online."
        }
        Some(_) => "The content this file goes back to is not at hand, so it cannot be put back.",
    }
}

/// Print `origin resolve`'s result: the resolved path and how many
/// conflicts remain open.
pub(crate) fn print_origin_resolve(
    domain: &str,
    asked: &str,
    data: &serde_json::Value,
    json: bool,
) {
    if json {
        println!("{data}");
        return;
    }
    for line in origin_resolve_lines(domain, asked, data) {
        println!("{line}");
    }
}

/// The lines [`print_origin_resolve`] prints for a resolve of `asked` in
/// `domain`. A
/// draft's receipt (`draft: true`) says what each choice did: theirs ends the
/// draft and says where a kept copy is, and a path at the other end of a move
/// names where the draft is. The folder's own conflict at a file says what
/// the folder holds now and where a copy of its file is. A count the engine
/// could not read
/// (`remaining: null`) is said so, never printed as 0.
fn origin_resolve_lines(domain: &str, asked: &str, data: &serde_json::Value) -> Vec<String> {
    let resolved = data["resolved"].as_str().unwrap_or("");
    let file = data["file"] == true;
    let mut lines = Vec::new();
    if data["draft"] == true && data["kept"] == "theirs" {
        let theirs = if file { "file" } else { "text" };
        if data["kept_copy"] == true {
            // An old draft: it ended, and nothing of hers is gone.
            lines.push(format!(
                "Your draft of {resolved} ended. You now read the team's {theirs}."
            ));
            lines.push(match data["kept_file"].as_str() {
                // A kept file is not text, so `kept show` cannot print it: its
                // place on this machine's disk is how it is found.
                Some(kept) => format!("A copy is kept at {kept}: see crystalline kept list."),
                None => "A copy is kept: see crystalline kept list.".to_string(),
            });
        } else {
            lines.push(format!(
                "Your draft of {resolved} is gone. You now read the team's {theirs}."
            ));
        }
    } else {
        lines.push(format!("Resolved: {resolved}"));
        if data["draft"] == true {
            let what = if file { "file" } else { "page" };
            match data["kept"].as_str() {
                Some("mine") if data["deletion"] == true && data["moved_to"].is_string() => lines
                    .push(format!(
                        "The team moved this {what} to {}, so your deletion removes nothing and \
                         ends.",
                        data["moved_to"].as_str().unwrap_or("")
                    )),
                Some("mine") if data["deletion"] == true => lines.push(format!(
                    "Your deletion removes the team's {what} when you share."
                )),
                Some("mine") if file => {
                    lines.push("Your file replaces the team's when you share.".to_string())
                }
                Some("mine") => {
                    lines.push("Your text replaces the team's when you share.".to_string())
                }
                Some("merged") => lines.push("Your draft now holds the merged text.".to_string()),
                _ => {}
            }
        } else if file {
            // The folder's own conflict at a file: what the folder holds now,
            // and where the copy of its own file went.
            if let Some(note) = data["note"].as_str() {
                lines.push(note.to_string());
            }
            if data["kept_copy"] == true {
                lines.push(match data["kept_file"].as_str() {
                    Some(kept) => format!(
                        "A copy of the folder's file is kept at {kept}: see crystalline kept list."
                    ),
                    None => "A copy of the folder's file is kept: see crystalline kept list."
                        .to_string(),
                });
            }
        }
    }
    if data["draft"] == true && !asked.is_empty() && !resolved.is_empty() && asked != resolved {
        lines.push(format!(
            "You named {asked}. Your draft is at {resolved}, and this settles the whole move."
        ));
    }
    lines.push(match data["remaining"].as_u64() {
        Some(n) => format!("Remaining conflicts: {n}"),
        None => format!(
            "The number of conflicts left could not be read. Run: crystalline origin status \
             --domain {domain} to see them."
        ),
    });
    if let Some(warning) = data["draft_warning"].as_str() {
        lines.push(format!("Note: {warning}"));
    }
    lines
}

#[cfg(test)]
mod origin_discard_tests {
    use super::discard_refusal_sentence;
    use serde_json::json;

    #[test]
    fn a_share_pending_refusal_says_to_share_into_its_proposal_first() {
        assert_eq!(
            discard_refusal_sentence(
                &json!({ "path": "a.md", "reason": "share_pending", "proposal": 7 })
            )
            .as_deref(),
            Some(
                "The last share into proposal #7 did not finish. Share into it again, then discard this file."
            )
        );
        assert_eq!(
            discard_refusal_sentence(&json!({ "path": "a.md", "reason": "share_pending" }))
                .as_deref(),
            Some(
                "The last share into this file's proposal did not finish. Share into it again, then discard this file."
            )
        );
        assert_eq!(
            discard_refusal_sentence(&json!({ "path": "a.md", "reason": "changed_since" })),
            None
        );
    }

    #[test]
    fn a_no_base_copy_refusal_says_why_by_its_detail() {
        let sentence = |detail: Option<&str>| {
            let mut refusal = json!({ "path": "a.md", "reason": "no_base_copy" });
            if let Some(detail) = detail {
                refusal["detail"] = json!(detail);
            }
            discard_refusal_sentence(&refusal).unwrap()
        };
        assert_eq!(
            sentence(None),
            "The team's copy of this file is missing on this machine, so it cannot be put back."
        );
        assert_eq!(
            sentence(Some("not_fetched")),
            "The proposal's copy of this file is not on this machine, and there is no GitHub connection to fetch it. Connect GitHub, then try again."
        );
        assert_eq!(
            sentence(Some("fetch_failed")),
            "The proposal's copy of this file is not on this machine and could not be fetched from GitHub. Try again when you are online."
        );
        assert_eq!(
            sentence(Some("something_new")),
            "The content this file goes back to is not at hand, so it cannot be put back."
        );
        assert_eq!(
            sentence(Some("no_blob_recorded")),
            "This proposal was shared by an older version and keeps no copy of this file. Withdraw the proposal to undo it."
        );
        assert_eq!(
            sentence(Some("digest_mismatch")),
            "The proposal's copy of this file on GitHub does not match what was shared. Nothing was changed."
        );
    }
}

#[cfg(test)]
mod origin_resolve_tests {
    use super::origin_resolve_lines;

    /// Keep mine says what her side does on a share: a deletion removes the
    /// team's page or file, a file replaces the team's file.
    #[test]
    fn keep_mine_says_what_a_deletion_and_a_file_do() {
        let said = |receipt: serde_json::Value| origin_resolve_lines("team", "x", &receipt);
        let deletion = said(serde_json::json!({
            "resolved": "plan.md", "remaining": 0, "draft": true, "kept": "mine",
            "deletion": true,
        }));
        assert!(
            deletion.contains(&"Your deletion removes the team's page when you share.".to_string()),
            "{deletion:?}"
        );
        let file_deletion = said(serde_json::json!({
            "resolved": "assets/deck.png", "remaining": 0, "draft": true, "file": true,
            "kept": "mine", "deletion": true,
        }));
        assert!(
            file_deletion
                .contains(&"Your deletion removes the team's file when you share.".to_string()),
            "{file_deletion:?}"
        );
        let moved = said(serde_json::json!({
            "resolved": "plan.md", "remaining": 0, "draft": true, "kept": "mine",
            "deletion": true, "moved_to": "archive/plan.md",
        }));
        assert!(
            moved.contains(
                &"The team moved this page to archive/plan.md, so your deletion removes nothing \
                  and ends."
                    .to_string()
            ),
            "{moved:?}"
        );
        let file = said(serde_json::json!({
            "resolved": "assets/deck.png", "remaining": 0, "draft": true, "file": true,
            "kept": "mine",
        }));
        assert!(
            file.contains(&"Your file replaces the team's when you share.".to_string()),
            "{file:?}"
        );
    }

    #[test]
    fn a_count_that_could_not_be_read_is_not_printed_as_zero() {
        let lines = origin_resolve_lines(
            "team",
            "plan.md",
            &serde_json::json!({
                "resolved": "plan.md",
                "remaining": null,
            }),
        );
        assert_eq!(
            lines,
            vec![
                "Resolved: plan.md".to_string(),
                "The number of conflicts left could not be read. Run: crystalline origin status \
                 --domain team to see them."
                    .to_string(),
            ]
        );
        let lines = origin_resolve_lines(
            "team",
            "plan.md",
            &serde_json::json!({
                "resolved": "plan.md",
                "remaining": 2,
                "draft_warning": "a note from the writer",
            }),
        );
        assert_eq!(
            lines,
            vec![
                "Resolved: plan.md".to_string(),
                "Remaining conflicts: 2".to_string(),
                "Note: a note from the writer".to_string(),
            ]
        );
    }

    /// The folder's own conflict at a file says what the folder holds now,
    /// and where the copy of its file is when one was kept.
    #[test]
    fn a_folder_file_says_what_the_folder_holds_and_where_its_copy_is() {
        let lines = origin_resolve_lines(
            "team",
            "assets/deck.png",
            &serde_json::json!({
                "resolved": "assets/deck.png",
                "remaining": 0,
                "file": true,
                "kept": "theirs",
                "note": "The folder now holds the team's file.",
                "kept_copy": true,
                "kept_file": "/state/kept/team/engram/assets/deck.2026.png",
            }),
        );
        assert_eq!(
            lines,
            vec![
                "Resolved: assets/deck.png".to_string(),
                "The folder now holds the team's file.".to_string(),
                "A copy of the folder's file is kept at \
                 /state/kept/team/engram/assets/deck.2026.png: see crystalline kept list."
                    .to_string(),
                "Remaining conflicts: 0".to_string(),
            ]
        );
        let lines = origin_resolve_lines(
            "team",
            "assets/deck.png",
            &serde_json::json!({
                "resolved": "assets/deck.png",
                "remaining": 0,
                "file": true,
                "kept": "mine",
                "note": "The folder keeps its own file.",
                "kept_copy": false,
            }),
        );
        assert_eq!(
            lines,
            vec![
                "Resolved: assets/deck.png".to_string(),
                "The folder keeps its own file.".to_string(),
                "Remaining conflicts: 0".to_string(),
            ]
        );
    }
}

/// Reads `--content-file`'s bytes for `origin resolve --content-file`, as raw
/// bytes rather than a UTF-8 string: a resolved file may be a binary asset,
/// and the merge must round-trip byte for byte.
pub(crate) fn read_resolve_content(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).with_context(|| format!("reading {}", path.display()))
}

// --- provision -----------------------------------------------------------

/// Render a `provision` result: `status`'s report through
/// [`print_provision_status`], every other action (bare `provision`,
/// `allow`, `deny`, `take`, `skip`) through [`print_provision_apply`].
pub(crate) fn print_provision(action: &str, data: &serde_json::Value, json: bool, all: bool) {
    if action == "status" {
        print_provision_status(data, json, all);
    } else {
        print_provision_apply(data, json);
    }
}

/// Render an apply report (bare `provision`, `allow`, `deny`, `take` or
/// `skip`): the `decided` line when the report carries one, then one line per
/// harness with what it did, or "up to date" when nothing changed, then any
/// notices, then domains still awaiting a decision with a hint to decide.
pub(crate) fn print_provision_apply(data: &serde_json::Value, json: bool) {
    if json {
        println!("{data}");
        return;
    }
    // An empty harness list is not announced here: the core apply already
    // raises its own no-harness notice (with the `crystalline install` hint)
    // whenever a domain is opted in, and that notice prints below.
    let empty = Vec::new();
    if let Some(line) = decided_line(&data["decided"]) {
        println!("{line}");
    }
    let harnesses = data["harnesses"].as_array().unwrap_or(&empty);
    for h in harnesses {
        let name = h["harness"].as_str().unwrap_or("");
        let actions = h["actions"].as_array().cloned().unwrap_or_default();
        if actions.is_empty() {
            println!("{name}: up to date");
            continue;
        }
        println!("{name}:");
        for a in &actions {
            println!(
                "  {} {}",
                provision_action_label(a["status"].as_str().unwrap_or("")),
                a["target"].as_str().unwrap_or("")
            );
        }
    }
    for notice in data["notices"].as_array().unwrap_or(&empty) {
        if let Some(n) = notice.as_str() {
            println!("note: {n}");
        }
    }
    print_provision_pending(data);
}

/// Render `provision status`: each domain's decision and declared counts,
/// each installed harness's installed, drifted, edited, orphaned and missing
/// counts, then domains still awaiting a decision. The harness line matches
/// `crystalline doctor`'s provisioning section wording exactly, so the two
/// surfaces never drift apart on what they report.
///
/// The domains arrive in the report's own order (allowed, undecided, denied,
/// then the quiet ones). The quiet domains - those declaring no provisioning
/// and the virtual ones - fold into one summary line per group unless `all`
/// asks for every one of them on its own line. `--json` always carries every
/// domain.
pub(crate) fn print_provision_status(data: &serde_json::Value, json: bool, all: bool) {
    if json {
        println!("{data}");
        return;
    }
    let empty = Vec::new();
    let mut no_provisioning = 0usize;
    let mut virtual_domains = 0usize;
    for d in data["domains"].as_array().unwrap_or(&empty) {
        let name = d["domain"].as_str().unwrap_or("");
        if d["is_virtual"].as_bool().unwrap_or(false) {
            if all {
                println!("{name}: virtual, never provisions artifacts");
            }
            virtual_domains += 1;
            continue;
        }
        if !d["declares"].as_bool().unwrap_or(false) {
            if all {
                println!("{name}: declares no provisioning");
            }
            no_provisioning += 1;
            continue;
        }
        let decision = d["decision"].as_str().unwrap_or("undecided");
        println!(
            "{name}: {}, {}",
            decision_words(decision),
            format_counts(&d["counts"])
        );
        print_provision_artifacts(name, decision, d);
    }
    if !all {
        if no_provisioning > 0 {
            println!(
                "{} no provisioning (run `crystalline provision status --all` to list them)",
                plural(no_provisioning, "domain declares", "domains declare")
            );
        }
        if virtual_domains > 0 {
            println!(
                "{} artifacts",
                plural(
                    virtual_domains,
                    "virtual domain, which never provisions",
                    "virtual domains, which never provision"
                )
            );
        }
    }
    for h in data["harnesses"].as_array().unwrap_or(&empty) {
        if let Some(owner) = h["covered_by"].as_str() {
            println!(
                "{}: covered by {owner}",
                h["harness"].as_str().unwrap_or("")
            );
            continue;
        }
        println!(
            "{}: {} installed, {} installed, {} drifted, {} edited, {} orphaned, {} missing",
            h["harness"].as_str().unwrap_or(""),
            plural(
                h["installed_files"].as_u64().unwrap_or(0) as usize,
                "file",
                "files"
            ),
            plural(
                h["installed_mcps"].as_u64().unwrap_or(0) as usize,
                "mcp",
                "mcps"
            ),
            h["drift"].as_u64().unwrap_or(0),
            h["edited"].as_u64().unwrap_or(0),
            h["orphaned"].as_u64().unwrap_or(0),
            h["missing"].as_u64().unwrap_or(0),
        );
    }
    print_provision_pending(data);
}

/// The "domains awaiting a decision" tail shared by an apply report and a
/// status report.
fn print_provision_pending(data: &serde_json::Value) {
    let empty = Vec::new();
    let pending = data["pending"].as_array().unwrap_or(&empty);
    if pending.is_empty() {
        return;
    }
    println!("Domains awaiting a decision:");
    for p in pending {
        let name = p["domain"].as_str().unwrap_or("");
        println!(
            "  {name}: {} - run `crystalline provision allow {name}`, `deny {name}` or pick with `take` or `skip`.",
            format_counts(&p["counts"])
        );
    }
}

/// The names of one list of a `selection` object, empty when the key is
/// absent.
fn selection_names<'a>(selection: &'a serde_json::Value, list: &str) -> Vec<&'a str> {
    selection[list]
        .as_array()
        .map(|a| a.iter().filter_map(|n| n.as_str()).collect())
        .unwrap_or_default()
}

/// The line an apply report of `allow`, `deny`, `take` or `skip` opens with,
/// from its `decided` block: `harbor: allowed, except skills/a`,
/// `harbor: only skills/a, commands/b` or just `harbor: allowed`. `None`
/// when the report carries no `decided` block.
fn decided_line(decided: &serde_json::Value) -> Option<String> {
    let domain = decided["domain"].as_str()?;
    let decision = decided["decision"].as_str().unwrap_or("undecided");
    let selection = &decided["selection"];
    let mut line = format!("{domain}: {decision}");
    if selection["only"].is_array() {
        line.push(' ');
        line.push_str(&selection_names(selection, "only").join(", "));
    } else {
        let except = selection_names(selection, "except");
        if !except.is_empty() {
            line.push_str(", except ");
            line.push_str(&except.join(", "));
        }
        let also = selection_names(selection, "also");
        if !also.is_empty() {
            line.push_str(", also ");
            line.push_str(&also.join(", "));
        }
    }
    Some(line)
}

/// How `provision status` and `doctor` write a decision id. `--json` keeps
/// the id; here `default` says whose decision it is.
pub(crate) fn decision_words(decision: &str) -> &str {
    match decision {
        "default" => "allowed by the domain",
        other => other,
    }
}

/// The words after an artifact key in `provision status`, from the domain's
/// decision and its `selection` lists.
fn artifact_reason(decision: &str, selection: &serde_json::Value, a: &serde_json::Value) -> String {
    let key = a["key"].as_str().unwrap_or("");
    let optional = a["optional"].as_bool().unwrap_or(false);
    let on = a["on"].as_bool().unwrap_or(false);
    match decision {
        "only" => match (on, optional) {
            (true, true) => "optional".to_string(),
            (true, false) => String::new(),
            (false, _) => "not taken".to_string(),
        },
        "allowed" | "default" => {
            if selection_names(selection, "except").contains(&key) {
                "skipped".to_string()
            } else {
                match (on, optional) {
                    (true, true) => "optional, taken".to_string(),
                    (false, true) => "optional".to_string(),
                    _ => String::new(),
                }
            }
        }
        _ if optional => "optional".to_string(),
        _ => String::new(),
    }
}

/// The stale line of `provision status` and `doctor`: a name in the
/// decision that the domain no longer ships, with the command that drops it.
/// `take` removes a stale `except` name, `skip` a stale `also` or `only`
/// name.
pub(crate) fn stale_sentence(domain: &str, name: &str, in_except: bool) -> String {
    let verb = if in_except { "take" } else { "skip" };
    format!(
        "{name} is in the decision, but {domain} no longer ships it - run `crystalline provision {verb} {domain} {name}` to drop it."
    )
}

/// The malformed line of `provision status` and `doctor`.
pub(crate) fn malformed_sentence(name: &str) -> String {
    format!("{name} is not an artifact name; edit `config.yaml` to fix it.")
}

/// Print one domain's artifact lines, then its stale and malformed names.
fn print_provision_artifacts(domain: &str, decision: &str, d: &serde_json::Value) {
    let empty = Vec::new();
    let selection = &d["selection"];
    let artifacts = d["artifacts"].as_array().unwrap_or(&empty);
    let width = artifacts
        .iter()
        .map(|a| a["key"].as_str().unwrap_or("").chars().count())
        .max()
        .unwrap_or(0);
    for a in artifacts {
        let key = a["key"].as_str().unwrap_or("");
        let state = if a["on"].as_bool().unwrap_or(false) {
            "on "
        } else {
            "off"
        };
        let reason = artifact_reason(decision, selection, a);
        if reason.is_empty() {
            println!("  {state}  {key}");
        } else {
            println!("  {state}  {key:<width$}   {reason}");
        }
    }
    let except = selection_names(selection, "except");
    for name in d["stale"].as_array().unwrap_or(&empty) {
        if let Some(name) = name.as_str() {
            println!(
                "  stale: {}",
                stale_sentence(domain, name, except.contains(&name))
            );
        }
    }
    for name in d["malformed"].as_array().unwrap_or(&empty) {
        if let Some(name) = name.as_str() {
            println!("  malformed: {}", malformed_sentence(name));
        }
    }
}

/// Render an [`ArtifactType`]-id-keyed counts object as `"2 skills, 1 mcps"`,
/// or a plain "no artifacts" when it is empty.
///
/// [`ArtifactType`]: crystalline_core::manifest::ArtifactType
fn format_counts(counts: &serde_json::Value) -> String {
    let Some(map) = counts.as_object() else {
        return "no artifacts".to_string();
    };
    if map.is_empty() {
        return "no artifacts".to_string();
    }
    map.iter()
        .map(|(kind, n)| format!("{} {kind}", n.as_u64().unwrap_or(0)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The human phrase for one [`ActionStatus`] wire id, matching
/// `crystalline_service::engine::action_status_id`'s spellings.
///
/// [`ActionStatus`]: crystalline_core::ActionStatus
fn provision_action_label(status: &str) -> &str {
    match status {
        "installed" => "installed",
        "adopted" => "adopted",
        "foreign_kept" => "kept (foreign)",
        "updated" => "updated",
        "updated_backup" => "updated (edit kept as .bak)",
        "removed" => "removed",
        "retired_backup" => "retired (edit kept as .bak)",
        "mcp_added" => "mcp added",
        "mcp_updated" => "mcp updated",
        "mcp_removed" => "mcp removed",
        "mcp_skipped" => "mcp skipped",
        "mcp_failed" => "mcp failed",
        other => other,
    }
}

// --- domain remove -----------------------------------------------------------

/// Render the engine's own unregistration report.
///
/// The removal itself is `crystalline_service::domain_remove`, the entry point
/// every surface calls; this only says what happened. The two sentences it can
/// print are the two things that differ by kind, and the difference is the
/// whole reason a virtual domain needs `--purge`: a file or team domain's files
/// were left exactly where they are and registering the folder again re-adopts
/// them, while a virtual domain's engrams were in the database and are gone.
pub fn print_domain_remove(name: &str, report: &serde_json::Value, json: bool) {
    if json {
        println!("{report}");
        return;
    }
    let files_kept = report["files_kept"].as_bool().unwrap_or(true);
    println!("Unregistered domain '{name}' and cleared its rows from the index.");
    if files_kept {
        println!("Its files were left untouched: register the folder again to re-adopt them.");
    } else {
        println!("It was a virtual domain, so its engrams went with it.");
    }
    let rooms = report["rooms_closed"].as_u64().unwrap_or(0);
    if rooms > 0 {
        println!(
            "{} saved and closed.",
            plural(
                rooms as usize,
                "open co-editing session was",
                "open co-editing sessions were"
            )
        );
    }
}

/// The plan `domain review <domain> direct` prints before it sends an answer:
/// every actor holding drafts, what each of them holds, and the two kinds of
/// trouble a fold can run into.
pub fn print_review_plan(plan: &serde_json::Value) {
    for line in review_plan_lines(plan) {
        println!("{line}");
    }
}

/// The plan as lines, so what an operator reads is a value a test can hold.
///
/// Split out of [`print_review_plan`] rather than left inline because the plan
/// carries TWO kinds of trouble a fold runs into and they arrive in different
/// places - a path more than one person is drafting, and an address two of
/// their different paths both answer to - and a printer that renders one and
/// drops the other reads as a clean plan that is then refused at the confirm,
/// which is the one outcome this whole direction exists to prevent. That is a
/// thing to assert, not to eyeball.
fn review_plan_lines(plan: &serde_json::Value) -> Vec<String> {
    /// The string values of an array field, in order.
    fn names(value: &serde_json::Value) -> Vec<&str> {
        value
            .as_array()
            .map(|rows| rows.iter().filter_map(serde_json::Value::as_str).collect())
            .unwrap_or_default()
    }

    let actors = plan["actors"].as_array().cloned().unwrap_or_default();
    if actors.is_empty() {
        return vec![
            "Nobody is drafting in this domain, so leaving review mode ends nothing.".to_string(),
        ];
    }
    let mut out = vec!["Leaving review mode ends every private draft in this domain:".to_string()];
    for row in &actors {
        let actor = row["actor"].as_str().unwrap_or("?");
        let entries = row["entries"].as_u64().unwrap_or(0);
        let drafts = row["drafts"].as_array().cloned().unwrap_or_default();
        // How many of them are files, said on the actor's own line, because
        // what happens to a file when it folds is not what happens to a page:
        // the bytes become the team's file rather than a page they can read.
        let files = drafts
            .iter()
            .filter(|draft| draft["kind"] == serde_json::json!("file"))
            .count();
        out.push(match files {
            0 => format!(
                "  {actor} ({})",
                plural(entries as usize, "draft", "drafts")
            ),
            1 => format!("  {actor} ({entries} draft changes, 1 of them a file)"),
            n => format!("  {actor} ({entries} draft changes, {n} of them files)"),
        });
        // Said before their rows, because it is about all of them: an actor
        // whose files could not be listed is in the plan so somebody knows they
        // are there, and leaving review mode refuses until the tree can be
        // read.
        if row["files_unreadable"].as_bool().unwrap_or(false) {
            out.push(format!(
                "    the files {actor} has drafted could not be read, so review mode cannot be \
                 taken off until they can"
            ));
        }
        for draft in drafts {
            let path = draft["path"].as_str().unwrap_or("?");
            let what = if draft["tombstone"].as_bool().unwrap_or(false) {
                "deleted"
            } else {
                "drafted"
            };
            let kind = if draft["kind"] == serde_json::json!("file") {
                "the file "
            } else {
                ""
            };
            out.push(format!("    {what} {kind}{path}"));
            if let Some(conflict) = draft["conflict"].as_str() {
                out.push(format!("      cannot be folded: {conflict}"));
            }
        }
    }
    for contested in plan["contested_paths"]
        .as_array()
        .cloned()
        .unwrap_or_default()
    {
        let path = contested["path"].as_str().unwrap_or("?");
        out.push(format!(
            "  {path} is drafted by {}, so at most one of them can be folded.",
            names(&contested["actors"]).join(" and ")
        ));
    }
    for contested in plan["contested_addresses"]
        .as_array()
        .cloned()
        .unwrap_or_default()
    {
        let permalink = contested["permalink"].as_str().unwrap_or("?");
        out.push(format!(
            "  {} answer to the address '{permalink}', drafted by {}, so at most one of them can \
             be folded: one engram answers to one address.",
            names(&contested["paths"]).join(" and "),
            names(&contested["actors"]).join(" and ")
        ));
    }
    out.push(
        "Answer with --fold <actor> (write their drafts into the folder) or --discard <actor> \
         (end them), one for each actor above."
            .to_string(),
    );
    out
}

/// What `domain review` says once the mode is what was asked for.
pub fn print_domain_review(report: &serde_json::Value, json: bool) {
    if json {
        println!("{report}");
        return;
    }
    let domain = report["domain"].as_str().unwrap_or("?");
    match report["review"].as_str() {
        Some(_) => println!(
            "Domain '{domain}' reviews changes before they land: every write now joins its \
             author's own draft, and the folder changes through a reviewed proposal."
        ),
        None => println!("Domain '{domain}' takes changes directly again."),
    }
    for row in report["folded"].as_array().cloned().unwrap_or_default() {
        println!(
            "  folded {}: {} written, {} deleted.",
            row["actor"].as_str().unwrap_or("?"),
            plural(
                row["written"].as_u64().unwrap_or(0) as usize,
                "file",
                "files"
            ),
            row["deleted"].as_u64().unwrap_or(0)
        );
    }
    for row in report["discarded"].as_array().cloned().unwrap_or_default() {
        println!(
            "  discarded {}: {} ended.",
            row["actor"].as_str().unwrap_or("?"),
            plural(
                row["entries"].as_u64().unwrap_or(0) as usize,
                "draft",
                "drafts"
            )
        );
    }
    let rooms = report["rooms_closed"].as_u64().unwrap_or(0);
    if rooms > 0 {
        println!(
            "{} saved and closed.",
            plural(
                rooms as usize,
                "open co-editing session was",
                "open co-editing sessions were"
            )
        );
    }
}

// --- domain rename ------------------------------------------------------------

/// Render `Engine::rename_domain`'s report (over `crystalline_service::domain_rename`,
/// the entry point every surface calls).
///
/// `--local` renames only this machine's own record, so its report is printed
/// as the one sentence that says so and nothing else: `rewritten` and
/// `left_behind` are always empty for it (nothing outside the configuration
/// moved), and `aliases` is not worth a second line about content that never
/// changed. A full rename prints the domain's new name first, then one line
/// per domain a link was rewritten in, then the paths a rewrite could not
/// reach (read-only here), then the former names that still resolve, then a
/// shadowing note when the engine attached one.
pub fn print_domain_rename(report: &serde_json::Value, local_only: bool, json: bool) {
    if json {
        println!("{report}");
        return;
    }
    let domain = report["domain"].as_str().unwrap_or("?");
    let previous = report["previous"].as_str().unwrap_or("?");
    if local_only {
        println!(
            "Renamed '{previous}' to '{domain}' on this machine only; its MANIFEST and links \
             are unchanged."
        );
        return;
    }
    println!("Renamed '{previous}' to '{domain}'.");
    for row in report["rewritten"].as_array().cloned().unwrap_or_default() {
        let rewritten_domain = row["domain"].as_str().unwrap_or("?");
        let engrams = row["engrams"].as_u64().unwrap_or(0);
        let references = row["references"].as_u64().unwrap_or(0);
        let link_word = if references == 1 { "link" } else { "links" };
        let engram_word = if engrams == 1 { "engram" } else { "engrams" };
        println!("{rewritten_domain}: {references} {link_word} in {engrams} {engram_word}");
    }
    let left_behind = report["left_behind"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !left_behind.is_empty() {
        // Each row is `{domain, path, references, reason}`: the domain the
        // caller could only read (a rewrite that failed for some other
        // reason lands here too, with `reason` set, and reads the same way -
        // its link was left exactly as it was, whatever stopped it).
        let entries: Vec<String> = left_behind
            .iter()
            .map(|row| {
                let domain = row["domain"].as_str().unwrap_or("?");
                let path = row["path"].as_str().unwrap_or("?");
                format!("{domain}/{path}")
            })
            .collect();
        println!("Left as they were (read-only here): {}", entries.join(", "));
    }
    let aliases: Vec<String> = report["aliases"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    if !aliases.is_empty() {
        println!("Former names still work: {}", aliases.join(", "));
    }
    if let Some(note) = report["note"].as_str() {
        println!("{note}");
    }
}

// --- domain list -------------------------------------------------------------

/// The slice of a domain's index stats this listing prints: how many engrams
/// it holds, and which instance hosts it in a shared database. Both routes to
/// the index produce it, so the daemon's answer and a direct read render
/// identically. Read field by field rather than deserialized whole: the
/// daemon's rows carry an annotation of its own and [`crystalline_index::DomainStats`]
/// is a write-only shape.
struct ListedStats {
    name: String,
    engrams: i64,
    host_instance_id: Option<String>,
    host_label: Option<String>,
    host_heartbeat_at: Option<String>,
}

impl ListedStats {
    fn from_stats(d: &crystalline_index::DomainStats) -> ListedStats {
        ListedStats {
            name: d.name.clone(),
            engrams: d.engrams,
            host_instance_id: d.host_instance_id.clone(),
            host_label: d.host_label.clone(),
            host_heartbeat_at: d.host_heartbeat_at.clone(),
        }
    }

    fn from_json(v: &serde_json::Value) -> Option<ListedStats> {
        let text = |key: &str| {
            v.get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        };
        Some(ListedStats {
            name: text("name")?,
            engrams: v.get("engrams").and_then(serde_json::Value::as_i64)?,
            host_instance_id: text("host_instance_id"),
            host_label: text("host_label"),
            host_heartbeat_at: text("host_heartbeat_at"),
        })
    }
}

/// Every registered virtual domain's declared canonical name, from a ctl
/// `status` reply already in hand: its `virtual_names` object, keyed by local
/// name. A reply without it (a daemon from before the field) contributes
/// nothing, and the NAME column falls back to the local name.
fn virtual_names_from_status(
    data: &serde_json::Value,
) -> std::collections::BTreeMap<String, String> {
    data.get("virtual_names")
        .and_then(serde_json::Value::as_object)
        .map(|names| {
            names
                .iter()
                .filter_map(|(local, canonical)| {
                    canonical.as_str().map(|c| (local.clone(), c.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// [`virtual_names_from_status`], read directly off the index instead
/// of a daemon's reply: for every registered virtual domain, its one
/// MANIFEST engram (permalink `manifest`), read once through the store this
/// listing already opened read-only for its counts - the way every other
/// standalone read command reaches the index, per `reach_index`'s own doc
/// comment. A domain with no MANIFEST engram synced yet, or an engram this
/// read cannot parse, is silently absent from the map rather than failing
/// the whole listing: the NAME column falls back to the local name alone,
/// same as today.
async fn virtual_names_direct(
    store: &Arc<StoreLock<dyn Store>>,
    cfg: &GlobalConfig,
) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    let guard = store.lock().await;
    for (name, entry) in &cfg.domains {
        if !entry.is_virtual() {
            continue;
        }
        let Ok(Some(descriptor)) = guard.find_engram(name, "manifest").await else {
            continue;
        };
        let Ok(Some(content)) = guard
            .engram_content(descriptor.domain_id, &descriptor.path)
            .await
        else {
            continue;
        };
        if let Some(declared) = crystalline_core::manifest::domain_name_of_source(&content) {
            out.insert(name.clone(), declared);
        }
    }
    out
}

/// List registered domains, with engram counts when the index can be read.
///
/// The registrations come from configuration, so this command always answers:
/// it is the counts, and only the counts, that need the index. When the index
/// cannot be reached the list still prints and each count says it was not
/// read, rather than the whole command failing or, worse, reporting a domain
/// as unindexed because a daemon happened to be holding the file. The daemon's
/// `status` reply carries the same per-domain stats a direct read would, so a
/// machine with a daemon gets real counts instead of a lock error.
pub async fn domain_list(
    config_override: Option<&Path>,
    db_override: Option<&Path>,
    json: bool,
) -> Result<()> {
    // Keep the whole `LoadedConfig`: reads use the effective config, and the
    // overlay marks which rows an environment variable defines.
    // On Postgres the registrations are read from the configuration
    // document without the lock, so the list answers while another instance
    // owns the database.
    let loaded = crystalline_service::config_for_report(config_override).await?;
    let mut cfg = loaded.effective;
    // Why the counts are missing when they are, in the helper's words; `None`
    // once they were read, whichever route delivered them.
    let mut not_read: Option<String> = None;
    // Every virtual domain's declared canonical name, read alongside the
    // route below: `None` unless one was actually reached, so a virtual
    // domain whose row falls through to `IndexRoute::Absent` or
    // `Unreachable` reads as its own local name, same as an unsynced file
    // domain - the config-only fallback this whole command exists to keep.
    let mut virtual_names: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    // The one verb that must answer whatever the index does, so the route is
    // matched rather than propagated with `?`. A daemon that replies with an
    // error envelope, or dies mid-exchange leaving a truncated line, makes
    // `ctl_if_running` fail, and letting that fail the command would put the
    // daemon's bare error where this listing's registrations belong - the raw
    // backend text this whole task exists to stop showing a person.
    // Over a daemon, one `status` call carries both the counts and every
    // virtual domain's declared name (`virtual_names`).
    let route = match reach_index(
        Some(serde_json::json!({ "v": 1, "cmd": "status" })),
        &mut cfg,
        config_override,
        db_override,
        OpenAs::Read,
    )
    .await
    {
        Ok(route) => Some(route),
        Err(e) => {
            // Which of the two failures this was. `db_path` is cheap and pure,
            // so asking it again is how the arm tells a daemon that answered
            // badly from a path that never resolved - the alternative is
            // classifying the error by its text, which is exactly what this
            // file stopped doing.
            not_read = Some(match db_path(db_override) {
                Ok(_) => daemon_answered_badly("this listing", &e.to_string()),
                Err(_) => listing_not_reached("this listing", &e.to_string()),
            });
            None
        }
    };
    let stats: Option<Vec<ListedStats>> = match route {
        None => None,
        Some(route) => match route {
            // The daemon's own `domain_stats`, annotated with a `hosted_here`
            // field this command has no use for. A reply that carries no counts,
            // or a row that does not read back, is a count nobody read: saying so
            // is the point, and rendering it as an empty set would put every
            // domain back on the "(not indexed)" line this routing exists to end.
            IndexRoute::Daemon(data) => {
                let parsed = match data.get("domains").and_then(serde_json::Value::as_array) {
                    Some(rows) => {
                        let parsed: Vec<ListedStats> =
                            rows.iter().filter_map(ListedStats::from_json).collect();
                        if parsed.len() == rows.len() {
                            Some(parsed)
                        } else {
                            not_read = Some(
                            "the running Crystalline daemon answered, but its per-domain counts did not read back in the shape this listing expects. Check the daemon and the CLI are the same version with: crystalline status".to_string(),
                        );
                            None
                        }
                    }
                    None => {
                        not_read = Some(
                        "the running Crystalline daemon answered without the per-domain counts this listing reads. Check the daemon and the CLI are the same version with: crystalline status".to_string(),
                    );
                        None
                    }
                };
                // The same reply names every virtual domain's declared name,
                // which lives in its MANIFEST engram in the database, out of
                // reach from configuration alone. A daemon from before this
                // field sends none, and the NAME column shows the local name.
                virtual_names = virtual_names_from_status(&data);
                parsed
            }
            IndexRoute::Direct(store) => {
                let result = match store.lock().await.domain_stats().await {
                    Ok(rows) => Some(rows.iter().map(ListedStats::from_stats).collect()),
                    // Open, and still no counts: the index answered the open and not
                    // the question, which is a different state from both "unreachable"
                    // and "never synced" and must not be rendered as either.
                    Err(e) => {
                        not_read = Some(format!(
                            "the index opened, but its per-domain counts could not be read. Look at it with: crystalline doctor --fix. The index reported: {e}"
                        ));
                        None
                    }
                };
                // No daemon (or an explicit override bypassing one): read
                // each virtual domain's MANIFEST engram directly, the way
                // every other standalone read command reaches the index -
                // through the same store this route already opened
                // read-only for the counts above.
                virtual_names = virtual_names_direct(&store, &cfg).await;
                result
            }
            // No index yet is not a failure to read one: a registered domain that
            // was never synced is exactly the "(not indexed)" case below.
            IndexRoute::Absent(_) => Some(Vec::new()),
            IndexRoute::Unreachable(why) => {
                not_read = Some(why);
                None
            }
        },
    };
    if let Some(why) = &not_read
        && !json
    {
        eprintln!("note: engram counts were not read; {why}");
    }
    // Every domain's canonical name and effective aliases, from this
    // machine's own registrations plus, when the route above reached one, a
    // virtual domain's declared name straight from its MANIFEST engram.
    let name_table = NameTable::from_config(&cfg, &virtual_names);
    let stat_for = |name: &str| {
        stats
            .as_ref()
            .and_then(|s| s.iter().find(|d| d.name == name))
    };
    let count_for = |name: &str| -> Option<i64> { stat_for(name).map(|d| d.engrams) };
    // The current host of a file domain in a shared database, `None` when
    // unhosted (every domain in a single-instance deployment, every virtual one).
    // Its label is what a person reads; a row written before labels named
    // the instance carries the id there.
    let host_for = |name: &str| -> Option<(String, String, Option<String>)> {
        stat_for(name).and_then(|d| {
            d.host_instance_id.clone().map(|id| {
                let label = d.host_label.clone().unwrap_or_else(|| id.clone());
                (id, label, d.host_heartbeat_at.clone())
            })
        })
    };

    if json {
        let domains: Vec<serde_json::Value> = cfg
            .domains
            .iter()
            .map(|(name, entry)| {
                // Env-defined domains carry `"source": "env"`; file entries
                // carry `"config"`, so a caller can tell which is which.
                let source = if loaded.overlay.env_domain(name).is_some() {
                    "env"
                } else {
                    "config"
                };
                serde_json::json!({
                    "name": name,
                    "kind": if entry.is_virtual() { "virtual" } else { "file" },
                    "path": entry.file_path().map(|p| p.display().to_string()),
                    "engrams": count_for(name),
                    "source": source,
                    "host": host_for(name).map(|(id, label, hb)| serde_json::json!({
                        "instance_id": id,
                        "label": label,
                        "heartbeat_at": hb,
                    })),
                    "canonical_name": name_table.canonical(name).unwrap_or(name),
                    "aliases": name_table.aliases(name),
                    "shadowed": name_table.is_shadowed(name),
                })
            })
            .collect();
        // `engrams: null` alone cannot tell "not synced yet" from "nobody
        // read the index", and those want opposite reactions from a reader.
        // `counts` says which, and carries the helper's words when the
        // counts are missing.
        let counts = match &not_read {
            Some(why) => serde_json::json!({ "read": false, "reason": why }),
            None => serde_json::json!({ "read": true }),
        };
        println!(
            "{}",
            serde_json::json!({ "domains": domains, "counts": counts })
        );
        return Ok(());
    }

    if cfg.domains.is_empty() {
        println!("No domains registered. Add one with: crystalline domain add <name> <path>");
        return Ok(());
    }
    for (name, entry) in &cfg.domains {
        // A virtual domain reports "(virtual)" where a file domain shows its root.
        let mut location = entry
            .file_path()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(virtual)".to_string());
        // An env-defined domain is marked so it reads as managed by its
        // variable, not the config file.
        if loaded.overlay.env_domain(name).is_some() {
            location.push_str(" (env)");
        }
        // In a shared database a file domain names the instance that hosts
        // it, along with how recently it last heartbeat.
        let host = host_for(name)
            .map(|(_, label, hb)| {
                let heartbeat = hb.as_deref().map(relative_time).unwrap_or_default();
                if heartbeat.is_empty() {
                    format!("\thosted by {label}")
                } else {
                    format!("\thosted by {label} (heartbeat {heartbeat})")
                }
            })
            .unwrap_or_default();
        // The NAME column shows the local name alone, unless the canonical
        // name (the MANIFEST `domain_name`) differs from it, in which case
        // both appear as `local (canonical)`. ALIASES lists the former names
        // that still resolve, `-` when there are none; `shadowed` marks a
        // domain whose own canonical name is claimed by another domain's
        // local name here, and so never appears in a link written that way.
        let canonical = name_table.canonical(name).unwrap_or(name);
        let name_col = if canonical != name.as_str() {
            format!("{name} ({canonical})")
        } else {
            name.clone()
        };
        let aliases = name_table.aliases(name);
        let aliases_col = if aliases.is_empty() {
            "-".to_string()
        } else {
            aliases.join(", ")
        };
        let shadowed = if name_table.is_shadowed(name) {
            "\tshadowed"
        } else {
            ""
        };
        // ALIASES (and the `shadowed` marker beside it) sits right after the
        // count, at a fixed column, whether or not this row also carries a
        // host field: `host` already brings its own leading tab, so it goes
        // last rather than splitting the columns that are always there from
        // the one that only sometimes is.
        match count_for(name) {
            Some(n) => {
                println!("{name_col}\t{location}\t{n} engrams\t{aliases_col}{shadowed}{host}")
            }
            None if not_read.is_some() => {
                println!("{name_col}\t{location}\t(counts not read)\t{aliases_col}{shadowed}{host}")
            }
            None => {
                println!("{name_col}\t{location}\t(not indexed)\t{aliases_col}{shadowed}{host}")
            }
        }
    }
    Ok(())
}

// --- sync --------------------------------------------------------------------

/// Sync one or all registered domains, optionally embedding new chunks after,
/// into an index its dispatch already reached through [`reach_index`]. Taking
/// the opened store rather than opening one keeps the daemon-or-direct
/// decision in `main.rs`'s dispatch layer, where `reindex` and `status` make
/// the same one.
/// What a `crystalline sync` was asked for beside the domain.
#[derive(Debug, Clone, Copy, Default)]
pub struct SyncFlags {
    /// Embed new chunks after the sync.
    pub embed: bool,
    /// Take the host lock over from another live instance (shared database).
    pub take_over: bool,
    /// End an unresolved host move by deleting the rows this disk lacks.
    pub accept_disk: bool,
}

pub async fn sync(
    store: Arc<StoreLock<dyn Store>>,
    cfg: &GlobalConfig,
    only: Option<&str>,
    flags: SyncFlags,
    json: bool,
) -> Result<()> {
    let targets = select_domains(cfg, only)?;
    let host = DirectHost::of(&store, cfg).await?;
    let mut claimed = Vec::new();
    let walked = sync_targets(
        &store,
        cfg,
        only,
        targets,
        flags,
        host.as_ref(),
        &mut claimed,
        json,
    )
    .await;
    if let Some(host) = &host {
        host.release(&store, &claimed).await;
    }
    let reports = walked?;

    if json {
        println!("{}", serde_json::to_string(&reports)?);
    } else {
        for r in &reports {
            print_report(r);
        }
    }

    if flags.embed {
        let store = store.lock().await;
        embed_pass(&*store, cfg).await?;
    }

    // Any sync, not just a full reindex, is a snapshot-preparation verb: a
    // downstream pipeline may ship index.db as a single file (sidecars
    // deleted), so the delta this sync just wrote must not sit stranded in
    // the WAL. Merge and shrink it now rather than waiting for a natural
    // checkpoint. A no-op on Postgres (no local WAL file).
    {
        let store = store.lock().await;
        store.checkpoint_wal().await?;
    }

    // A file that failed to read, parse or upsert is a real failure, not a
    // shrug: `doctor` exits 1 on a problem and `verify` exits 2, so a sync
    // that printed a `failed:` line and still exited 0 was the outlier, and a
    // CI step piping through it could not see the partial failure at all.
    // The full report (JSON included) has already printed above, so a
    // `--json` consumer still gets the complete document before this fails
    // the process. The direct path has no equivalent of a whole domain
    // skipped by a scan error: `scan_domain` above is called with `?`, so
    // that class ends the walks and fails the command rather than being
    // collected here - `scan_failed` is always empty on this path, and
    // only the daemon-routed path in `sync_dispatch` (`main.rs`) passes one.
    if let Some(err) = sync_failure(&reports, &[]) {
        return Err(err);
    }
    Ok(())
}

/// The walk of every target of [`sync`], with the cross-domain pass at the
/// end. On a shared database each file domain is claimed first, as the
/// daemon's sync claims it: a domain another live instance hosts is refused
/// when it was named and left out of a full sync, and every lock taken is
/// pushed onto `claimed` for the caller to release, error or not.
#[allow(clippy::too_many_arguments)]
async fn sync_targets(
    store: &Arc<StoreLock<dyn Store>>,
    cfg: &GlobalConfig,
    only: Option<&str>,
    targets: Vec<(String, DomainEntry)>,
    flags: SyncFlags,
    host: Option<&DirectHost>,
    claimed: &mut Vec<(crystalline_index::DomainId, crystalline_index::HostLease)>,
    json: bool,
) -> Result<Vec<crystalline_index::SyncReport>> {
    let params = chunk_params(cfg);

    // Each domain this run applied, paired with the report its apply produced,
    // for the final cross-domain resolution pass below.
    let mut applied: Vec<(crystalline_index::DomainId, crystalline_index::SyncReport)> = Vec::new();
    // The same domains by name and folder, in the same order.
    let mut walked = Vec::new();
    let walk = walk_targets(
        store,
        only,
        &targets,
        &params,
        flags,
        host,
        claimed,
        json,
        &mut applied,
        &mut walked,
    )
    .await;
    let walk = match walk {
        Err(e) if only.is_some() => return Err(e),
        walk => walk,
    };

    // Every walk is in; now the rows an older parser derived. After the
    // walks, so a small domain never waits for the comparison of a large one,
    // and after a walk that ended in an error too: a domain that fails every
    // time must not keep the others behind.
    let mut refused = Vec::new();
    let after: Result<()> = async {
        for ((name, path), (domain, report)) in walked.iter().zip(&mut applied) {
            let mut reparsed = crystalline_index::SyncReport::default();
            let run = direct_reparse(store, name, *domain, Some(path), &params, host)
                .await
                .run(&mut reparsed)
                .await;
            report.add_reparse(reparsed);
            match run {
                Ok(run) => {
                    if let Some(run) = run.filter(|_| !json) {
                        print_reparsed(name, run);
                    }
                }
                // The walk is in, the rest of the comparison is the new host's.
                Err(e @ crystalline_index::IndexError::NotHost(_)) if only.is_none() => {
                    eprintln!("skipped: {e}");
                }
                Err(e) => bail!("sync of '{name}' failed: {e}"),
            }
        }
        // Virtual domains have no files to sync, but a parser change leaves their
        // stored rows behind, and the daemon's own reparse is not here to catch it
        // up. One with an engram the index refused is reported, as a daemon does.
        for (name, entry) in &targets {
            if resolve_domain_path(entry).is_some() {
                continue;
            }
            let Some(domain) = store.lock().await.domain_id(name).await? else {
                continue;
            };
            let mut report = crystalline_index::SyncReport {
                domain: name.clone(),
                ..Default::default()
            };
            let run = direct_reparse(store, name, domain, None, &params, None)
                .await
                .run(&mut report)
                .await
                .map_err(|e| anyhow!("sync of '{name}' failed: {e}"))?;
            if let Some(run) = run.filter(|_| !json) {
                print_reparsed(name, run);
            }
            if !report.failed.is_empty() {
                refused.push(report);
            }
        }

        // Every domain of this run is in now, so a reference that pointed forward
        // into a domain later in the loop resolves here rather than waiting for the
        // next sync. A single-domain run is a no-op inside the pass.
        {
            let store = store.lock().await;
            resolve_forward_refs(&*store, &mut applied)
                .await
                .map_err(|e| anyhow!("resolving forward references failed: {e}"))?;
        }
        Ok(())
    }
    .await;
    // The error of the walk is the one to report.
    walk?;
    after?;
    Ok(applied
        .into_iter()
        .map(|(_, report)| report)
        .chain(refused)
        .collect())
}

/// The walks of [`sync_targets`], one file domain after another. After an
/// error `applied` and `walked` hold the domains applied before it.
#[allow(clippy::too_many_arguments)]
async fn walk_targets(
    store: &Arc<StoreLock<dyn Store>>,
    only: Option<&str>,
    targets: &[(String, DomainEntry)],
    params: &crystalline_index::ChunkParams,
    flags: SyncFlags,
    host: Option<&DirectHost>,
    claimed: &mut Vec<(crystalline_index::DomainId, crystalline_index::HostLease)>,
    json: bool,
    applied: &mut Vec<(crystalline_index::DomainId, crystalline_index::SyncReport)>,
    walked: &mut Vec<(String, PathBuf)>,
) -> Result<()> {
    for (name, entry) in targets {
        let Some(path) = resolve_domain_path(entry) else {
            continue;
        };
        // A large domain's walk-and-hash pass can take a while with no
        // other output in between; say which domain is in flight before it
        // starts, the same way `embed_pass` announces each batch.
        if !json {
            eprintln!("syncing {name}...");
        }
        // First lock window: snapshot the stamps; scan with no lock held so the
        // walk-and-hash pass does not block concurrent readers; second window:
        // apply transactionally with the TOCTOU guards.
        let (domain, snapshot) = {
            let store = store.lock().await;
            let domain = store
                .upsert_domain(name, Some(&path.to_string_lossy()), DomainKind::File)
                .await?;
            if let Some(host) = host {
                match host.claim(&*store, domain, flags.take_over).await? {
                    DirectClaim::Taken(lease) => claimed.push((domain, lease)),
                    DirectClaim::Refused(holder) => {
                        let refusal = direct_host_refusal(name, &holder);
                        if only.is_some() {
                            bail!(refusal);
                        }
                        eprintln!("skipped: {refusal}");
                        continue;
                    }
                }
            }
            let snapshot = store.file_stamps(domain).await?;
            (domain, snapshot)
        };
        let mut scan = scan_domain(name, &path, snapshot, params, false).await?;
        if flags.accept_disk {
            scan.accept_disk();
        }
        if let Some(host) = host {
            scan.walked_by(&host.instance_id);
        }
        let applied_scan = {
            let store = store.lock().await;
            apply_scan(&*store, domain, scan).await
        };
        let report = match applied_scan {
            Ok(report) => report,
            // Another instance took the domain over while this walk ran:
            // nothing was written. A named sync fails, a full one goes on.
            Err(
                e @ (crystalline_index::IndexError::NotHost(_)
                | crystalline_index::IndexError::HostMoveChanged(_)),
            ) if only.is_none() => {
                eprintln!("skipped: {e}");
                continue;
            }
            Err(e) => bail!("sync of '{name}' failed: {e}"),
        };
        applied.push((domain, report));
        walked.push((name.clone(), path));
    }
    Ok(())
}

/// The error `sync` fails with when either failure class is present, or
/// `None` when both are empty. Shared by both ways a sync can run - directly,
/// above, and daemon-routed through `sync_dispatch` in `main.rs`, which reads
/// both classes back out of the daemon's own JSON and calls this too - so the
/// wording and the trigger condition can never drift apart between the two
/// paths, and a user cannot tell which one handled their command from the
/// failure alone.
///
/// The two classes mean different things to a person, so a combined failure
/// names both rather than merging them into one count: a file in `reports[].failed`
/// is theirs to edit (bad frontmatter, most often), while a domain in
/// `scan_failed` could not be scanned at all, which is usually a path or
/// permission problem - not something a file edit fixes.
pub(crate) fn sync_failure(
    reports: &[crystalline_index::SyncReport],
    scan_failed: &[(String, String)],
) -> Option<anyhow::Error> {
    let failed_count: usize = reports.iter().map(|r| r.failed.len()).sum();
    if failed_count == 0 && scan_failed.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    if failed_count > 0 {
        let domains: Vec<&str> = reports
            .iter()
            .filter(|r| !r.failed.is_empty())
            .map(|r| r.domain.as_str())
            .collect();
        parts.push(format!(
            "{} to sync in {}: {}",
            plural(failed_count, "file failed", "files failed"),
            plural(domains.len(), "domain", "domains"),
            domains.join(", ")
        ));
    }
    if !scan_failed.is_empty() {
        let domains: Vec<&str> = scan_failed.iter().map(|(name, _)| name.as_str()).collect();
        parts.push(format!(
            "{} could not be scanned at all, usually a path or permission problem: {}",
            plural(scan_failed.len(), "domain", "domains"),
            domains.join(", ")
        ));
    }
    Some(anyhow!(parts.join("; ")))
}

// --- reindex -----------------------------------------------------------------

/// The error a reindex on the daemon ends with after its answer is printed,
/// or `None` when it reindexed every domain. `failed` in the answer names the
/// domains it could not bring up to date while it went on with the others. The
/// files a domain could not read are in that domain's report, and are none.
pub(crate) fn reindex_failure(answer: &serde_json::Value) -> Option<anyhow::Error> {
    let failed = answer.get("failed")?.as_array()?;
    let domains: Vec<&str> = failed.iter().filter_map(|f| f["domain"].as_str()).collect();
    if domains.is_empty() {
        return None;
    }
    Some(anyhow!(
        "{} could not be reindexed: {}. The answer says why under \"failed\". The reindex went on with the other domains",
        plural(domains.len(), "domain", "domains"),
        domains.join(", ")
    ))
}

/// Reindex all domains: `full` re-reads every file rather than only the ones
/// whose stamp moved, `wipe` destroys the index first and rebuilds it from
/// scratch.
///
/// The two are different operations and the flags do not combine. A forced
/// reindex destroys nothing - every domain serves its previous complete rows
/// until its own rebuild commits, and an unchanged chunk keeps its embedding -
/// so an interruption costs a re-run rather than an hour of re-embedding. A
/// wipe is for the case nothing else can fix, a database file that will not
/// open, and its cost is the whole embedding corpus; its store was opened
/// resiliently by the dispatch above, which is what discards an unopenable
/// file.
///
/// The loop itself is [`crystalline_index::reindex_domains`], shared with the
/// daemon's `ctl reindex`, so the two paths cannot drift apart in what they
/// re-read, in what order they rebuild or in the passes they end with.
pub async fn reindex(
    store: Arc<StoreLock<dyn Store>>,
    cfg: &GlobalConfig,
    full: bool,
    wipe: bool,
    embed: bool,
    json: bool,
) -> Result<()> {
    let targets = select_domains(cfg, None)?;
    let params = chunk_params(cfg);

    // Set by the resilient open when the database it found would not open at
    // all: those bytes were renamed aside rather than deleted, and the run says
    // where they went. Read before the wipe, since the wipe is what this is
    // reporting on.
    let set_aside = if wipe {
        store.lock().await.set_aside_database()
    } else {
        None
    };

    // A wipe destroys everything in the database and rebuilds from the files on
    // disk, so it is only ever safe when the files are the whole truth. A
    // virtual domain's engrams live nowhere else: wiping them is not a rebuild,
    // it is deleting knowledge, and no rebuild afterwards can bring them back.
    // Refuse rather than quietly doing something narrower than the verb's name,
    // and name the way out.
    //
    // The question here is asked of the DATABASE, not of this config. `Store::wipe`
    // is unscoped - thirteen bare deletes ending in `domain` - so what is at
    // risk is every virtual domain the index holds, and the two are routinely
    // not the same set: a domain dropped from the config keeps its rows until
    // something collects them (the whole orphaned-rows surface exists for that
    // state), and `--db`/`--config`, the flags that force this direct path in
    // the first place, are the documented way to point a narrower config at a
    // wider index. Asking only `cfg.domains` here would wave the wipe through in
    // exactly the cases those flags exist for.
    //
    // The config IS asked, one frame up in `reindex_dispatch`, and the two
    // guards are complements rather than a contradiction: this one is the
    // precise question and can only be asked once the index opens, so it cannot
    // fire in the state `--wipe` exists for, where the file does not open at all
    // and a fresh empty database has taken its place. The config is the only
    // signal left there. Neither is sufficient; both are cheap.
    if wipe {
        let store = store.lock().await;
        let stats = store
            .domain_stats()
            .await
            .map_err(|e| anyhow!("could not read the index before wiping it: {e}"))?;
        let virtual_domains: Vec<&str> = stats
            .iter()
            .filter(|d| d.kind == DomainKind::Virtual)
            .map(|d| d.name.as_str())
            .collect();
        if !virtual_domains.is_empty() {
            let exports: String = virtual_domains
                .iter()
                .map(|name| format!("\n  crystalline domain export <dir> --domain {name}"))
                .collect();
            bail!(
                "refusing to wipe: the index holds {} whose engrams live nowhere else, so a wipe would delete them for good: {}. The index opened, so copying them out works - do that first, then wipe:{}\n  crystalline reindex --wipe\n\nOr rebuild without destroying anything: crystalline reindex --full",
                plural(virtual_domains.len(), "virtual domain", "virtual domains"),
                virtual_domains.join(", "),
                exports
            );
        }
        store
            .wipe()
            .await
            .map_err(|e| anyhow!("wiping the index failed: {e}"))?;
    }

    // Only the file domains have files to (re)index. A virtual domain's rows
    // are its source of truth and are never rebuilt from anything.
    let file_targets: Vec<(String, PathBuf)> = targets
        .into_iter()
        .filter_map(|(name, entry)| resolve_domain_path(&entry).map(|p| (name, p)))
        .collect();

    // A wipe left nothing to compare against, so its rebuild is forced too:
    // every file is read, and the prefilter has no stamps to skip against
    // anyway.
    let rebuild = if wipe {
        Some(RebuildKind::Wipe)
    } else if full {
        Some(RebuildKind::Full)
    } else {
        None
    };
    // On a shared database each domain is claimed as the daemon's reindex
    // claims it: a domain another live instance hosts is left alone, and a
    // walk applies only while the claim holds.
    let host = DirectHost::of(&store, cfg).await?;
    let hooks = DirectReindexHooks {
        host: host.as_ref(),
        claimed: std::sync::Mutex::new(Vec::new()),
    };
    let reindexed = reindex_domains(&*store, &file_targets, &params, rebuild, &hooks).await;
    if let Some(host) = &host {
        let claimed = std::mem::take(&mut *hooks.claimed.lock().unwrap());
        host.release(&store, &claimed).await;
    }
    let reports = reindexed?;

    // The rebuilt base rows are in; now the rows no file on disk describes. An
    // overlay draft is one actor's private version of a path and it lives
    // nowhere but the index, so a wipe takes it and no walk can bring it back -
    // the mirror under the state directory is what can, and this is the moment
    // to read it. Runs on every reindex, not only a wipe: it costs one
    // directory read per domain when there is nothing to restore, and a
    // daemonless installation has no other pass that would ever heal a draft.
    let drafts_restored = restore_overlay_journals(&store, &file_targets, &params).await;

    if json {
        println!(
            "{}",
            serde_json::json!({
                "full": full,
                "wipe": wipe,
                "reports": reports,
                "drafts_restored": drafts_restored,
                "set_aside": set_aside.as_ref().map(|p| p.display().to_string()),
            })
        );
    } else {
        println!(
            "Reindex ({}) complete",
            if wipe {
                "wiped and rebuilt"
            } else if full {
                "full"
            } else {
                "incremental"
            }
        );
        for r in &reports {
            print_report(r);
        }
        if drafts_restored > 0 {
            println!(
                "  {} restored from the overlay journal",
                plural(drafts_restored as usize, "draft", "drafts")
            );
        }
        if let Some(aside) = &set_aside {
            println!(
                "  the database that would not open was set aside at {}, not deleted; remove it once you are satisfied with the rebuild",
                aside.display()
            );
        }
    }

    // The driver already checkpointed what the rebuild wrote, but the embed
    // pass runs after it, so its vectors need their own merge before a
    // downstream pipeline ships index.db as a single file with the sidecars
    // deleted. A no-op on Postgres (no local WAL file); on Turso this replaces
    // the downstream Docker image build's shell-out to `sqlite3` for the same
    // purpose.
    if embed {
        let store = store.lock().await;
        embed_pass(&*store, cfg).await?;
        store.checkpoint_wal().await?;
    }
    Ok(())
}

/// Put every mirrored draft back into the rebuilt index, answering with how
/// many rows were written across every domain.
///
/// Best effort, per domain: a journal that could not be read or a row that
/// could not be written is logged and the rebuild still reports what it
/// rebuilt. The scope is the domains this run just rebuilt, which is this
/// path's version of the engine's "never restore into a domain nobody
/// registers" - the targets came from the configuration.
async fn restore_overlay_journals(
    store: &Arc<StoreLock<dyn Store>>,
    targets: &[(String, PathBuf)],
    chunk_params: &ChunkParams,
) -> u64 {
    let state_dir = match crystalline_core::config::state_dir() {
        Ok(dir) => dir,
        Err(e) => {
            tracing::warn!("the overlay journal could not be located: {e}");
            return 0;
        }
    };
    let mut restored = 0u64;
    for (name, root) in targets {
        // A domain with nothing mirrored is not touched at all. That keeps the
        // usual reindex a read of one directory per domain, and - since the
        // driver has already checkpointed the WAL by the time this runs - keeps
        // it from dirtying the WAL again with a write nobody needed.
        let counts = crystalline_service::overlay_journal::journal_counts(&state_dir, name);
        if counts.total == 0 && !counts.unreadable {
            continue;
        }
        let store = store.lock().await;
        let id = match store
            .upsert_domain(name, Some(&root.to_string_lossy()), DomainKind::File)
            .await
        {
            Ok(id) => id,
            Err(e) => {
                tracing::warn!("the overlay journal for '{name}' was not restored: {e}");
                continue;
            }
        };
        match crystalline_service::overlay_journal::restore_into(
            &*store,
            &state_dir,
            name,
            id,
            chunk_params,
        )
        .await
        {
            Ok(n) => restored += n,
            Err(e) => tracing::warn!("the overlay journal for '{name}' was not restored: {e}"),
        }
        // What the restore wrote must not sit stranded in the WAL either: a
        // reindex is a snapshot-preparation verb whichever rows it wrote last.
        if let Err(e) = store.checkpoint_wal().await {
            tracing::debug!("reindex: the WAL checkpoint after the restore did not run: {e}");
        }
    }
    restored
}

// --- status ------------------------------------------------------------------

/// Build the in-process status report in the same shape the daemon's ctl
/// `status` returns (minus its liveness fields and the exposure facts only a
/// serving process recorded - `started_by`, `http`, `allowed_hosts`), so both
/// paths render through [`render_status`] and `--json` yields one stable shape
/// either way. Reads whatever [`reach_index`] reached, and is the one verb
/// here that refuses rather than degrading: a status with no numbers in it
/// would be a report about nothing.
pub async fn status_value(route: IndexRoute, cfg: &GlobalConfig) -> Result<serde_json::Value> {
    let registered: Vec<String> = cfg.domains.keys().cloned().collect();
    let store = match route {
        IndexRoute::Direct(store) => store,
        // No index on this machine yet: the same "nothing synced" report the
        // direct path used to build for an absent database file.
        IndexRoute::Absent(db) => {
            let mut report = serde_json::json!({
                "indexed": false,
                "db_path": db.display().to_string(),
                "registered": registered,
            });
            if let Some(share_identity) = share_identity_report(cfg) {
                report["share_identity"] = share_identity;
            }
            return Ok(report);
        }
        IndexRoute::Unreachable(why) => return Err(index_unreachable("status", &why)),
        // The dispatch renders the daemon's own report and never sends one
        // here, but the daemon's report IS this function's return shape, so
        // handing it straight back is the honest total answer.
        IndexRoute::Daemon(data) => return Ok(data),
    };
    let store = store.lock().await;
    let info = store
        .store_info()
        .await
        .map_err(|e| anyhow!("could not read store info: {e}"))?;
    let stats = store
        .domain_stats()
        .await
        .map_err(|e| anyhow!("could not read domain stats: {e}"))?;
    let coverage = store
        .embedding_coverage()
        .await
        .map_err(|e| anyhow!("could not read embedding coverage: {e}"))?;
    let reflection = store
        .embedding_coverage_of(crystalline_index::ChunkTable::Reflection)
        .await
        .map_err(|e| anyhow!("could not read reflection embedding coverage: {e}"))?;

    // Coverage for the active model: how many chunks are embedded with it, and
    // whether hybrid search is therefore available.
    let active_model = configured_model_id(cfg.embeddings.as_ref());
    let active_embedded = coverage.embedded_for(&active_model);
    let hybrid_available = coverage.has_active_embeddings(&active_model);

    // The contradiction check as the config sets it. A direct read has no
    // worker: pending, failing pairs, a failed load and an incomplete
    // embedding pass are all things only a daemon's own pass has seen, so
    // they read null/false here rather than a guess - `contradictions_lines`
    // renders that as "not counted yet", never as `0` (lesson 37/62).
    let contradiction_setting = cfg.evolve_contradictions().to_string();
    let contradiction_model =
        crystalline_index::nli::NliProfile::from_setting(&contradiction_setting)
            .map(crystalline_index::nli::nli_model);
    let line_floor = crystalline_index::embed::line_similarity_floor(&active_model);
    let scored_pairs = match contradiction_model {
        Some(m) => store
            .scored_pair_count(m.repo)
            .await
            .map_err(|e| anyhow!("could not count scored contradiction pairs: {e}"))?,
        None => 0,
    };

    // `hosted_here` as the daemon's report carries it, so the status line
    // offers the remedy only where it would be accepted. Only a shared
    // database has host locks; this machine's id is read, never created.
    let this_instance = if store.shares_database() {
        crystalline_core::config::instance_id_path()
            .ok()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|id| id.trim().to_string())
    } else {
        None
    };
    let stats: Vec<serde_json::Value> = stats
        .iter()
        .map(|s| {
            let mut v = serde_json::to_value(s).unwrap_or(serde_json::Value::Null);
            if let serde_json::Value::Object(map) = &mut v {
                let hosted_here = this_instance.is_some()
                    && s.host_instance_id.as_deref() == this_instance.as_deref();
                map.insert("hosted_here".to_string(), serde_json::json!(hosted_here));
            }
            v
        })
        .collect();
    let mut report = serde_json::json!({
        "indexed": true,
        "fts_mode": info.fts_mode,
        "schema_version": info.schema_version,
        "db_path": info.db_path,
        "db_size": info.db_size,
        "domains": stats,
        "registered": registered,
        "embeddings": {
            "active_model": active_model,
            "embedded_chunks": active_embedded,
            "total_chunks": coverage.total_chunks,
            "hybrid_available": hybrid_available,
            "backlog": coverage.backlog_for(&active_model) + reflection.backlog_for(&active_model),
            "models": coverage.models,
        },
        "contradictions": {
            "profile": contradiction_setting,
            "model": contradiction_model.map(|m| m.id),
            "pending_pairs": null,
            "failing_pairs": null,
            "scored_pairs": scored_pairs,
            "last_error": null,
            "load_failed": false,
            "load_retry": false,
            "read_only": false,
            "embedding_pending": false,
            // The line floor belongs to the configured embedding model, so a
            // direct read can name a missing one; line counts are a daemon's
            // own walk and stay null here (lesson 37/62).
            "embedding_model": active_model,
            "line_floor": line_floor,
            "line_floor_missing": contradiction_model.is_some() && line_floor.is_none(),
            "lines_embedded": null,
            "lines_eligible": null,
        },
    });
    if let Some(share_identity) = share_identity_report(cfg) {
        report["share_identity"] = share_identity;
    }
    // The daemon's two reflection keys, under its rule: only while a
    // Reflection holds a chunk, so the output stays byte-stable without one.
    if reflection.total_chunks > 0
        && let Some(emb) = report["embeddings"].as_object_mut()
    {
        emb.insert(
            "reflection_chunks".to_string(),
            serde_json::json!(reflection.total_chunks),
        );
        emb.insert(
            "reflection_embedded_chunks".to_string(),
            serde_json::json!(reflection.embedded_for(&active_model)),
        );
    }
    Ok(report)
}

/// The `share_identity` block of a direct `status`, as the daemon's report has
/// it: only where shares exist at all. No engine here and no keychain read on a
/// status: the App is asked of what is cheap to read.
fn share_identity_report(cfg: &GlobalConfig) -> Option<serde_json::Value> {
    if !cfg.github_enabled() {
        return None;
    }
    let api_url = cfg.github.as_ref().and_then(|g| g.api_url.clone());
    let home = match test_token_store_dir() {
        Some(dir) => Some(crystalline_service::engine::AppHome::new(
            api_url, dir, true,
        )),
        None => config::origins_state_dir()
            .ok()
            .map(|dir| crystalline_service::engine::AppHome::new(api_url, dir, false)),
    };
    let app = home.map_or(crystalline_core::config::GithubAppPresence::None, |home| {
        home.presence(&crystalline_service::EnvOverlay::from_process_env().unwrap_or_default())
    });
    let share_identity = crystalline_core::config::EffectiveShareIdentity::resolve(
        cfg.github_share_identity_setting(),
        app,
    );
    Some(serde_json::json!({
        // Unknown while it would depend on an App sealed in the database.
        "mode": share_identity.is_checked().then(|| share_identity.mode.as_str()),
        "default": share_identity.is_default(),
        "reason": share_identity.reason_text(),
    }))
}

/// One human line for a report's `share_identity` block, when it has one.
fn print_share_identity(data: &serde_json::Value) {
    let reason = data["share_identity"]["reason"].as_str().unwrap_or("?");
    match data["share_identity"]["mode"].as_str() {
        Some(mode) => println!("Shares run on: {mode} identity ({reason})"),
        None if data["share_identity"].is_object() => {
            println!("Shares run on: {reason}");
        }
        None => {}
    }
}

/// The one-line reason the contradiction check is not simply "N pairs
/// pending": the configured embedding model has no measured line-similarity
/// floor so V302 does not run, the model itself could not be loaded, a batch
/// failed on some of the pending pairs and they are parked, or a settled
/// domain still has a candidate waiting on its embedding. At most one reason,
/// in that priority order - L1 asks for a single short phrase naming the
/// reason, not a list - and `None` when nothing beyond an ordinary unfinished
/// pass is going on.
/// Shared by [`contradictions_lines`] and doctor's row so the two surfaces
/// can never give a different diagnosis for the same state (lesson 36).
pub(crate) fn contradiction_wait_reason(c: &serde_json::Value) -> Option<String> {
    if c["line_floor_missing"].as_bool().unwrap_or(false) {
        let model = c["embedding_model"]
            .as_str()
            .unwrap_or("the configured model");
        return Some(format!(
            "not run: the embedding model '{model}' has no measured line-similarity floor"
        ));
    }
    if c["load_failed"].as_bool().unwrap_or(false) {
        return c["last_error"]
            .as_str()
            .map(|e| format!("the model could not be loaded: {e}"));
    }
    if let Some(n) = c["failing_pairs"].as_u64().filter(|n| *n > 0) {
        return c["last_error"]
            .as_str()
            .map(|e| format!("{n} {} failing: {e}", pair_word(n)));
    }
    if c["embedding_pending"].as_bool().unwrap_or(false) {
        return Some("embedding not finished for some candidates".to_string());
    }
    None
}

/// ", lines E/L embedded" when the report carries both counts, else nothing.
/// Shared with doctor's row.
pub(crate) fn lines_embedded_suffix(c: &serde_json::Value) -> String {
    match (c["lines_embedded"].as_u64(), c["lines_eligible"].as_u64()) {
        (Some(embedded), Some(eligible)) => format!(", lines {embedded}/{eligible} embedded"),
        _ => String::new(),
    }
}

/// "pair" for one, "pairs" otherwise.
pub(crate) fn pair_word(n: u64) -> &'static str {
    if n == 1 { "pair" } else { "pairs" }
}

/// The remedy for a load failure, on its own lines, never folded into the
/// reason sentence above it (lesson 36's copy-paste test), and `None` when
/// nothing is stuck. A failed download is tried again by the daemon on its
/// own, so it gets a note rather than a command. A build error waits for
/// `evolve.contradictions` to be set again or for a restart (Task 6), and on
/// a read-only daemon, which refuses the setting, only a restart. Only ever
/// `Some` on the daemon path: `load_failed` is always `false` on a direct
/// read, which has no worker to have failed. Shared with doctor's row so the
/// two surfaces name the same fix.
pub(crate) fn contradiction_reload_remedy(c: &serde_json::Value) -> Option<Vec<String>> {
    if !c["load_failed"].as_bool().unwrap_or(false) {
        return None;
    }
    if c["load_retry"].as_bool().unwrap_or(false) {
        return Some(vec![
            "  the download is tried again on its own, the wait doubling from five minutes up to an hour"
                .to_string(),
        ]);
    }
    if c["read_only"].as_bool().unwrap_or(false) {
        return Some(vec![
            "  not retried until the daemon restarts (it serves read-only and refuses the setting); restart the daemon"
                .to_string(),
        ]);
    }
    let profile = c["profile"].as_str().unwrap_or("<profile>");
    Some(vec![
        "  not retried until evolve.contradictions is set again or the daemon restarts; run:"
            .to_string(),
        format!("  crystalline config set evolve.contradictions {profile}"),
    ])
}

/// The status lines about the contradiction check: one line, plus a remedy
/// when a load failure is stuck, plus nothing when the report predates this
/// block (an older daemon), rather than a guess. `pending_pairs` absent
/// renders as "not counted yet", never `0` (lesson 37/62): a fresh daemon
/// that has not walked yet and a standalone read with no worker both mean
/// "unknown", not "nothing pending".
pub(crate) fn contradictions_lines(data: &serde_json::Value) -> Vec<String> {
    let Some(c) = data.get("contradictions") else {
        return Vec::new();
    };
    let Some(model) = c["model"].as_str() else {
        // A configured value this build does not know (a development build's
        // removed profile, or a hand edit) runs as off; say so and what is
        // accepted, instead of a bare "off" that hides the stale setting.
        let unknown = c["profile"]
            .as_str()
            .and_then(crystalline_index::nli::unknown_setting_note);
        return match unknown {
            Some(note) => vec![format!("Contradictions: off ({note})")],
            None => vec!["Contradictions: off".to_string()],
        };
    };
    let profile = c["profile"].as_str().unwrap_or_default();
    let pending = match c["pending_pairs"].as_u64() {
        Some(n) => format!("{n} {} pending", pair_word(n)),
        None => "not counted yet".to_string(),
    };
    let mut line = format!("Contradictions: {profile} ({model}), {pending}");
    line.push_str(&lines_embedded_suffix(c));
    // The loaded model's device, as on the embeddings line; absent while no
    // model is in memory and from an older daemon, so no guess.
    if let Some(device) = c["device"].as_str() {
        line.push_str(&format!(", device: {device}"));
    }
    if let Some(reason) = contradiction_wait_reason(c) {
        line.push_str(&format!(", {reason}"));
    }
    let mut lines = vec![line];
    if let Some(remedy) = contradiction_reload_remedy(c) {
        lines.extend(remedy);
    }
    lines
}

/// The status line about embeddings: coverage, model and default search, then
/// the device the loaded local model runs on when the report carries one (a
/// remote provider, no provider and an older daemon's report carry none).
pub(crate) fn embeddings_line(emb: &serde_json::Value) -> String {
    let mut line = format!(
        "Embeddings: {}/{} chunks embedded with '{}', default search: {}",
        emb["embedded_chunks"].as_u64().unwrap_or(0),
        emb["total_chunks"].as_u64().unwrap_or(0),
        emb["active_model"].as_str().unwrap_or(""),
        if emb["hybrid_available"].as_bool().unwrap_or(false) {
            "hybrid"
        } else {
            "text"
        }
    );
    if let Some(device) = emb["device"].as_str() {
        line.push_str(&format!(", device: {device}"));
    }
    line
}

/// The lines under the embeddings line: the backlog, always, and the pause
/// while background embedding is paused. The backlog comes from the
/// embeddings block, or from an older daemon's activity block.
pub(crate) fn embedding_pace_lines(data: &serde_json::Value) -> Vec<String> {
    let emb = &data["embeddings"];
    let mut lines = Vec::new();
    if let Some(paused) = emb.get("paused") {
        lines.push(format!(
            "  embedding: paused until {} ({})",
            paused["until"].as_str().unwrap_or("unknown"),
            paused["kind"].as_str().unwrap_or("unknown")
        ));
    }
    let backlog = emb["backlog"]
        .as_u64()
        .or_else(|| data["activity"]["embedding_backlog"].as_u64());
    if let Some(backlog) = backlog {
        lines.push(format!("  embedding backlog: {backlog} chunks"));
    }
    lines
}

/// Render a status report (the daemon's or the in-process one) as human
/// text. `daemon_note` says where the numbers come from - the one line that
/// keeps a fallback read from masquerading as the daemon's view.
/// The effective `auth.mcp` as `status` and `doctor` show it: the running
/// daemon's own answer when its `status` reply carries one (resolved from the
/// address it binds), else what the configured address gives, which says it
/// is a default when nobody set it.
pub fn auth_mcp_of(
    status: Option<&serde_json::Value>,
    cfg: &crystalline_core::config::GlobalConfig,
) -> crystalline_core::config::McpAuth {
    status
        .and_then(|s| s.get("auth_mcp"))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_else(|| cfg.auth_mcp_configured())
}

pub fn render_status(data: &serde_json::Value, daemon_note: &str) {
    use serde_json::Value;

    println!("Daemon: {daemon_note}");
    print_share_identity(data);
    // Whether MCP over HTTP needs sign-in, and why: the daemon's own answer,
    // or on a direct read the one the configured address gives.
    if let Some(mcp) = data
        .get("auth_mcp")
        .and_then(|v| serde_json::from_value::<crystalline_core::config::McpAuth>(v.clone()).ok())
    {
        println!("auth.mcp: {}", mcp.display());
    }
    // Only the daemon's own report carries these; a direct index read has no
    // daemon to describe, so the line is absent rather than guessed at. The
    // phrasing says "asked to bind" on purpose: these are the exposure facts
    // the daemon recorded on the way up, not a listener this command probed.
    if let Some(started_by) = data.get("started_by").and_then(Value::as_str) {
        // An older daemon does not say which config file it reads.
        if let Some(path) = data.get("config_path").and_then(Value::as_str) {
            println!(
                "Config: {}",
                crystalline_service::shaping::without_verbatim(path)
            );
        }
        let bound = data["http"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| "off".to_string());
        let hosts: Vec<&str> = data["allowed_hosts"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let host_note = if hosts.is_empty() {
            "loopback only".to_string()
        } else {
            hosts.join(", ")
        };
        println!(
            "Exposure: asked to bind HTTP {bound}, Host allow-list {host_note} (started by {started_by})"
        );
        // A bounded life is the Claude Desktop extension's shape; a daemon
        // that outlives its clients has no line, not a "never".
        if let Some(secs) = data.get("idle_exit_secs").and_then(Value::as_u64) {
            println!("Lifetime: exits {secs}s after its last client disconnects");
        }
        // Where the daemon runs: its working directory and, on Windows, its
        // job and package identity. `crystalline doctor` has the full lines
        // and says when one of them could keep another program's files in use.
        if let Some(runs_in) = data
            .get("runs_in")
            .cloned()
            .and_then(|v| serde_json::from_value::<crystalline_service::runs_in::RunsIn>(v).ok())
        {
            println!("Runs in: {}", runs_in.summary());
        }
    }
    let registered: Vec<&str> = data["registered"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    if !data.get("indexed").and_then(Value::as_bool).unwrap_or(true) {
        if registered.is_empty() {
            // Nothing registered at all: pointing at `sync` here would send a
            // first-time user in a circle, since sync has nothing to sync
            // yet either.
            println!("No domains registered yet. Run: crystalline domain add <name> <path>");
        } else {
            println!(
                "No index at {} yet. Run: crystalline sync",
                data["db_path"].as_str().unwrap_or("(unknown)")
            );
            for name in registered {
                println!("{name}\t(not indexed yet)");
            }
        }
        return;
    }

    println!(
        "Index: {} ({} bytes, schema v{}, fts {})",
        data["db_path"].as_str().unwrap_or("(memory)"),
        data["db_size"].as_u64().unwrap_or(0),
        data["schema_version"].as_u64().unwrap_or(0),
        data["fts_mode"].as_str().unwrap_or("unknown")
    );
    println!("{}", embeddings_line(&data["embeddings"]));
    for line in embedding_pace_lines(data) {
        println!("{line}");
    }

    // A Reflection that waits for its restore from the backup branch: no
    // Reflection work runs on it here until the restore is done.
    for waiting in data["reflection_restoring"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(name) = waiting["domain"].as_str() else {
            continue;
        };
        println!(
            "  '{name}': the Reflection is being restored from its backup branch; it opens when that is done"
        );
        if let Some(error) = waiting["last_error"].as_str() {
            println!("    the last try failed: {error}");
        }
        if let Some(at) = waiting["next_try"].as_str() {
            println!("    next try: {at}");
        }
        if waiting["last_error"].is_string() {
            println!(
                "    if the backup can never be read, end the wait: crystalline reflect restore --skip {name}"
            );
        }
    }

    // What a host move left only on another instance of a shared
    // database: one line per domain, until a walk finds the files or a
    // sync with --accept-disk drops their rows.
    for d in data["domains"].as_array().into_iter().flatten() {
        let (Some(name), Some(elsewhere)) = (
            d["name"].as_str(),
            d.get("only_elsewhere")
                .cloned()
                .and_then(|v| serde_json::from_value::<crystalline_index::OnlyElsewhere>(v).ok()),
        ) else {
            continue;
        };
        // The remedy is the host's: an instance that does not host the
        // domain names the host instead. A domain nobody hosts now is
        // claimed by the sync that resolves it, so it gets the remedy.
        let host = d["host_label"]
            .as_str()
            .or(d["host_instance_id"].as_str())
            .filter(|_| !d["hosted_here"].as_bool().unwrap_or(false));
        // A host whose heartbeat is older than the stale threshold is gone
        // for the lock: this instance can take the domain over.
        let stale_before = crystalline_index::claim_window(crystalline_index::stale_secs()).1;
        let stale = d["host_heartbeat_at"]
            .as_str()
            .is_some_and(|at| at < stale_before.as_str());
        match host {
            Some(host) if stale => {
                println!("  '{name}': {}", elsewhere.line_stale_host(host, name))
            }
            Some(host) => println!("  '{name}': {}", elsewhere.line_elsewhere(host)),
            None => println!("  '{name}': {}", elsewhere.line(name)),
        }
    }

    // The rebuild markers, printed directly under the coverage figure they
    // qualify: a number read as normal in the middle of a rebuild is the
    // incident this exists for, so the caveat travels with it rather than
    // sitting somewhere else in the report.
    //
    // The marker is durable and nothing clears it when a process is killed, so
    // it says history, not liveness. A live `reindex` in the daemon's activity
    // snapshot - which a direct read has none of - says a rebuild is running,
    // but not *which* domain's: the activity record carries no domain, so a
    // marker standing from a run that died last week and a rebuild running now
    // on another domain cannot be told apart from here. So the live line says
    // only what is known - a rebuild is running, and this domain is stamped -
    // and never claims the two are the same one. Either way the domain's rows
    // are complete, because a rebuild clears nothing and coverage can only go
    // up across one.
    let rebuild_is_live = data["activity"]["now"]
        .as_array()
        .is_some_and(|now| now.iter().any(|a| a["kind"].as_str() == Some("reindex")));
    for d in data["domains"].as_array().into_iter().flatten() {
        let Some(started) = d["rebuild_started"].as_str() else {
            continue;
        };
        let name = d["name"].as_str().unwrap_or("");
        let kind = d["rebuild_kind"].as_str();
        if rebuild_is_live {
            match kind {
                // A wipe empties the index before it rebuilds, so nothing about
                // "the rows from before it" is true while one runs.
                Some("wipe") => println!(
                    "  a rebuild is running now; '{name}' was stamped {started} by a wipe, which destroyed its rows and every embedding it had before it began"
                ),
                _ => println!(
                    "  a rebuild is running now; '{name}' was stamped {started} and its rows are the ones from before that rebuild lands"
                ),
            }
        } else {
            match kind {
                Some("wipe") => println!(
                    "  a wipe of '{name}' started {started} and did not finish; that domain's rows and every embedding it had were destroyed before it began, so what is there is only what the rebuild managed. Run: crystalline reindex --full"
                ),
                Some("full") => println!(
                    "  a full rebuild of '{name}' started {started} and did not finish; that domain's rows are the ones from before it. Run: crystalline reindex --full"
                ),
                // A marker a binary older than the kind column stamped: say what
                // is known and claim nothing about the rows either way.
                _ => println!(
                    "  a rebuild of '{name}' started {started} and did not finish. Run: crystalline reindex --full"
                ),
            }
        }
    }

    // After the rebuild markers, never between them and the Embeddings figure
    // they qualify: a caveat about a wipe or a rebuild must stay attached to
    // the coverage number it explains, not read as if it were about the
    // contradiction check instead.
    for line in contradictions_lines(data) {
        println!("{line}");
    }

    // What the daemon is doing right now; only its report carries this.
    if let Some(activity) = data.get("activity") {
        let running = activity["now"].as_array().cloned().unwrap_or_default();
        if running.is_empty() {
            println!("Activity: idle");
        }
        for entry in &running {
            let domain = entry["domain"]
                .as_str()
                .map(|d| format!(" '{d}'"))
                .unwrap_or_default();
            println!(
                "Activity: {}{} ({}s)",
                entry["kind"].as_str().unwrap_or("working"),
                domain,
                entry["for_secs"].as_u64().unwrap_or(0)
            );
        }
    }

    let domains = data["domains"].as_array().cloned().unwrap_or_default();
    if domains.is_empty() && registered.is_empty() {
        println!("No domains indexed yet.");
    }
    let mut indexed_names = std::collections::BTreeSet::new();
    for d in &domains {
        let name = d["name"].as_str().unwrap_or("");
        indexed_names.insert(name.to_string());
        let last_sync = d["last_sync"].as_str().map(relative_time);
        println!(
            "{}\t{} engrams, {} observations, {} relations ({} unresolved), {} links ({} unresolved)\tlast sync {}",
            name,
            d["engrams"].as_u64().unwrap_or(0),
            d["observations"].as_u64().unwrap_or(0),
            d["relations"].as_u64().unwrap_or(0),
            d["unresolved_relations"].as_u64().unwrap_or(0),
            d["links"].as_u64().unwrap_or(0),
            d["unresolved_links"].as_u64().unwrap_or(0),
            last_sync.as_deref().unwrap_or("never")
        );
    }
    // Registered domains the index holds no row for yet.
    for name in registered {
        if !indexed_names.contains(name) {
            println!("{name}\t(not indexed yet)");
        }
    }

    // Team-origin schedule: what the background poller has planned and how
    // its last pass went, present only when collaboration is enabled.
    for d in data["origins"]["domains"]
        .as_array()
        .iter()
        .flat_map(|a| a.iter())
    {
        let next = d["next_due"]
            .as_str()
            .and_then(time::parse_rfc3339)
            .map(|t| {
                let secs = t.stamp().since(time::now()).num_seconds();
                if secs > 0 {
                    format!("in {secs}s")
                } else {
                    "due now".to_string()
                }
            })
            .unwrap_or_else(|| "not scheduled".to_string());
        let last = d["last_result"]["outcome"].as_str().unwrap_or("never");
        println!(
            "Origin '{}' ({}): next poll {}, last {}",
            d["domain"].as_str().unwrap_or(""),
            d["repo"].as_str().unwrap_or(""),
            next,
            last
        );
    }
}

// --- model download ----------------------------------------------------------

/// Pre-fetch the local embedding model, printing the cache path and size. Exits
/// non-zero (via the returned error) when the fetch fails or the build has no
/// local embedding support.
pub async fn model_download(config_override: Option<&Path>, json: bool) -> Result<()> {
    let cfg = load(config_override)?.effective;
    let ecfg = embeddings_config(&cfg);
    let download = download_local_model(&ecfg)
        .await
        .map_err(|e| anyhow!("model download failed: {e}"))?;

    let mb = download.bytes as f64 / (1024.0 * 1024.0);
    if json {
        println!(
            "{}",
            serde_json::json!({
                "path": download.path.display().to_string(),
                "bytes": download.bytes,
            })
        );
    } else {
        println!("Model ready at {} ({mb:.1} MB)", download.path.display());
    }
    Ok(())
}

// --- import --------------------------------------------------------------

/// Import a markdown knowledge base with YAML frontmatter into a registered
/// domain: normalize legacy `type` values, backfill temporal metadata, drop
/// sentinel open-ended dates, strip a source permalink prefix and record write
/// provenance where a file carries none. Pure file transformation: never
/// touches the index,
/// the socket or the network.
#[allow(clippy::too_many_arguments)]
pub fn import(
    src: &Path,
    domain: &str,
    map: Option<&Path>,
    strip_prefix: Option<&str>,
    missing_status: crystalline_core::import::MissingStatus,
    dry_run: bool,
    config_override: Option<&Path>,
    json: bool,
) -> Result<()> {
    let cfg = load(config_override)?.effective;
    let entry = cfg.domains.get(domain).ok_or_else(|| {
        anyhow!(
            "no domain named '{domain}' is registered. Register it first: crystalline domain add {domain} <path>"
        )
    })?;
    // The legacy converter targets a file domain's directory. A virtual domain
    // has no directory, so point the user at `crystalline domain import`.
    let domain_dir = resolve_domain_path(entry).ok_or_else(|| {
        anyhow!(
            "domain '{domain}' is virtual and has no directory; load engrams into it with `crystalline domain import <path> --domain {domain}` instead"
        )
    })?;

    let type_map = match map {
        Some(p) => {
            let file: crystalline_core::import::TypeMapFile =
                crystalline_service::load_yaml_without_values(p)
                    .map_err(|e| anyhow!("failed to load --map {}: {e}", p.display()))?;
            crystalline_core::import::merge_type_map(&file.mappings)
        }
        None => crystalline_core::import::default_type_map(),
    };

    let options = crystalline_core::import::ImportOptions {
        src_dir: src.to_path_buf(),
        domain_dir,
        type_map,
        strip_prefix: strip_prefix.map(str::to_string),
        dry_run,
        missing_status,
    };
    let report = crystalline_core::import::import_tree(&options)
        .map_err(|e| anyhow!("import failed: {e}"))?;

    if json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        print_import_report(&report, dry_run);
    }

    // Printed to stderr, never stdout, so `--json` output stays a single
    // parseable value. `import` never auto-syncs; this is only a hint.
    if !dry_run {
        eprintln!("Run: crystalline sync --domain {domain}");
    }
    Ok(())
}

/// The links an import did not take, grouped by why, as the lines both
/// imports print: none when every link was taken.
pub(crate) fn not_taken_lines(not_taken: &[crystalline_core::linked::NotTaken]) -> Vec<String> {
    use crystalline_core::linked::NotTakenReason as Reason;
    let mut lines = Vec::new();
    if not_taken.is_empty() {
        return lines;
    }
    lines.push("Not taken:".to_string());
    for (reason, label) in [
        (Reason::Missing, "no such file"),
        (Reason::Outside, "outside the source folder"),
        (Reason::NotAllowed, "file type not allowed"),
        (Reason::TooLarge, "file too large"),
        (Reason::BadName, "no valid asset name"),
    ] {
        let group: Vec<_> = not_taken.iter().filter(|n| n.reason == reason).collect();
        if group.is_empty() {
            continue;
        }
        lines.push(format!("  {label}:"));
        for n in group {
            lines.push(format!("    {} -> {}", n.note, n.target));
        }
    }
    lines
}

fn print_import_report(r: &crystalline_core::import::ImportReport, dry_run: bool) {
    use std::io::Write as _;

    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    if dry_run {
        writeln!(out, "Dry run: no files were written.").unwrap();
    }
    writeln!(
        out,
        "{} converted, {} copied, {} skipped",
        r.files_converted, r.files_copied, r.files_skipped
    )
    .unwrap();
    writeln!(
        out,
        "{} linked files taken into assets/, {} files no note links copied as they are",
        r.files_linked, r.not_linked
    )
    .unwrap();
    writeln!(
        out,
        "type mapped: {}, temporal backfilled: {}, sentinels dropped: {}, prefixes stripped: {}, collisions: {}",
        r.type_mapped,
        r.temporal_backfilled,
        r.sentinels_dropped,
        r.prefixes_stripped,
        r.collisions
    )
    .unwrap();
    for line in not_taken_lines(&r.not_taken) {
        writeln!(out, "{line}").unwrap();
    }
    for w in &r.warnings {
        writeln!(out, "  warning: {w}").unwrap();
    }
    for f in &r.files {
        if !f.changes.is_empty() {
            writeln!(out, "  {}", f.path).unwrap();
            for c in &f.changes {
                writeln!(out, "    {c}").unwrap();
            }
        }
    }
    out.flush().unwrap();
}

// --- connect github ------------------------------------------------------------

/// The credential `connect github` addresses: this machine's own by default,
/// the machine owner's personal identity under `--personal`, or the account
/// `--as` names (admin use, for a bot identity remote agents share as).
///
/// `--as` is normalized here - trimmed and lowercased - because that is the
/// shape every other layer mints an account name in: the auth store folds a
/// login name exactly this way before storing it, so `--as Bot` and `--as bot`
/// have to address the one credential that account's own Fluid connect would.
/// The token store's allowlist is the belt to that braces, and a name that
/// still fails it is taught HERE, naming the class a name may be drawn from,
/// rather than surfacing the store's generic refusal at the end of a sign-in.
///
/// The rejected name is quoted through `escape_debug`: it failed the allowlist,
/// so unlike everywhere else an identity name is interpolated it may carry a
/// control byte or a terminal escape, and this message is printed to a
/// terminal.
pub(crate) fn connect_identity(
    personal: bool,
    account: Option<&str>,
) -> Result<crystalline_remote::TokenIdentity> {
    use crystalline_remote::TokenIdentity;

    if !personal {
        // clap holds `--as` to `--personal`, so there is no named account to
        // lose here: this is the machine credential, exactly as before.
        return Ok(TokenIdentity::Instance);
    }
    let Some(account) = account else {
        return Ok(TokenIdentity::Personal(
            crystalline_service::engine::OWNER_IDENTITY_NAME.to_string(),
        ));
    };
    let name = account.trim().to_lowercase();
    if !crystalline_remote::valid_identity_name(&name) {
        bail!(
            "'{}' cannot name a personal GitHub identity: an account name may hold only \
             lowercase letters, digits, '.', '_' and '-', and at most {} bytes. Use the \
             account name Crystalline knows this person by.",
            account.escape_debug(),
            crystalline_remote::MAX_IDENTITY_NAME_BYTES
        );
    }
    Ok(TokenIdentity::Personal(name))
}

/// `crystalline connect github`: sign this machine in to GitHub, always
/// in-process (no daemon involved - signing in is this machine's identity,
/// not content, so there is nothing for a daemon to route). A personal
/// access token skips the browser sign-in entirely; otherwise runs the OAuth
/// device flow, printing the short code and verification url unmissably
/// before waiting on it to be confirmed. Works whether or not team domains
/// are turned on yet; prints a one-line hint to turn them on when they are
/// currently off.
///
/// `identity` decides which credential is written: this machine's, or one
/// person's personal one (see [`connect_identity`]). The two are separate
/// credentials in the same store, so connecting a personal identity never
/// disturbs the machine's - and `CRYSTALLINE_GITHUB_TOKEN` only refuses the
/// machine's, since that variable fixes the MACHINE's identity and an instance
/// that sets it is exactly the kind that shares personally.
///
/// `disconnect` forgets the addressed credential instead of connecting one,
/// and is allowed even while `CRYSTALLINE_GITHUB_TOKEN` is set: that variable
/// fixes which identity this machine ACTS as, while a disconnect deletes what
/// is stored, and deleting a stored credential the environment is currently
/// shadowing is a perfectly meaningful thing to want (it is how a machine stops
/// holding a token it no longer uses). The environment is untouched either way;
/// unsetting the variable is what changes who this machine is.
///
/// A daemon that already resolved that credential holds it in a
/// process-lifetime cache and never re-reads a deleted one, so a disconnect
/// here is told to it over the control socket ([`notify_daemon_forgot`]) - a
/// credential is forgotten because somebody wants it to stop working, and
/// "stops working at the next restart" is the wrong answer to that. No daemon
/// running is nothing to tell; a daemon that could not be told is said out
/// loud rather than left to be discovered.
///
/// `token_store_dir` forces the credential to a plain file under that
/// directory instead of the OS keychain, mirroring
/// [`crystalline_service::engine::Engine::with_token_store_dir`]. Test-only:
/// production passes `None` and a real connect writes through the keychain.
pub async fn connect_github(
    token: Option<&str>,
    host: Option<&str>,
    identity: &crystalline_remote::TokenIdentity,
    disconnect: bool,
    config_override: Option<&Path>,
    token_store_dir: Option<&Path>,
    json: bool,
) -> Result<()> {
    let instance = *identity == crystalline_remote::TokenIdentity::Instance;
    let loaded = load(config_override)?;
    if instance && !disconnect && loaded.overlay.github_token().is_some() {
        bail!(
            "this machine's GitHub identity comes from CRYSTALLINE_GITHUB_TOKEN; unset it to sign in interactively"
        );
    }
    let cfg = &loaded.effective;
    // On Postgres the token is sealed in the database, by this process
    // itself (under its own claim, or beside the daemon of this machine,
    // with the key): where it is written is decided before any sign-in, and
    // the test seam's folder gives way to the vault.
    let route = crystalline_service::route_sealing_command(cfg).await?;
    let beside_daemon = matches!(route, crystalline_service::SecretRoute::Beside);
    let token_store_dir = match route {
        crystalline_service::SecretRoute::Local => token_store_dir,
        _ => None,
    };
    let api_url = host
        .map(|h| format!("https://{h}/api/v3"))
        .or_else(|| cfg.github.as_ref().and_then(|g| g.api_url.clone()));
    let auth_base = crystalline_remote::github::auth::auth_base(api_url.as_deref());
    let token_host = bare_host(&auth_base);
    let state_dir = match token_store_dir {
        Some(dir) => dir.to_path_buf(),
        None => config::origins_state_dir()
            .map_err(|e| anyhow!("could not resolve the state directory: {e}"))?,
    };

    // On an instance with a GitHub App a person links GitHub through the
    // App's device flow, and the OAuth ways of connecting a person do not
    // hold. The machine's own credential is not a person's and keeps them.
    if !instance {
        let home = crystalline_service::engine::AppHome::new(
            api_url.clone(),
            state_dir.clone(),
            token_store_dir.is_some(),
        );
        let app = match home.configured(&loaded.overlay) {
            Ok(None) => None,
            Ok(Some(credentials)) => Some(
                crystalline_remote::GithubApp::new(api_url.clone(), credentials)
                    .map_err(|e| e.to_string()),
            ),
            // An App that cannot be used refuses a connect, while a
            // disconnect still removes the link and the token, unrevoked.
            Err(unusable) => Some(Err(unusable.to_string())),
        };
        if let Some(app) = app {
            let person = PersonalApp {
                app,
                identity,
                token_host: token_host.as_deref(),
                state_dir: &state_dir,
                token_store_dir,
                cfg,
                beside_daemon,
            };
            if disconnect {
                return person.disconnect(json).await;
            }
            if token.is_some() {
                bail!("{}", crystalline_service::engine::OAUTH_IDENTITY_UNDER_APP);
            }
            return person.connect(json).await;
        }
    }

    if disconnect {
        match token_store_dir {
            // The seam's own disconnect: the file beside the connect it
            // undoes, and no keychain touched on the way.
            Some(dir) => forget_file_credential(identity, dir),
            None => forget_credential(identity, token_host.as_deref(), &state_dir),
        }
        let told = notify_daemon_forgot(identity).await;
        if json {
            let mut report = serde_json::json!({
                "disconnected": identity_label(identity),
                "daemon": told.as_str(),
            });
            if let DaemonNotice::Refused(e) = &told {
                report["daemon_error"] = serde_json::json!(e);
            }
            println!("{report}");
        } else {
            println!("Disconnected {}.", identity_phrase(identity));
            if let DaemonNotice::Refused(e) = &told {
                println!(
                    "A running daemon could not be told ({e}); restart it so it stops sharing with the credential this just deleted."
                );
            }
        }
        return Ok(());
    }

    let client_id = cfg
        .github
        .as_ref()
        .and_then(|g| g.oauth_client_id.clone())
        .unwrap_or_else(|| crystalline_remote::GITHUB_CLIENT_ID.to_string());

    // Read before the sign-in, which can take minutes.
    let account_then = AccountThen::read(identity, cfg).await?;
    let (access_token, login) = match token {
        Some(pat) => {
            let login = crystalline_remote::github::auth::validate_token(api_url.as_deref(), pat)
                .await
                .map_err(|e| anyhow!("{e}"))?;
            (pat.to_string(), login)
        }
        None => device_flow_sign_in(&auth_base, &client_id, api_url.as_deref()).await?,
    };

    let stored = crystalline_remote::StoredToken {
        access_token,
        host: token_host
            .clone()
            .unwrap_or_else(|| "github.com".to_string()),
        user: login.clone(),
        created_at: time::now(),
        refresh_token: None,
        expires_at: None,
        refresh_expires_at: None,
    };
    account_then.refuse_if_changed().await?;
    // Beside the daemon its cache is dropped before the write as well (see
    // the notice after it).
    if beside_daemon {
        let _ = notify_daemon_forgot(identity).await;
    }
    let store = save_credential(
        identity,
        token_host.as_deref(),
        &state_dir,
        token_store_dir,
        &stored,
    )?;
    account_then.take_back_if_changed(&store, &stored).await?;

    // A personal connect that lands on an instance-mode installation is a
    // credential nothing will use yet, so the mode is named where it is
    // actionable. `github.enabled` is left to the instance connect to hint at:
    // turning collaboration on is an instance-wide decision, not something a
    // person connecting their own identity is making.
    // A running daemon remembers for a short time that this token was
    // missing; this ends that. Beside a daemon that owns the Postgres
    // database it also drops this machine's cached token, so the daemon
    // reads the one just sealed.
    if !instance || beside_daemon {
        let _ = notify_daemon_forgot(identity).await;
    }
    let share_identity = share_identity_here(&loaded, cfg);
    if json {
        let mut report = serde_json::json!({
            "connected": login,
            "token_store": store.kind(),
            "github_enabled": cfg.github_enabled(),
        });
        if !instance {
            report["identity"] = serde_json::json!("personal");
            report["account"] = serde_json::json!(identity_label(identity));
            // Unknown while it would depend on an App sealed in the
            // database that was not read.
            report["share_identity"] = serde_json::json!(
                share_identity
                    .is_checked()
                    .then(|| share_identity.mode.as_str())
            );
        }
        println!("{report}");
    } else if instance {
        println!(
            "Connected to GitHub as {login} ({} token store).",
            store.kind()
        );
        if !cfg.github_enabled() {
            println!("Run: crystalline config set github.enabled true to turn on team domains");
        }
    } else {
        println!(
            "Connected {} as {login} ({} token store).",
            identity_phrase(identity),
            store.kind()
        );
        if let Some(note) = share_identity_note(&share_identity) {
            println!("{note}");
        }
    }
    Ok(())
}

/// Which account a person's name held when this connect began. This process
/// polls for minutes while the account can be removed and made again, and removal
/// tells only the daemon, so it asks again right before it saves and once after.
struct AccountThen {
    /// The accounts database and the name, for a person on a machine that has one.
    asks: Option<(crystalline_service::rest::AuthStore, String)>,
    born: Option<String>,
}

impl AccountThen {
    async fn read(
        identity: &crystalline_remote::TokenIdentity,
        cfg: &crystalline_core::config::GlobalConfig,
    ) -> Result<AccountThen> {
        let nobody = AccountThen {
            asks: None,
            born: None,
        };
        let crystalline_remote::TokenIdentity::Personal(name) = identity else {
            return Ok(nobody);
        };
        if name == crystalline_service::engine::OWNER_IDENTITY_NAME {
            return Ok(nobody);
        }
        let Some(store) = crystalline_service::existing_accounts_for_cli(cfg).await? else {
            return Ok(nobody);
        };
        let born = store.account_born(name).await?;
        Ok(AccountThen {
            asks: Some((store, name.clone())),
            born,
        })
    }

    /// Refuses unless the name still holds what it held. A read that fails refuses.
    async fn refuse_if_changed(&self) -> Result<()> {
        let Some((store, name)) = &self.asks else {
            return Ok(());
        };
        if store.account_born(name).await? != self.born {
            bail!("the account '{name}' changed during this sign-in, so nothing was saved");
        }
        Ok(())
    }

    /// The same after a save, taking back the token that lost the race.
    async fn take_back_if_changed(
        &self,
        saved: &crystalline_remote::TokenStore,
        stored: &crystalline_remote::StoredToken,
    ) -> Result<()> {
        let Err(refused) = self.refuse_if_changed().await else {
            return Ok(());
        };
        if let Ok(Some(held)) = saved.load()
            && held.access_token == stored.access_token
        {
            saved.delete().map_err(|e| anyhow!("{e}"))?;
        }
        Err(refused)
    }
}

/// Saves `stored` as `identity`'s credential: under `token_store_dir` when
/// the test seam names one, else with one keychain write and no read
/// (`save_resolving_for` writes straight through and lands in the file store
/// only if the keychain write itself fails).
fn save_credential(
    identity: &crystalline_remote::TokenIdentity,
    token_host: Option<&str>,
    state_dir: &Path,
    token_store_dir: Option<&Path>,
    stored: &crystalline_remote::StoredToken,
) -> Result<crystalline_remote::TokenStore> {
    match token_store_dir {
        Some(dir) => {
            let store = crystalline_remote::TokenStore::file_fallback_for(identity, dir)
                .map_err(|e| anyhow!("{e}"))?;
            store.save(stored).map_err(|e| anyhow!("{e}"))?;
            Ok(store)
        }
        None => crystalline_remote::TokenStore::save_resolving_for(
            identity, token_host, state_dir, stored,
        )
        .map_err(|e| anyhow!("{e}")),
    }
}

/// What `connect github --personal` prints when GitHub answers the App's
/// device flow with `device_flow_disabled`.
const APP_DEVICE_FLOW_DISABLED: &str = "GitHub refused the sign-in because Device Flow is switched off for the GitHub App: enable Device Flow in the GitHub App's settings on GitHub, then run this again.";

/// A person's GitHub on an instance with a GitHub App: `connect github
/// --personal` signs in through the App's device flow and keeps the whole
/// grant (the refresh token too, so a share renews it), and `--as` links the
/// account it names. The machine owner has no account to link: its token
/// alone is what its `personal` shares go out on, and the same holds for
/// `github.agent_identity` when it names no account.
///
/// The link is written to the accounts database directly, the way `users`
/// edits it, because a connect from a terminal opens no engine. The order
/// is the engine's (`Engine::link_github`): the row first, so a GitHub
/// account linked to another account is refused before a token is stored,
/// and a failed token save marks the row's token gone.
struct PersonalApp<'a> {
    /// The App, or why it cannot be used: a connect is then refused, and a
    /// disconnect goes ahead without the revoke.
    app: std::result::Result<crystalline_remote::GithubApp, String>,
    identity: &'a crystalline_remote::TokenIdentity,
    token_host: Option<&'a str>,
    state_dir: &'a Path,
    token_store_dir: Option<&'a Path>,
    cfg: &'a crystalline_core::config::GlobalConfig,
    /// The token is sealed beside a daemon of this machine that owns the
    /// Postgres database ([`crystalline_service::SecretRoute::Beside`]).
    beside_daemon: bool,
}

impl PersonalApp<'_> {
    /// The personal identity's name: the account, or the owner's fixed one.
    fn name(&self) -> &str {
        match self.identity {
            crystalline_remote::TokenIdentity::Personal(name) => name,
            crystalline_remote::TokenIdentity::Instance => {
                crystalline_service::engine::OWNER_IDENTITY_NAME
            }
        }
    }

    /// The accounts database, when this machine has one. Never created
    /// here: a machine without accounts has nothing to link.
    async fn accounts(&self) -> Result<Option<crystalline_service::rest::AuthStore>> {
        crystalline_service::existing_accounts_for_cli(self.cfg).await
    }

    /// The accounts database when this connect links an account, `None`
    /// when it saves the token alone (the owner, or the agent identity
    /// without an account). An account Crystalline does not know is refused
    /// here, before any sign-in.
    async fn link_target(&self) -> Result<Option<crystalline_service::rest::AuthStore>> {
        let name = self.name();
        if name == crystalline_service::engine::OWNER_IDENTITY_NAME {
            return Ok(None);
        }
        if let Some(store) = self.accounts().await?
            && store.user(name).await?.is_some()
        {
            return Ok(Some(store));
        }
        if self.cfg.github_agent_identity() == Some(name) {
            return Ok(None);
        }
        bail!(
            "no account named '{name}' to link GitHub to; name an account Crystalline knows (crystalline users list), or leave out --as to connect this machine's owner"
        )
    }

    async fn connect(&self, json: bool) -> Result<()> {
        let app = self.app.as_ref().map_err(|e| anyhow!("{e}"))?;
        let accounts = self.link_target().await?;
        // Read before the sign-in, which can take minutes.
        let account_then = AccountThen::read(self.identity, self.cfg).await?;
        let credentials = app.credentials();
        let auth_base = app.auth_base();
        let grant = device_flow_grant(auth_base, &credentials.client_id, None)
            .await
            .map_err(|e| {
                if crystalline_remote::github::auth::is_device_flow_disabled(&e) {
                    anyhow!(APP_DEVICE_FLOW_DISABLED)
                } else {
                    device_flow_error(auth_base, e)
                }
            })?;
        let user =
            crystalline_remote::github::auth::github_user(app.api_url(), &grant.access_token)
                .await
                .map_err(|e| anyhow!("{e}"))?;
        let name = self.name();
        account_then.refuse_if_changed().await?;
        if let Some(store) = &accounts {
            let born = account_then.born.as_deref().unwrap_or_default();
            store
                .link_github_if_born(name, born, &credentials.host, user.id, &user.login)
                .await?;
        }
        let stored = crystalline_remote::StoredToken {
            access_token: grant.access_token,
            host: self
                .token_host
                .map(str::to_string)
                .unwrap_or_else(|| "github.com".to_string()),
            user: user.login.clone(),
            created_at: time::now(),
            refresh_token: grant.refresh_token,
            expires_at: grant.expires_at,
            refresh_expires_at: grant.refresh_expires_at,
        };
        // Beside the daemon the cache is dropped before the write as well,
        // so a read of the daemon racing the write never keeps the old
        // token past the notice after it.
        if self.beside_daemon {
            let _ = notify_daemon_forgot(self.identity).await;
        }
        let saved = save_credential(
            self.identity,
            self.token_host,
            self.state_dir,
            self.token_store_dir,
            &stored,
        );
        let store = match saved {
            Ok(store) => store,
            Err(e) => {
                if let Some(accounts) = &accounts
                    && let Err(mark) = accounts.mark_github_token_gone(name).await
                {
                    tracing::warn!(
                        "the GitHub link of {name} could not be marked after a failed token save: {mark}"
                    );
                }
                return Err(e);
            }
        };
        account_then.take_back_if_changed(&store, &stored).await?;
        // A running daemon may hold an older token of this identity in its
        // cache; a relink replaces it.
        let told = notify_daemon_forgot(self.identity).await;
        // This path runs on the App, so an absent key means personal.
        let share_identity = crystalline_core::config::EffectiveShareIdentity::resolve(
            self.cfg.github_share_identity_setting(),
            crystalline_core::config::GithubAppPresence::Configured,
        );
        if json {
            let mut report = serde_json::json!({
                "connected": user.login,
                "token_store": store.kind(),
                "github_enabled": self.cfg.github_enabled(),
                "identity": "personal",
                "account": identity_label(self.identity),
                "share_identity": share_identity.mode.as_str(),
                "github_app": true,
                "linked": accounts.is_some(),
                "daemon": told.as_str(),
            });
            if let DaemonNotice::Refused(e) = &told {
                report["daemon_error"] = serde_json::json!(e);
            }
            println!("{report}");
            return Ok(());
        }
        let how = if accounts.is_some() {
            format!(
                "Linked {} to GitHub as {} through the GitHub App",
                identity_phrase(self.identity),
                user.login
            )
        } else {
            format!(
                "Connected {} as {} through the GitHub App",
                identity_phrase(self.identity),
                user.login
            )
        };
        println!("{how} ({} token store).", store.kind());
        if let Some(note) = share_identity_note(&share_identity) {
            println!("{note}");
        }
        if let DaemonNotice::Refused(e) = &told {
            println!(
                "A running daemon could not be told ({e}); restart it so it shares with the new token."
            );
        }
        Ok(())
    }

    /// Revokes the identity's App user token at GitHub, removes its link
    /// and deletes the token; the owner has no link and only its token goes.
    /// The revoke is best effort: when GitHub cannot be reached, refuses it,
    /// the App has no client secret or cannot be used at all, the rest still
    /// happens and the person is told to revoke it themselves. A token that
    /// cannot be deleted fails the disconnect.
    ///
    /// A copy of `Engine::unlink_github` for a terminal, which opens no
    /// engine (crates/engine/src/engine/github.rs): keep the two aligned.
    async fn disconnect(&self, json: bool) -> Result<()> {
        use crystalline_service::engine::GithubUnlink;
        let name = self.name().to_string();
        let accounts = if name == crystalline_service::engine::OWNER_IDENTITY_NAME {
            None
        } else {
            self.accounts().await?
        };
        let linked = match &accounts {
            Some(store) => store.github_link_of(&name).await?.is_some(),
            None => false,
        };
        let (store, token) = match self.token_store_dir {
            Some(dir) => {
                let store = crystalline_remote::TokenStore::file_fallback_for(self.identity, dir)
                    .map_err(|e| anyhow!("{e}"))?;
                let token = store.load().map_err(|e| anyhow!("{e}"))?;
                (store, token)
            }
            None => crystalline_remote::TokenStore::resolve_and_load_for(
                self.identity,
                self.token_host,
                self.state_dir,
            )
            .map_err(|e| anyhow!("{e}"))?,
        };
        let outcome = match &token {
            Some(token) if self.revoke(&name, &token.access_token).await => GithubUnlink::Unlinked,
            Some(_) => GithubUnlink::NotRevoked,
            None if linked => GithubUnlink::Unlinked,
            None => GithubUnlink::NotLinked,
        };
        // The row before the token, as the engine does: a failure in between
        // leaves a token without a link, never a link without its token.
        if linked && let Some(store) = &accounts {
            store.unlink_github(&name).await?;
        }
        if token.is_some() {
            store.delete().map_err(|e| {
                anyhow!("the GitHub token of {name} could not be deleted ({e}); run the disconnect again")
            })?;
        }
        // The file a keychain failure at connect time left behind, which a
        // keychain that works again would not resolve to. With the sealed
        // vault there is none, and the state folder is not touched.
        if self.token_store_dir.is_none() && !crystalline_remote::vault::engaged() {
            crystalline_remote::TokenStore::file_fallback_for(self.identity, self.state_dir)
                .and_then(|file| file.delete())
                .map_err(|e| {
                    anyhow!("the GitHub token file of {name} could not be deleted ({e}); run the disconnect again")
                })?;
        }
        let told = notify_daemon_forgot(self.identity).await;
        if json {
            let mut report = serde_json::json!({
                "disconnected": identity_label(self.identity),
                "unlinked": linked,
                "revoked": outcome != GithubUnlink::NotRevoked && token.is_some(),
                "daemon": told.as_str(),
            });
            if let Some(warning) = outcome.warning() {
                report["warning"] = serde_json::json!(warning);
            }
            if let DaemonNotice::Refused(e) = &told {
                report["daemon_error"] = serde_json::json!(e);
            }
            println!("{report}");
            return Ok(());
        }
        println!("Disconnected {}.", identity_phrase(self.identity));
        if let Some(warning) = outcome.warning() {
            println!("{}", upper_first(warning));
        }
        if let DaemonNotice::Refused(e) = &told {
            println!(
                "A running daemon could not be told ({e}); restart it so it stops sharing with the credential this just deleted."
            );
        }
        Ok(())
    }

    /// Revokes `access_token` at GitHub through the App. True when GitHub
    /// revoked it (or no longer knew it).
    async fn revoke(&self, name: &str, access_token: &str) -> bool {
        let app = match &self.app {
            Ok(app) => app,
            Err(e) => {
                tracing::warn!(
                    "the GitHub App cannot be used ({e}), so the GitHub token of {name} could not be revoked"
                );
                return false;
            }
        };
        let credentials = app.credentials();
        let Some(secret) = credentials.client_secret.as_deref() else {
            tracing::warn!(
                "the GitHub App has no client secret, so the GitHub token of {name} could not be revoked"
            );
            return false;
        };
        match crystalline_remote::github::auth::revoke_user_token(
            app.api_url(),
            &credentials.client_id,
            secret,
            access_token,
        )
        .await
        {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("the GitHub token of {name} could not be revoked at GitHub: {e}");
                false
            }
        }
    }
}

/// `text` with its first letter upper case, for a sentence the engine
/// words to follow another.
fn upper_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Deletes `identity`'s credential wherever this machine keeps it: the backend
/// the store resolves to, plus the file fallback beside it. Both are attempted
/// and every failure is swallowed with a debug log, because this runs from
/// paths that must not fail for it - a disconnect that already found nothing,
/// and the sweep behind `users disable`/`users remove`.
///
/// Both backends rather than just the resolved one: the file fallback is
/// written whenever the keychain was unusable at connect time, and a machine
/// whose keychain works again would otherwise resolve to the keychain and leave
/// a real token behind on disk.
pub(crate) fn forget_credential(
    identity: &crystalline_remote::TokenIdentity,
    host: Option<&str>,
    state_dir: &Path,
) {
    match crystalline_remote::TokenStore::resolve_and_load_for(identity, host, state_dir) {
        Ok((store, _token)) => {
            if let Err(e) = store.delete() {
                tracing::debug!("could not forget the {} credential: {e}", store.kind());
            }
        }
        Err(e) => tracing::debug!("could not resolve the credential to forget: {e}"),
    }
    // With the sealed vault there is no file beside it: the state folder is
    // not touched at all.
    if crystalline_remote::vault::engaged() {
        return;
    }
    match crystalline_remote::TokenStore::file_fallback_for(identity, state_dir) {
        Ok(store) => {
            if let Err(e) = store.delete() {
                tracing::debug!("could not forget the file credential: {e}");
            }
        }
        Err(e) => tracing::debug!("could not resolve the file credential to forget: {e}"),
    }
}

/// Deletes `identity`'s sealed credential under this command's own claim of
/// the database, with the vault installed ([`SecretRoute::Owned`]). Not best
/// effort: an error means the token may still be there, and the store is
/// asked again at the end, so `Ok` means none is left.
///
/// [`SecretRoute::Owned`]: crystalline_service::SecretRoute::Owned
pub(crate) fn delete_sealed_credential(
    identity: &crystalline_remote::TokenIdentity,
    host: Option<&str>,
) -> Result<()> {
    let dir = config::origins_state_dir()
        .map_err(|e| anyhow!("could not resolve the state directory: {e}"))?;
    let (store, token) = crystalline_remote::TokenStore::resolve_and_load_for(identity, host, &dir)
        .map_err(|e| anyhow!("{e}"))?;
    if token.is_some() {
        store.delete().map_err(|e| anyhow!("{e}"))?;
    }
    let (_, left) = crystalline_remote::TokenStore::resolve_and_load_for(identity, host, &dir)
        .map_err(|e| anyhow!("{e}"))?;
    if left.is_some() {
        bail!("the GitHub token is still saved in the database");
    }
    Ok(())
}

/// Has the daemon that owns the Postgres database delete `identity`'s sealed
/// credential ([`SecretRoute::Daemon`]): the `forget_credential` message with
/// `"delete": true`. `Ok` when the daemon answered that no token is left. A
/// daemon that answers without `deleted` is older and deleted nothing, and
/// one that went away deleted nothing either: both are errors.
///
/// [`SecretRoute::Daemon`]: crystalline_service::SecretRoute::Daemon
pub(crate) async fn delete_through_daemon(
    identity: &crystalline_remote::TokenIdentity,
) -> Result<()> {
    let account = match identity {
        crystalline_remote::TokenIdentity::Instance => serde_json::Value::Null,
        crystalline_remote::TokenIdentity::Personal(name) => serde_json::json!(name),
    };
    let answer = crystalline_service::client::ctl_if_running(serde_json::json!({
        "cmd": "forget_credential",
        "account": account,
        "delete": true,
    }))
    .await?;
    match answer {
        Some(data)
            if data
                .get("deleted")
                .is_some_and(serde_json::Value::is_boolean) =>
        {
            Ok(())
        }
        Some(_) => bail!(
            "the daemon of this machine is older than this command and deleted no sealed GitHub token; update it and run the command again"
        ),
        None => bail!(
            "the daemon of this machine stopped before it deleted the GitHub token; run the command again"
        ),
    }
}

/// The directory `CRYSTALLINE_TEST_TOKEN_STORE_DIR` names, when it names one.
///
/// The test-only seam behind [`connect_github`]'s `token_store_dir`, needed
/// because the CLI's own end-to-end tests drive a real child process: an
/// in-process builder override like the engine's cannot cross that boundary,
/// and a `connect` that reached the OS keychain would write to the
/// developer's own login keychain and stop for its dialog. Named `TEST` for
/// the same reason `CRYSTALLINE_TEST_POSTGRES_URL` is: it is not a knob an
/// install is meant to set, and nothing documents it as one.
///
/// Redirecting where a token is written is not a privilege escalation: a
/// process that can set this can already set `CRYSTALLINE_GITHUB_TOKEN` and
/// decide which credential this machine acts as outright.
pub(crate) fn test_token_store_dir() -> Option<PathBuf> {
    std::env::var_os("CRYSTALLINE_TEST_TOKEN_STORE_DIR").map(PathBuf::from)
}

/// Deletes `identity`'s credential from the file store under `dir` and touches
/// nothing else. The disconnect half of the token-store seam
/// ([`connect_github`]'s `token_store_dir`): a test must not reach the
/// developer's own keychain even to ask it whether it holds something.
fn forget_file_credential(identity: &crystalline_remote::TokenIdentity, dir: &Path) {
    match crystalline_remote::TokenStore::file_fallback_for(identity, dir) {
        Ok(store) => {
            if let Err(e) = store.delete() {
                tracing::debug!("could not forget the file credential: {e}");
            }
        }
        Err(e) => tracing::debug!("could not resolve the file credential to forget: {e}"),
    }
}

/// What telling a running daemon about a forgotten credential came to.
///
/// Three states rather than two, because two of them are only the same answer
/// to a person. "Nothing holds the credential now" covers both a daemon that
/// took the message and no daemon at all, and that is what the human line
/// says by staying quiet - but a machine field named for one of them and set
/// on both would assert something that did not happen.
pub(crate) enum DaemonNotice {
    /// A daemon was running and dropped its cached copy.
    Notified,
    /// No daemon was running, so nothing was holding a copy to drop.
    NotRunning,
    /// A daemon is running and did not take the message: it goes on holding a
    /// credential this machine no longer has until it restarts.
    Refused(String),
}

impl DaemonNotice {
    /// The machine-readable word for this outcome.
    fn as_str(&self) -> &'static str {
        match self {
            DaemonNotice::Notified => "notified",
            DaemonNotice::NotRunning => "not_running",
            DaemonNotice::Refused(_) => "refused",
        }
    }
}

/// Tells a running daemon that this machine just forgot `identity`'s
/// credential, so it drops the copy its process cache is holding.
///
/// Best effort in every direction: the credential is already gone from the
/// store by the time this runs, and nothing here can put it back or fail the
/// command that deleted it.
pub(crate) async fn notify_daemon_forgot(
    identity: &crystalline_remote::TokenIdentity,
) -> DaemonNotice {
    let account = match identity {
        crystalline_remote::TokenIdentity::Instance => serde_json::Value::Null,
        crystalline_remote::TokenIdentity::Personal(name) => serde_json::json!(name),
    };
    match crystalline_service::client::ctl_if_running(serde_json::json!({
        "cmd": "forget_credential",
        "account": account,
    }))
    .await
    {
        Ok(Some(_)) => DaemonNotice::Notified,
        Ok(None) => DaemonNotice::NotRunning,
        Err(e) => DaemonNotice::Refused(e.to_string()),
    }
}

/// The account name a credential is addressed by, for machine output:
/// `"instance"` for this machine's own, the account name for a personal one.
fn identity_label(identity: &crystalline_remote::TokenIdentity) -> String {
    match identity {
        crystalline_remote::TokenIdentity::Instance => "instance".to_string(),
        crystalline_remote::TokenIdentity::Personal(name) => name.clone(),
    }
}

/// The same, in words, for the line a person reads.
fn identity_phrase(identity: &crystalline_remote::TokenIdentity) -> String {
    match identity {
        crystalline_remote::TokenIdentity::Instance => "this machine's GitHub identity".to_string(),
        crystalline_remote::TokenIdentity::Personal(name)
            if name == crystalline_service::engine::OWNER_IDENTITY_NAME =>
        {
            "your personal GitHub identity".to_string()
        }
        crystalline_remote::TokenIdentity::Personal(name) => {
            format!("the personal GitHub identity for '{name}'")
        }
    }
}

/// Runs the OAuth device flow to completion: prints the user code and
/// verification url, ticks a progress indicator while waiting for it to be
/// confirmed in the browser, then validates the issued token to learn the
/// signed-in login. Returns `(access_token, login)`.
async fn device_flow_sign_in(
    auth_base: &str,
    client_id: &str,
    api_url: Option<&str>,
) -> Result<(String, String)> {
    let access_token = device_flow_grant(auth_base, client_id, Some("repo"))
        .await
        .map(|grant| grant.access_token)
        .map_err(|e| device_flow_error(auth_base, e))?;

    let login = crystalline_remote::github::auth::validate_token(api_url, &access_token)
        .await
        .map_err(|e| anyhow!("{e}"))?;
    Ok((access_token, login))
}

/// The device flow itself, for the OAuth App (`scope` `repo`) and the
/// GitHub App (no scope): prints the user code and verification url, ticks
/// a progress indicator while waiting for it to be confirmed in the browser,
/// and returns the grant GitHub issued.
async fn device_flow_grant(
    auth_base: &str,
    client_id: &str,
    scope: Option<&str>,
) -> std::result::Result<crystalline_remote::UserTokenGrant, crystalline_remote::RemoteError> {
    let start =
        crystalline_remote::github::auth::start_device_flow(auth_base, client_id, scope).await?;
    print_device_code(&start, auth_base);

    let ticker = tokio::spawn(async {
        let mut ticks: u32 = 0;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            eprint!(".");
            let _ = std::io::Write::flush(&mut std::io::stderr());
            ticks += 1;
            // A minute of dots and still nothing: the most common reason is
            // the person entered the code and closed the tab without
            // clicking Authorize, so say so once rather than dotting forever.
            if ticks == 60 {
                eprintln!();
                eprintln!(
                    "Still waiting - did the page after the code show an Authorize button? The sign-in lands when it is clicked."
                );
                eprint!("Waiting for confirmation");
            }
        }
    });
    let poll =
        crystalline_remote::github::auth::run_device_flow(auth_base, client_id, &start).await;
    ticker.abort();
    eprintln!();
    poll
}

/// Prints the device flow's user code and verification url unmissably: this
/// is the moment a non-engineer copies a code into a browser. The line under
/// the box is the confirmation guidance's first sentence - what to do next,
/// not just where to type the code - so the same warning that trips people
/// up (closing the tab instead of clicking Authorize) is in view up front.
fn print_device_code(start: &crystalline_remote::DeviceFlowStart, auth_base: &str) {
    eprintln!();
    eprintln!("================================================");
    eprintln!("  Go to: {}", start.verification_url);
    eprintln!("  Enter this code: {}", start.user_code);
    eprintln!("================================================");
    eprintln!(
        "{}",
        first_sentence(&crystalline_remote::github::auth::confirmation_guidance(
            auth_base
        ))
    );
    eprint!("Waiting for confirmation");
}

/// The first sentence of `text`, period included - `confirmation_guidance`'s
/// opening sentence is the one line of it that fits under the code box; the
/// rest (the applications url, the enterprise policy note) is repeated in
/// full elsewhere rather than crammed in here.
fn first_sentence(text: &str) -> &str {
    match text.find(". ") {
        Some(period) => &text[..=period],
        None => text,
    }
}

/// Maps a `run_device_flow` outcome to the error `crystalline connect
/// github` prints. `RemoteError::AuthExpired` means the device code expired
/// before the browser side finished - GitHub's own reason for that says
/// nothing about Authorize, so this says it: what happened, the Authorize
/// reminder repeated, and where to check whether an earlier attempt already
/// landed. Every other error passes through unchanged; a declined sign-in,
/// offline and the rest already carry their own actionable message.
fn device_flow_error(auth_base: &str, e: crystalline_remote::RemoteError) -> anyhow::Error {
    if matches!(e, crystalline_remote::RemoteError::AuthExpired { .. }) {
        // "Next time:" frames the repeated Authorize sentence as advice for
        // the retry rather than an instruction to act on a code that no
        // longer exists - the sentence itself is reused verbatim from
        // `confirmation_guidance` (via `first_sentence`) rather than
        // reworded here, so there is still exactly one place that wording
        // lives.
        anyhow!(
            "The code expired before it was authorized. Next time: {} Check {} to see whether an earlier attempt already landed.",
            first_sentence(&crystalline_remote::github::auth::confirmation_guidance(
                auth_base
            )),
            crystalline_remote::github::auth::authorized_apps_url(auth_base)
        )
    } else {
        anyhow!("{e}")
    }
}

/// The bare host `TokenStore::save_resolving` and `resolve_and_load` address,
/// derived from an auth base the same way the engine's origin operations derive
/// it from
/// `github.api_url`: `None` for GitHub.com, the bare host for a GitHub
/// Enterprise Server auth base. Kept in step with
/// `crystalline_service::origin`'s private twin of this function so a token
/// saved here is found again by a later origin operation reading
/// `github.api_url` back from config. `pub(crate)` so `doctor` can resolve the
/// same token store it reports on without duplicating the derivation.
pub(crate) fn bare_host(auth_base: &str) -> Option<String> {
    let bare = auth_base
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    if bare == "github.com" {
        None
    } else {
        Some(bare.to_string())
    }
}

// --- healthcheck ---------------------------------------------------------------

/// Wall-clock deadline for the whole probe in [`healthcheck`], comfortably
/// inside the container image's 5s `HEALTHCHECK` timeout.
const HEALTHCHECK_DEADLINE: std::time::Duration = std::time::Duration::from_secs(4);

/// `crystalline healthcheck`: probe a serving daemon's `GET /health` endpoint
/// with a hand-rolled HTTP/1.1 request over a plain `TcpStream` - no tokio
/// runtime, no TLS, no daemon socket, config or database touched. That
/// narrow surface is the point: this is what an external monitor (Docker's
/// own `HEALTHCHECK`, a Kubernetes `httpGet` probe, a load balancer) sees, so
/// a green result here means those see green too. `0.0.0.0` and `[::]` are
/// rewritten to `127.0.0.1` first - valid addresses to bind, never valid to
/// dial as a client. The whole probe runs under one [`HEALTHCHECK_DEADLINE`]
/// wall-clock deadline, comfortably inside the container image's 5s
/// `HEALTHCHECK` timeout: `set_read_timeout` alone only bounds a single
/// syscall, not the whole read, so a peer trickling bytes could re-arm the
/// clock indefinitely; connect, write and every read are instead each
/// capped at whatever time remains before the deadline, tracked by hand
/// since there is no thread involved to enforce it from outside. On
/// success, prints the health body (the `{"status":"ok","version":...}` JSON
/// that also lands in `docker inspect`, carrying `started_by` and `http`
/// beside those two: how the daemon was started and the endpoint it was asked
/// to bind, so the container `HEALTHCHECK` surfaces the start mode in `docker
/// inspect` too. Both are added keys, so a monitor reading `status` is
/// unaffected, and the Host allow-list is deliberately not among them - this
/// route is unguarded, so it carries nothing an unauthenticated caller should
/// not read. `crystalline status` is where the allow-list is reported) and
/// returns `Ok`; any failure - connection refused, a timeout, a non-200 status
/// or a malformed response - comes back as a single-line `Err` naming the
/// address it failed against, so the process exits nonzero through the normal
/// error path.
///
/// B14 exemption: unlike the other data verbs, this default output is not given
/// a human rendering and does not honor `--json`. The line printed here is the
/// daemon's own `/health` HTTP body echoed verbatim, not a locally composed set
/// of checks, and it is a machine-consumed contract: the container `HEALTHCHECK`
/// captures it into `docker inspect`, and `tests/daemon/service.rs` asserts the default
/// output contains `"status":"ok"`. Reshaping it would break those consumers for
/// no gain (the body is already the canonical machine JSON), so the behavior is
/// left as-is deliberately.
pub(crate) fn healthcheck(addr: &str) -> Result<()> {
    use std::io::{Read, Write};
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + HEALTHCHECK_DEADLINE;
    let connect_addr = crystalline_service::instance::loopback_connect_addr(addr);

    // The one thing standing in for a real aggregate deadline: recompute the
    // time left before every blocking step and refuse to arm a timeout once
    // it hits zero (a zero-duration `set_read_timeout` is an error on some
    // platforms, so this also guards that case).
    let remaining_or_bail = || -> Result<Duration> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!(
                "health probe to {connect_addr} exceeded its {}s deadline",
                HEALTHCHECK_DEADLINE.as_secs()
            );
        }
        Ok(remaining)
    };

    let socket_addr = connect_addr
        .as_str()
        .to_socket_addrs()
        .map_err(|e| anyhow!("resolving {connect_addr}: {e}"))?
        .next()
        .ok_or_else(|| anyhow!("no address resolved for {connect_addr}"))?;

    let connect_timeout = remaining_or_bail()?.min(Duration::from_secs(2));
    let mut stream = TcpStream::connect_timeout(&socket_addr, connect_timeout)
        .map_err(|e| anyhow!("connecting to {connect_addr}: {e}"))?;

    let write_timeout = remaining_or_bail()?.min(Duration::from_secs(2));
    stream
        .set_write_timeout(Some(write_timeout))
        .map_err(|e| anyhow!("setting a write timeout for {connect_addr}: {e}"))?;

    let request =
        format!("GET /health HTTP/1.1\r\nHost: {connect_addr}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .map_err(|e| anyhow!("sending the health request to {connect_addr}: {e}"))?;

    // A manual read loop instead of a bare `read_to_string`: that call would
    // block until EOF with only a per-syscall timeout behind it, so a slow
    // peer could keep it alive well past the aggregate deadline above.
    let mut buf = [0u8; 4096];
    let mut response = Vec::new();
    loop {
        let remaining = remaining_or_bail()?;
        stream
            .set_read_timeout(Some(remaining))
            .map_err(|e| anyhow!("setting a read timeout for {connect_addr}: {e}"))?;
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => response.extend_from_slice(&buf[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                bail!(
                    "health probe to {connect_addr} exceeded its {}s deadline",
                    HEALTHCHECK_DEADLINE.as_secs()
                );
            }
            Err(e) => bail!("reading the health response from {connect_addr}: {e}"),
        }
    }
    let response = String::from_utf8_lossy_owned(response);

    let status_line = response
        .lines()
        .next()
        .ok_or_else(|| anyhow!("empty response from {connect_addr}"))?;
    let mut tokens = status_line.split_ascii_whitespace();
    let (Some(_), Some(code)) = (tokens.next(), tokens.next()) else {
        bail!("malformed status line from {connect_addr}: {status_line}");
    };
    if code != "200" {
        bail!("unhealthy response from {connect_addr}: {status_line}");
    }

    let (_, body) = response.split_once("\r\n\r\n").ok_or_else(|| {
        anyhow!("malformed response from {connect_addr}: missing header separator")
    })?;
    println!("{}", body.trim());
    Ok(())
}

// --- shared helpers ----------------------------------------------------------

fn select_domains(cfg: &GlobalConfig, only: Option<&str>) -> Result<Vec<(String, DomainEntry)>> {
    match only {
        Some(name) => {
            let entry = cfg
                .domains
                .get(name)
                .ok_or_else(|| anyhow!("no domain named '{name}' is registered"))?;
            Ok(vec![(name.to_string(), entry.clone())])
        }
        None => {
            if cfg.domains.is_empty() {
                bail!("no domains registered. Add one with: crystalline domain add <name> <path>");
            }
            Ok(cfg
                .domains
                .iter()
                .map(|(n, e)| (n.clone(), e.clone()))
                .collect())
        }
    }
}

fn print_report(r: &crystalline_index::SyncReport) {
    // The deferred count only prints when non-zero, so a quiet uncontended sync
    // reads the same as before and a busy one surfaces the skipped changes.
    let deferred = if r.deferred > 0 {
        format!(", {} deferred", r.deferred)
    } else {
        String::new()
    };
    // Likewise the cross-domain pass: silent on a run that had nothing left to
    // settle, and explicit when references only resolved once every other
    // domain of the run was indexed.
    let late = if r.relations_resolved_late > 0 || r.links_resolved_late > 0 {
        format!(
            " ({} relations, {} links resolved across domains at the end)",
            r.relations_resolved_late, r.links_resolved_late
        )
    } else {
        String::new()
    };
    println!(
        "{}: {} added, {} updated, {} deleted, {} moved, {} unchanged{}, {} relations resolved, {} links resolved ({} ms){}",
        r.domain,
        r.added,
        r.updated,
        r.deleted,
        r.moved,
        r.unchanged,
        deferred,
        r.relations_resolved,
        r.links_resolved,
        r.duration_ms,
        late
    );
    for (path, err) in &r.failed {
        println!("  failed: {path}: {err}");
    }
    if let Some(elsewhere) = &r.only_elsewhere {
        println!("  {}", elsewhere.line(&r.domain));
    }
}

#[cfg(test)]
mod origin_share_tests {
    use super::origin_share_lines;

    /// Each draft conflict is offered only the ways out that work for it: a
    /// file has no merged text, a taken address no Keep mine.
    #[test]
    fn a_refusal_offers_each_draft_the_ways_out_its_kind_leaves() {
        let lines = origin_share_lines(
            "team",
            &serde_json::json!({
                "outcome": "conflicts_pending", "count": 3,
                "conflicts": [
                    { "path": "assets/deck.png", "kind": "EditEdit", "draft": true, "file": true },
                    { "path": "mine.md", "kind": "AddressTaken", "other": "z.md", "draft": true },
                    { "path": "plan.md", "kind": "EditEdit", "draft": true },
                ],
            }),
        );
        let text = lines.join("\n");
        assert!(
            text.contains(
                "  conflict: assets/deck.png (a file: resolve: crystalline origin resolve team \
                 assets/deck.png --keep mine|theirs)"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "resolve team mine.md --keep theirs, or --content-file <f> with another address"
            ),
            "{text}"
        );
        assert!(
            text.contains("resolve team plan.md --keep mine|theirs, or --content-file <f>)"),
            "{text}"
        );
        assert!(
            !text.contains("<path> --keep mine|theirs, or --content-file"),
            "{text}"
        );
    }

    /// An old draft under an address clash: nobody can tell what the team
    /// changed in the page, and the line says so rather than claim a change.
    #[test]
    fn a_taken_address_over_an_old_draft_says_it_cannot_tell() {
        let lines = super::update_conflict_lines(
            "team",
            &serde_json::json!({
                "path": "mine.md", "kind": "AddressTaken", "other": "z.md", "draft": true,
                "page_kind": "UnknownStart",
            }),
        );
        assert_eq!(
            lines[1],
            "    the team's file z.md now uses the same address; we cannot tell what the team \
             changed in the page since your draft started"
        );
    }

    /// An address clash over a page the team also changed says both.
    #[test]
    fn a_taken_address_says_the_page_changed_too() {
        let lines = super::update_conflict_lines(
            "team",
            &serde_json::json!({
                "path": "mine.md", "kind": "AddressTaken", "other": "z.md", "draft": true,
                "page_kind": "EditEdit",
            }),
        );
        assert_eq!(
            lines[1],
            "    the team's file z.md now uses the same address; the team also changed the page \
             itself, which a new address does not settle"
        );
    }

    #[test]
    fn a_refusal_for_drafts_names_the_resolve_verb_and_the_other_files() {
        let drafts = origin_share_lines(
            "team",
            &serde_json::json!({
                "outcome": "conflicts_pending", "count": 1,
                "conflicts": [{ "path": "plan.md", "kind": "EditEdit", "draft": true }],
            }),
        );
        assert!(
            drafts.contains(&"    you and the team changed the same lines".to_string()),
            "{drafts:?}"
        );
        assert!(
            drafts
                .iter()
                .any(|line| line.contains("crystalline origin resolve team plan.md")),
            "{drafts:?}"
        );
        assert!(
            drafts
                .last()
                .is_some_and(|line| line.contains("crystalline origin share team --file")),
            "{drafts:?}"
        );

        let folder = origin_share_lines(
            "team",
            &serde_json::json!({
                "outcome": "conflicts_pending", "count": 1,
                "conflicts": [{ "path": "plan.md" }],
            }),
        );
        assert!(
            folder
                .last()
                .is_some_and(|line| line.contains("origin resolve team")),
            "{folder:?}"
        );
    }

    #[test]
    fn a_share_says_when_a_spelling_did_not_travel() {
        let note = "A share does not carry a change of letter case.";
        let lines = origin_share_lines(
            "team",
            &serde_json::json!({ "outcome": "nothing_to_share", "spelling_note": note }),
        );
        assert_eq!(
            lines,
            vec!["Nothing to share in 'team'.".to_string(), note.to_string()]
        );

        let lines = origin_share_lines(
            "team",
            &serde_json::json!({
                "outcome": "committed", "sha": "abc1234def", "branch": "main",
                "spelling_note": note,
            }),
        );
        assert_eq!(lines.last().map(String::as_str), Some(note), "{lines:?}");

        let lines = origin_share_lines(
            "team",
            &serde_json::json!({ "outcome": "nothing_to_share" }),
        );
        assert_eq!(
            lines,
            vec!["Nothing to share: 'team' already matches its origin.".to_string()]
        );
    }
    use serde_json::json;

    #[test]
    fn a_commit_prints_the_branch_the_link_the_summary_and_the_counts() {
        let lines = origin_share_lines(
            "kb",
            &json!({
                "outcome": "committed", "sha": "9f2c1a7deadbeef", "url": "https://github.com/acme/knowledge/commit/9f2c1a7deadbeef",
                "branch": "main", "added": ["notes/b.md"], "updated": ["notes/a.md"], "deleted": [], "skipped_large": [],
                "summary": "Shares 1 new engram and refines 1 engram.",
            }),
        );
        assert_eq!(
            lines[0],
            "Committed to main: https://github.com/acme/knowledge/commit/9f2c1a7deadbeef"
        );
        assert_eq!(lines[1], "  Shares 1 new engram and refines 1 engram.");
        assert_eq!(lines[2], "  1 added, 1 updated, 0 deleted");
        let no_url = origin_share_lines(
            "kb",
            &json!({ "outcome": "committed", "sha": "9f2c1a7deadbeef", "url": null, "branch": "main", "added": [], "updated": [], "deleted": [], "skipped_large": [], "summary": "s" }),
        );
        assert_eq!(
            no_url[0], "Committed to main: 9f2c1a7",
            "the short sha stands in for a forge with no page"
        );
    }

    #[test]
    fn the_three_direct_refusals_say_the_way_out() {
        let open = origin_share_lines(
            "kb",
            &json!({ "outcome": "proposal_open", "proposal": { "number": 4, "url": "https://github.com/acme/knowledge/pull/4", "title": "Refine" }, "guidance": "g" }),
        );
        assert_eq!(
            open[0],
            "Cannot share 'kb': proposal #4 (https://github.com/acme/knowledge/pull/4) is still open; merge or withdraw it first."
        );
        // An older daemon sends no guidance, and the line says what it can.
        let foreign = origin_share_lines(
            "kb",
            &json!({ "outcome": "proposal_open", "own": false, "proposal": { "number": 5, "url": "https://github.com/acme/knowledge/pull/5", "title": "Theirs" } }),
        );
        assert_eq!(
            foreign[0],
            "Cannot share 'kb': proposal #5 (https://github.com/acme/knowledge/pull/5) is another person's and is still open. Share again once it is merged or closed."
        );
        // The server's sentence says whose it is, which may be the sharer's own.
        let unowned = origin_share_lines(
            "kb",
            &json!({ "outcome": "proposal_open", "own": false, "proposal": { "number": 6, "url": "https://github.com/acme/knowledge/pull/6", "title": "Somebody's" }, "guidance": "Proposal #6 is still open, and Crystalline does not know who opened it. Share again when it is merged or closed, or withdraw it if it is yours." }),
        );
        assert_eq!(
            unowned[0],
            "Cannot share 'kb': Proposal #6 is still open, and Crystalline does not know who opened it. Share again when it is merged or closed, or withdraw it if it is yours."
        );
        // An update that met the team's merge leads with what happened.
        let raced = origin_share_lines(
            "kb",
            &json!({ "outcome": "updated", "proposal": { "number": 4, "url": "https://github.com/acme/knowledge/pull/4" }, "note": "The team merged proposal #4 while this change was on its way. If your change is not in it, it stays in your drafts and you can share it again." }),
        );
        assert_eq!(
            raced[0],
            "The team merged proposal #4 while this change was on its way. If your change is not in it, it stays in your drafts and you can share it again."
        );
        assert!(
            raced.iter().all(|line| !line.starts_with("Updated")),
            "{raced:?}"
        );
        let protected = origin_share_lines(
            "kb",
            &json!({ "outcome": "branch_protected", "branch": "main", "message": "Changes must be made through a pull request.", "guidance": "g", "fallback": "proposal" }),
        );
        assert_eq!(
            protected[0],
            "The branch main does not accept direct commits from you (Changes must be made through a pull request.). Share the same changes as a proposal instead: crystalline origin share kb --proposal."
        );
        let blocked_text = "The branch main does not accept direct commits from you (Changes must be made through a pull request.). Another person's proposal is open on this domain, so share again once it is merged or closed.";
        let blocked = origin_share_lines(
            "kb",
            &json!({ "outcome": "branch_protected", "branch": "main", "message": "Changes must be made through a pull request.", "guidance": blocked_text }),
        );
        assert_eq!(blocked[0], blocked_text, "no proposal is offered");
        let moved = origin_share_lines(
            "kb",
            &json!({ "outcome": "branch_moved", "branch": "main", "guidance": "g" }),
        );
        assert_eq!(
            moved[0],
            "The branch main moved while sharing; run: crystalline origin update --domain kb and share again."
        );
    }

    #[test]
    fn a_fallback_and_a_direct_commit_that_works_again_say_so() {
        let fell_back = origin_share_lines(
            "kb",
            &json!({ "outcome": "proposed", "url": "https://github.com/acme/kb/pull/9", "number": 9, "summary": "Share 1 new engram", "fell_back": true, "note": "The branch main does not accept direct commits from you, so this share opened a proposal." }),
        );
        assert_eq!(
            fell_back[0],
            "Opened proposal: https://github.com/acme/kb/pull/9"
        );
        assert_eq!(
            fell_back[1],
            "  The branch main does not accept direct commits from you, so this share opened a proposal."
        );
        let works = origin_share_lines(
            "kb",
            &json!({ "outcome": "committed", "sha": "9f2c1a7deadbeef", "url": null, "branch": "main", "summary": "Share 1 new engram", "note": "Direct commits to main work for you now." }),
        );
        assert_eq!(works[0], "Committed to main: 9f2c1a7");
        assert_eq!(works[1], "  Direct commits to main work for you now.");
    }
}

#[cfg(test)]
mod review_plan_tests {
    use super::review_plan_lines;

    /// An actor whose files could not be listed is in the plan, and the plan
    /// says so.
    ///
    /// Leaving review mode refuses outright while any part of the overlay
    /// cannot be read, so the person answering the plan has to learn it from
    /// the plan rather than from a refusal they did not expect.
    #[test]
    fn the_plan_names_an_actor_whose_files_could_not_be_read() {
        let plan = serde_json::json!({
            "actors": [
                { "actor": "ada", "entries": 0, "files_unreadable": true, "drafts": [] },
            ],
            "contested_paths": [],
            "contested_addresses": [],
        });
        let lines = review_plan_lines(&plan).join("\n");
        assert!(
            lines.contains("the files ada has drafted could not be read"),
            "the plan names them and says what could not be read: {lines}"
        );
        assert!(
            lines.contains("review mode cannot be taken off until they can"),
            "and what that means for the answer being asked for: {lines}"
        );
    }

    /// A file in the plan is named as one, on the actor's own line and on its
    /// own row.
    ///
    /// What folding does to a page and what it does to a file are different
    /// enough to be worth a word: a page becomes text the team reads, a file
    /// becomes bytes in the team's folder. A plan that called both "drafts"
    /// would leave the person answering it to find that out afterwards.
    #[test]
    fn the_plan_says_which_of_the_draft_changes_is_a_file() {
        let plan = serde_json::json!({
            "actors": [
                { "actor": "ada", "entries": 3, "drafts": [
                    { "path": "alpha.md", "permalink": "alpha", "tombstone": false, "conflict": null },
                    { "path": "assets/deck.png", "kind": "file", "tombstone": false, "conflict": null },
                    { "path": "assets/old.png", "kind": "file", "tombstone": true, "conflict": null },
                ]},
                { "actor": "bo", "entries": 1, "drafts": [
                    { "path": "beta.md", "permalink": "beta", "tombstone": false, "conflict": null }
                ]},
            ],
            "contested_paths": [],
            "contested_addresses": [],
        });
        let lines = review_plan_lines(&plan).join("\n");
        assert!(
            lines.contains("ada (3 draft changes, 2 of them files)"),
            "her line counts them and says how many are files: {lines}"
        );
        assert!(
            lines.contains("    drafted the file assets/deck.png")
                && lines.contains("    deleted the file assets/old.png"),
            "and each file row says which it is: {lines}"
        );
        assert!(
            lines.contains("  bo (1 draft)"),
            "an actor drafting no files reads exactly as they always did: {lines}"
        );
        assert!(
            lines.contains("    drafted alpha.md"),
            "and so does a page: {lines}"
        );
    }

    /// Both kinds of trouble a fold runs into reach the person answering the
    /// plan, because a plan that shows one and hides the other is a clean plan
    /// that then refuses - which is the one thing this whole direction is
    /// built to avoid.
    #[test]
    fn the_plan_names_a_contested_path_and_a_contested_address() {
        let plan = serde_json::json!({
            "actors": [
                { "actor": "ada", "entries": 1, "drafts": [
                    { "path": "alpha.md", "permalink": "shared", "tombstone": false, "conflict": null }
                ]},
                { "actor": "bo", "entries": 1, "drafts": [
                    { "path": "beta.md", "permalink": "shared", "tombstone": false, "conflict": null }
                ]},
            ],
            "contested_paths": [{ "path": "plan.md", "actors": ["ada", "bo"] }],
            "contested_addresses": [
                { "permalink": "shared", "paths": ["alpha.md", "beta.md"], "actors": ["ada", "bo"] }
            ],
        });
        let lines = review_plan_lines(&plan).join("\n");
        assert!(
            lines.contains("plan.md is drafted by ada and bo"),
            "the contested path: {lines}"
        );
        assert!(
            lines.contains("'shared'") && lines.contains("alpha.md") && lines.contains("beta.md"),
            "the contested address names itself and both paths: {lines}"
        );
    }

    /// A domain nobody is drafting in says so and asks for nothing.
    #[test]
    fn an_empty_plan_asks_for_no_answer() {
        let lines = review_plan_lines(&serde_json::json!({ "actors": [] })).join("\n");
        assert!(lines.contains("Nobody is drafting"), "{lines}");
        assert!(!lines.contains("--fold"), "{lines}");
    }
}

#[cfg(test)]
mod index_reach_words_tests {
    use super::{daemon_answered_badly, listing_not_reached};

    /// A daemon that answered badly is a different state from a locked file,
    /// and says so without borrowing the lock sentence.
    #[test]
    fn a_bad_answer_names_the_daemon_not_a_lock() {
        let words = daemon_answered_badly("this listing", "domain_stats failed");
        assert!(words.contains("running Crystalline daemon"), "{words}");
        assert!(words.contains("crystalline doctor --fix"), "{words}");
        assert!(
            words.ends_with("The daemon reported: domain_stats failed"),
            "{words}"
        );
        assert!(!words.contains("owns the index at"), "{words}");
    }

    /// A failure that never reached a daemon does not blame one. The daemon
    /// probe and the database-path resolution both fail through the same
    /// `reach_index` return, and only one of them is the daemon's doing.
    #[test]
    fn a_failure_that_never_reached_a_daemon_does_not_name_one() {
        let words = listing_not_reached(
            "this listing",
            "could not resolve the default database path",
        );
        assert!(!words.contains("daemon"), "{words}");
        assert!(
            words.contains("crystalline doctor"),
            "a remedy a person can paste: {words}"
        );
        assert!(
            words.ends_with("The failure was: could not resolve the default database path"),
            "and the raw text trails rather than leads: {words}"
        );
    }
}

#[cfg(test)]
mod connect_identity_tests {
    use super::connect_identity;
    use crystalline_remote::{TokenIdentity, TokenStore};
    use crystalline_service::engine::OWNER_IDENTITY_NAME;

    /// No `--personal` is the machine credential, exactly as before this flag
    /// existed: the one an install that never hears of personal identities
    /// keeps writing.
    #[test]
    fn without_the_flag_the_machine_credential_is_addressed() {
        assert_eq!(
            connect_identity(false, None).unwrap(),
            TokenIdentity::Instance
        );
    }

    /// `--personal` alone is the machine owner, under the one fixed local name
    /// the engine resolves an owner share against - taken from the engine's own
    /// constant rather than re-typed here, so the two can never drift.
    #[test]
    fn personal_alone_addresses_the_owner_slot() {
        assert_eq!(
            connect_identity(true, None).unwrap(),
            TokenIdentity::Personal(OWNER_IDENTITY_NAME.to_string())
        );
    }

    /// `--as` is normalized before it addresses anything: the auth store folds
    /// a login name to trimmed lowercase, so `--as Bot` has to reach the same
    /// credential the account 'bot' connects for itself in Fluid.
    #[test]
    fn an_account_name_is_trimmed_and_lowercased_before_it_addresses_a_credential() {
        assert_eq!(
            connect_identity(true, Some("  Release-Bot.1  ")).unwrap(),
            TokenIdentity::Personal("release-bot.1".to_string())
        );
    }

    /// A name that still cannot address a credential after normalization is
    /// taught in the CLI's own words, naming the class a name may be drawn
    /// from - not handed the token store's generic refusal.
    #[test]
    fn a_name_the_allowlist_refuses_is_taught_rather_than_passed_through() {
        let err = connect_identity(true, Some("Ann+Lee"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("Ann+Lee"), "{err}");
        assert!(err.contains("lowercase letters, digits"), "{err}");
        assert!(
            !err.contains("is not a usable account name"),
            "the token store's generic refusal must not be what a caller sees: {err}"
        );

        // A control byte in the name reaches a terminal, so it is escaped
        // rather than printed.
        let err = connect_identity(true, Some("bo\u{1b}[31mt"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("\\u{1b}"), "{err}");
        assert!(!err.contains('\u{1b}'), "{err}");
    }

    /// The credential a personal connect writes is a file of its own beside the
    /// machine's, never the machine's: this pins the addressing end to end
    /// through the same derivation `save_resolving_for` uses internally, which
    /// is as far as a test can follow it without writing to the developer's
    /// real keychain.
    #[test]
    fn the_owner_credential_is_a_separate_file_from_the_machines() {
        let dir = tempfile::tempdir().unwrap();
        let owner =
            TokenStore::file_fallback_for(&connect_identity(true, None).unwrap(), dir.path())
                .unwrap();
        let bot = TokenStore::file_fallback_for(
            &connect_identity(true, Some("BOT")).unwrap(),
            dir.path(),
        )
        .unwrap();
        let machine =
            TokenStore::file_fallback_for(&connect_identity(false, None).unwrap(), dir.path())
                .unwrap();
        let path = |store: &TokenStore| match store {
            TokenStore::File { path } => path.clone(),
            other => panic!("a file fallback is a file: {other:?}"),
        };
        assert!(
            path(&owner).ends_with("github-token-personal-owner.json"),
            "{:?}",
            path(&owner)
        );
        assert!(
            path(&bot).ends_with("github-token-personal-bot.json"),
            "{:?}",
            path(&bot)
        );
        assert!(
            path(&machine).ends_with("github-token.json"),
            "{:?}",
            path(&machine)
        );
    }
}

#[cfg(test)]
mod first_sentence_tests {
    use super::first_sentence;

    #[test]
    fn the_period_is_included_and_nothing_after_it() {
        assert_eq!(first_sentence("One. Two. Three."), "One.");
    }

    #[test]
    fn text_with_no_period_space_comes_back_whole() {
        assert_eq!(
            first_sentence("No sentence break here"),
            "No sentence break here"
        );
    }
}

#[cfg(test)]
mod device_flow_error_tests {
    use super::device_flow_error;

    /// The one mapped case: an expired code gets the Authorize reminder and
    /// the applications url, not GitHub's bare "device_code expired".
    #[test]
    fn auth_expired_repeats_the_authorize_sentence_and_the_applications_url() {
        let err = device_flow_error(
            "https://github.com",
            crystalline_remote::RemoteError::auth_expired(),
        )
        .to_string();
        assert!(err.contains("expired"), "{err}");
        assert!(err.contains("Authorize"), "{err}");
        assert!(
            err.contains("https://github.com/settings/connections/applications"),
            "{err}"
        );
    }

    /// A GHES auth base carries through to the applications url in the
    /// mapped message, same as everywhere else this is derived.
    #[test]
    fn auth_expired_derives_the_applications_url_from_a_ghes_auth_base() {
        let err = device_flow_error(
            "https://github.example.com",
            crystalline_remote::RemoteError::auth_expired(),
        )
        .to_string();
        assert!(
            err.contains("https://github.example.com/settings/connections/applications"),
            "{err}"
        );
    }

    /// Every other error passes through unchanged - it already carries its
    /// own actionable message.
    #[test]
    fn every_other_error_passes_through_unchanged() {
        let err = device_flow_error(
            "https://github.com",
            crystalline_remote::RemoteError::offline("api.github.com", "connection refused"),
        )
        .to_string();
        assert_eq!(
            err,
            crystalline_remote::RemoteError::offline("api.github.com", "connection refused")
                .to_string()
        );
    }
}

#[cfg(test)]
mod relative_time_tests {
    use super::{humanize_duration, relative_time, time};

    #[test]
    fn humanize_duration_buckets_at_each_unit_boundary() {
        assert_eq!(humanize_duration(0), "0s");
        assert_eq!(humanize_duration(59), "59s");
        assert_eq!(humanize_duration(60), "1m");
        assert_eq!(humanize_duration(3_599), "59m");
        assert_eq!(humanize_duration(3_600), "1h");
        assert_eq!(humanize_duration(86_399), "23h");
        assert_eq!(humanize_duration(86_400), "1d");
        assert_eq!(humanize_duration(172_800), "2d");
    }

    #[test]
    fn relative_time_renders_past_instants_as_a_duration_ago() {
        let five_minutes_ago = (time::now() - time::minutes(5)).rfc3339();
        assert_eq!(relative_time(&five_minutes_ago), "5m ago");

        let three_days_ago = (time::now() - time::days(3)).rfc3339();
        assert_eq!(relative_time(&three_days_ago), "3d ago");
    }

    #[test]
    fn relative_time_falls_back_to_the_original_value_when_unparsable_or_future() {
        assert_eq!(relative_time("never"), "never");
        assert_eq!(relative_time(""), "");

        // A future instant (clock skew, a deliberately future value) must
        // never be rendered as "ago" - that would actively mislead.
        let five_minutes_from_now = (time::now() + time::minutes(5)).rfc3339();
        assert_eq!(relative_time(&five_minutes_from_now), five_minutes_from_now);
    }
}

#[cfg(test)]
mod contradictions_status_tests {
    use super::contradictions_lines;
    use serde_json::json;

    #[test]
    fn off_is_one_line() {
        let data = json!({ "contradictions": {
            "profile": "off", "model": null, "pending_pairs": null,
            "failing_pairs": null, "scored_pairs": 0, "last_error": null,
            "load_failed": false, "embedding_pending": false,
        }});
        assert_eq!(contradictions_lines(&data), vec!["Contradictions: off"]);
    }

    #[test]
    fn a_profile_names_its_model_and_the_pending_pairs() {
        let data = json!({ "contradictions": {
            "profile": "full", "model": "mdeberta-v3-base-xnli-2mil7",
            "pending_pairs": 12, "failing_pairs": 0, "scored_pairs": 40,
            "last_error": null, "load_failed": false, "embedding_pending": false,
        }});
        assert_eq!(
            contradictions_lines(&data),
            vec!["Contradictions: full (mdeberta-v3-base-xnli-2mil7), 12 pairs pending"]
        );
    }

    /// L1's own example: parked failures are "N pairs failing: <error>", not
    /// a load failure, even though both share `last_error`.
    #[test]
    fn failing_pairs_are_named_with_the_error_that_parked_them() {
        let data = json!({ "contradictions": {
            "profile": "full", "model": "mdeberta-v3-base-xnli-2mil7",
            "pending_pairs": 12, "failing_pairs": 2, "scored_pairs": 40,
            "last_error": "the batch failed", "load_failed": false,
            "embedding_pending": false,
        }});
        assert_eq!(
            contradictions_lines(&data),
            vec![
                "Contradictions: full (mdeberta-v3-base-xnli-2mil7), 12 pairs pending, 2 pairs failing: the batch failed"
            ]
        );
    }

    /// A load failure is a different reason from a parked batch failure, even
    /// though the pending count is known (the walk counted candidates before
    /// it ever reached the model). Singular "1 pair pending", and a build
    /// failure never retries on its own, so the remedy is its own line
    /// (lesson 36's copy-paste test).
    #[test]
    fn a_load_failure_is_named_as_such_not_as_failing_pairs() {
        let data = json!({ "contradictions": {
            "profile": "full", "model": "mdeberta-v3-base-xnli-2mil7",
            "pending_pairs": 1, "failing_pairs": 0, "scored_pairs": 0,
            "last_error": "contradiction model error: offline", "load_failed": true,
            "embedding_pending": false,
        }});
        assert_eq!(
            contradictions_lines(&data),
            vec![
                "Contradictions: full (mdeberta-v3-base-xnli-2mil7), 1 pair pending, the model could not be loaded: contradiction model error: offline",
                "  not retried until evolve.contradictions is set again or the daemon restarts; run:",
                "  crystalline config set evolve.contradictions full",
            ]
        );
    }

    /// Final review M1 and I4: a read-only daemon refuses the setting, so
    /// its remedy is a restart, never a command it would refuse; a failed
    /// download is tried again by the daemon itself, so it gets a note.
    #[test]
    fn the_load_failure_remedy_fits_a_read_only_daemon_and_a_failed_download() {
        let block = |retry: bool, read_only: bool| {
            json!({ "contradictions": {
                "profile": "full", "model": "mdeberta-v3-base-xnli-2mil7",
                "pending_pairs": 1, "failing_pairs": 0, "scored_pairs": 0,
                "last_error": "contradiction model error: offline", "load_failed": true,
                "load_retry": retry, "read_only": read_only, "embedding_pending": false,
            }})
        };
        let head = "Contradictions: full (mdeberta-v3-base-xnli-2mil7), 1 pair pending, the model could not be loaded: contradiction model error: offline";
        assert_eq!(
            contradictions_lines(&block(false, true)),
            vec![
                head,
                "  not retried until the daemon restarts (it serves read-only and refuses the setting); restart the daemon",
            ]
        );
        let retrying = vec![
            head,
            "  the download is tried again on its own, the wait doubling from five minutes up to an hour",
        ];
        assert_eq!(contradictions_lines(&block(true, false)), retrying);
        assert_eq!(contradictions_lines(&block(true, true)), retrying);
    }

    #[test]
    fn line_coverage_is_shown_beside_the_pending_count() {
        let data = json!({"contradictions": {
            "profile": "full", "model": "mdeberta-v3-base-xnli-2mil7",
            "pending_pairs": 3, "failing_pairs": 0, "scored_pairs": 40,
            "last_error": null, "load_failed": false, "embedding_pending": false,
            "embedding_model": "granite-embedding-97m-multilingual-r2",
            "line_floor": 0.86, "line_floor_missing": false,
            "lines_embedded": 812, "lines_eligible": 830,
        }});
        assert_eq!(
            contradictions_lines(&data),
            vec!["Contradictions: full (mdeberta-v3-base-xnli-2mil7), 3 pairs pending, lines 812/830 embedded".to_string()]
        );
    }

    #[test]
    fn a_missing_floor_is_the_reason_named_first() {
        let data = json!({"contradictions": {
            "profile": "full", "model": "mdeberta-v3-base-xnli-2mil7",
            "pending_pairs": null, "failing_pairs": null, "scored_pairs": 0,
            "last_error": null, "load_failed": false, "embedding_pending": false,
            "embedding_model": "text-embedding-3-small",
            "line_floor": null, "line_floor_missing": true,
            "lines_embedded": null, "lines_eligible": null,
        }});
        assert_eq!(
            contradictions_lines(&data),
            vec!["Contradictions: full (mdeberta-v3-base-xnli-2mil7), not counted yet, not run: the embedding model 'text-embedding-3-small' has no measured line-similarity floor".to_string()]
        );
    }

    /// L7/lesson 62: partial embedding coverage is named, so a bare "0 pairs
    /// pending" never reads as "fully checked".
    #[test]
    fn embedding_pending_is_named_when_pending_is_zero() {
        let data = json!({ "contradictions": {
            "profile": "full", "model": "mdeberta-v3-base-xnli-2mil7",
            "pending_pairs": 0, "failing_pairs": 0, "scored_pairs": 3,
            "last_error": null, "load_failed": false, "embedding_pending": true,
        }});
        assert_eq!(
            contradictions_lines(&data),
            vec![
                "Contradictions: full (mdeberta-v3-base-xnli-2mil7), 0 pairs pending, embedding not finished for some candidates"
            ]
        );
    }

    /// L7: a daemon that has not walked yet (or a standalone read, which
    /// never walks at all) says "not counted yet", never a bare `0` and never
    /// a daemon-specific phrase that would be wrong for the daemon's own
    /// fresh-start case.
    #[test]
    fn pending_not_yet_known_is_named_not_counted_yet() {
        let data = json!({ "contradictions": {
            "profile": "full", "model": "mdeberta-v3-base-xnli-2mil7",
            "pending_pairs": null, "failing_pairs": null, "scored_pairs": 3,
            "last_error": null, "load_failed": false, "embedding_pending": false,
        }});
        assert_eq!(
            contradictions_lines(&data),
            vec!["Contradictions: full (mdeberta-v3-base-xnli-2mil7), not counted yet"]
        );
    }

    /// A config file written by a development build that still had `light` or
    /// `english-only` does not break anything: the check is off, and status
    /// says the value is not known and names the accepted ones.
    #[test]
    fn a_removed_profile_in_the_config_reads_as_off_with_the_accepted_values_named() {
        for removed in ["light", "english-only"] {
            let data = json!({ "contradictions": {
                "profile": removed, "model": null,
                "pending_pairs": null, "failing_pairs": null, "scored_pairs": 0,
                "last_error": null, "load_failed": false, "embedding_pending": false,
            }});
            let lines = contradictions_lines(&data);
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(lines[0].starts_with("Contradictions: off ("), "{lines:?}");
            assert!(lines[0].contains(&format!("'{removed}'")), "{lines:?}");
            assert!(lines[0].contains("not a known value"), "{lines:?}");
            assert!(lines[0].contains("off or full"), "{lines:?}");
        }
        let off = json!({ "contradictions": { "profile": "off", "model": null }});
        assert_eq!(contradictions_lines(&off), vec!["Contradictions: off"]);
    }

    /// The device of the loaded model follows the pending count, the way the
    /// embeddings line ends with its device; a reason still comes last.
    #[test]
    fn the_loaded_model_names_its_device() {
        let data = json!({ "contradictions": {
            "profile": "full", "model": "mdeberta-v3-base-xnli-2mil7",
            "pending_pairs": 3, "failing_pairs": 0, "scored_pairs": 40,
            "last_error": null, "load_failed": false, "embedding_pending": true,
            "device": "cpu (fallback: metal failed: out of memory)",
        }});
        assert_eq!(
            contradictions_lines(&data),
            vec![
                "Contradictions: full (mdeberta-v3-base-xnli-2mil7), 3 pairs pending, device: cpu (fallback: metal failed: out of memory), embedding not finished for some candidates"
            ]
        );
        let mut metal = data.clone();
        metal["contradictions"]["device"] = json!("metal");
        metal["contradictions"]["embedding_pending"] = json!(false);
        assert_eq!(
            contradictions_lines(&metal),
            vec![
                "Contradictions: full (mdeberta-v3-base-xnli-2mil7), 3 pairs pending, device: metal"
            ]
        );
    }

    #[test]
    fn an_older_daemon_without_the_block_prints_nothing() {
        assert!(contradictions_lines(&json!({})).is_empty());
    }
}

#[cfg(test)]
mod embeddings_line_tests {
    use super::{embedding_pace_lines, embeddings_line};

    #[test]
    fn the_backlog_is_always_shown_and_the_pause_while_it_lasts() {
        let calm = serde_json::json!({ "embeddings": { "backlog": 0 } });
        assert_eq!(
            embedding_pace_lines(&calm),
            ["  embedding backlog: 0 chunks"]
        );
        let paused = serde_json::json!({ "embeddings": {
            "backlog": 1200,
            "paused": { "until": "2026-12-15T10:05:00Z", "kind": "unavailable" },
        }});
        assert_eq!(
            embedding_pace_lines(&paused),
            [
                "  embedding: paused until 2026-12-15T10:05:00Z (unavailable)",
                "  embedding backlog: 1200 chunks",
            ]
        );
        let older = serde_json::json!({ "embeddings": {}, "activity": { "embedding_backlog": 7 } });
        assert_eq!(
            embedding_pace_lines(&older),
            ["  embedding backlog: 7 chunks"]
        );
    }

    /// Both lines with the device of each kind and with every reason, the
    /// two models apart.
    #[test]
    fn both_lines_name_the_card_or_the_reason() {
        use crystalline_index::CpuReason::{self, *};
        use crystalline_index::device::{DeveloperModeWhy, DeviceReport, OffBy};
        let because = |reason: CpuReason| {
            DeviceReport {
                reason: Some(reason),
                ..DeviceReport::onnx_cpu()
            }
            .to_string()
        };
        // Without the add-on's runtime.
        let built_in = |reason: CpuReason| {
            DeviceReport {
                reason: Some(reason),
                ..DeviceReport::cpu()
            }
            .to_string()
        };
        let fallback = |why: &str| built_in(Fallback(why.to_string()));
        let devices = [
            DeviceReport::webgpu("Some Card 5").to_string(),
            DeviceReport::onnx_cpu().to_string(),
            DeviceReport::cpu().to_string(),
            built_in(Off(OffBy::Environment)),
            built_in(Off(OffBy::Setting)),
            because(NoCard("no graphics card was found".to_string())),
            because(OnlyDaemon),
            because(DeveloperMode(DeveloperModeWhy::On)),
            because(DeveloperMode(DeveloperModeWhy::Unknown)),
            because(NotProven(
                "could not confirm which graphics card ran: Windows does not list the card"
                    .to_string(),
            )),
            because(NotProven(
                "the model ran on Other Card, not on the dedicated card".to_string(),
            )),
            because(BadEnds),
            fallback("gpu add-on is for another version, run crystalline gpu install"),
            fallback("gpu add-on is damaged: dxcompiler.dll, run crystalline gpu install"),
            fallback("the Visual C++ runtime is missing (MSVCP140.dll), install it from <address>"),
            fallback("telemetry could not be switched off, the add-on is not loaded"),
            fallback("the model file for the add-on is missing, run crystalline gpu install"),
            fallback("onnxruntime did not load: broken"),
            fallback("the graphics plug-in did not load: broken"),
        ];
        let mut lines = Vec::new();
        for (at, device) in devices.iter().enumerate() {
            // The other model has another reason.
            let other = &devices[(at + 1) % devices.len()];
            let embeddings = serde_json::json!({
                "active_model": "e", "embedded_chunks": 3, "total_chunks": 4,
                "hybrid_available": true, "device": device,
            });
            lines.push(embeddings_line(&embeddings));
            let data = serde_json::json!({ "contradictions": {
                "profile": "full", "model": "c", "pending_pairs": 0, "device": other,
            }});
            lines.extend(super::contradictions_lines(&data));
        }
        insta::assert_snapshot!(lines.join("\n"));
    }

    #[test]
    fn the_embeddings_line_names_the_device_when_the_report_has_one() {
        let base = serde_json::json!({
            "active_model": "granite-embedding-97m-multilingual-r2",
            "embedded_chunks": 3, "total_chunks": 4, "hybrid_available": true,
        });
        assert_eq!(
            embeddings_line(&base),
            "Embeddings: 3/4 chunks embedded with 'granite-embedding-97m-multilingual-r2', default search: hybrid",
            "an older daemon or a remote provider: no device, no guess"
        );
        for device in [
            "metal",
            "cpu",
            "cpu (fallback: metal failed: out of memory)",
            "cpu (off by CRYSTALLINE_ACCELERATION)",
        ] {
            let mut emb = base.clone();
            emb["device"] = serde_json::json!(device);
            assert!(
                embeddings_line(&emb)
                    .ends_with(&format!(", default search: hybrid, device: {device}")),
                "{device}"
            );
        }
    }
}

/// What `crystalline github app set` was handed: the App's ids and the files
/// its private key and secrets are read from.
pub(crate) struct AppFiles {
    pub app_id: u64,
    pub client_id: String,
    pub private_key: PathBuf,
    pub client_secret: Option<PathBuf>,
    pub webhook_secret: Option<PathBuf>,
}

/// Reads one secret file, losing exactly one trailing line break the way the
/// `_FILE` variables do. An empty file is refused, naming the flag and the
/// path, never a value.
fn read_secret_file(flag: &str, path: &Path) -> Result<String> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        anyhow!(
            "{flag} names {}, which cannot be read ({e})",
            path.display()
        )
    })?;
    let value = crystalline_core::secret_env::trim_one_line_break(&text).to_string();
    if value.trim().is_empty() {
        bail!("{flag} names {}, which is empty", path.display());
    }
    Ok(value)
}

/// The share identity mode in effect for this process, which has no engine:
/// the App is asked of what is cheap to read. With the vault installed in
/// this process (a sealing command on Postgres), `presence` asks the vault;
/// a vault that does not answer leaves the mode not checked.
fn share_identity_here(
    loaded: &crystalline_service::LoadedConfig,
    cfg: &GlobalConfig,
) -> crystalline_core::config::EffectiveShareIdentity {
    use crystalline_core::config::GithubAppPresence;
    let app = match app_home(loaded, test_token_store_dir().as_deref()) {
        Ok(home) => home.presence(&loaded.overlay),
        Err(_) => GithubAppPresence::None,
    };
    crystalline_core::config::EffectiveShareIdentity::resolve(
        cfg.github_share_identity_setting(),
        app,
    )
}

/// The line a personal connect prints after it saved: the mode is not
/// checked (it would depend on an App sealed in the database that was not
/// read), or the hint to turn on personal sharing, or nothing.
fn share_identity_note(
    share_identity: &crystalline_core::config::EffectiveShareIdentity,
) -> Option<String> {
    if !share_identity.is_checked() {
        Some(format!("Shares run on: {}", share_identity.reason_text()))
    } else if !matches!(
        share_identity.mode,
        crystalline_core::config::ShareIdentityMode::Personal
    ) {
        Some(
            "Run: crystalline config set github.share_identity personal to share with personal identities"
                .to_string(),
        )
    } else {
        None
    }
}

/// Where this CLI process finds and keeps the GitHub App: the effective
/// `github.api_url` of `loaded`, and the state directory beside the token
/// store, or only the file under `token_store_dir` (the test seam, see
/// [`test_token_store_dir`]).
fn app_home(
    loaded: &crystalline_service::LoadedConfig,
    token_store_dir: Option<&Path>,
) -> Result<crystalline_service::engine::AppHome> {
    let api_url = loaded
        .effective
        .github
        .as_ref()
        .and_then(|g| g.api_url.clone());
    Ok(match token_store_dir {
        Some(dir) => crystalline_service::engine::AppHome::new(api_url, dir.to_path_buf(), true),
        None => crystalline_service::engine::AppHome::new(
            api_url,
            config::origins_state_dir()
                .map_err(|e| anyhow!("could not resolve the state directory: {e}"))?,
            false,
        ),
    })
}

/// Tells a running daemon that the saved App changed, so it drops the one
/// it holds. Only the notice travels; the credentials never do. Sent
/// whatever `--config` names: the App store lives in this machine's state
/// directory, which the one daemon reads whichever config file it serves.
async fn notify_daemon_app_changed() -> DaemonNotice {
    match crystalline_service::client::ctl_if_running(serde_json::json!({
        "v": 1, "cmd": "github_app_changed",
    }))
    .await
    {
        Ok(Some(_)) => DaemonNotice::Notified,
        Ok(None) => DaemonNotice::NotRunning,
        Err(e) => DaemonNotice::Refused(e.to_string()),
    }
}

/// Whether a GitHub App decides access to a team domain connected from this
/// machine: an App configured, usable or not, read from the environment and
/// the saved App without asking GitHub (the engine's own
/// `github_app_configured`). An App store that cannot be read counts as
/// configured, as the engine counts it.
pub fn github_app_decides_access(config_override: Option<&Path>) -> Result<bool> {
    let loaded = load(config_override)?;
    let home = app_home(&loaded, test_token_store_dir().as_deref())?;
    Ok(!matches!(home.configured(&loaded.overlay), Ok(None)))
}

/// `crystalline github app status`: the daemon's view when one is running
/// and no `--config` names another file, else this process's own read of
/// the environment and the App store. GitHub is asked for the slug and the
/// installations either way. No secret is printed.
pub async fn github_app_status(
    config_override: Option<&Path>,
    token_store_dir: Option<&Path>,
    json: bool,
) -> Result<()> {
    let from_daemon = match config_override {
        Some(_) => None,
        None => crystalline_service::client::ctl_if_running(serde_json::json!({
            "v": 1, "cmd": "github_app_status",
        }))
        .await?
        .map(serde_json::from_value::<crystalline_service::engine::GithubAppStatus>)
        .transpose()?,
    };
    let status = match from_daemon {
        Some(status) => status,
        None => {
            let loaded = load(config_override)?;
            app_home(&loaded, token_store_dir)?
                .status(&loaded.overlay)
                .await
        }
    };
    print_github_app_status(&status, json)
}

/// `crystalline github app set`: reads the secrets from their files,
/// validates the App against GitHub and saves it (see
/// [`crystalline_service::engine::AppHome::save`]), then tells a running
/// daemon to drop the App it holds.
pub async fn github_app_set(
    files: AppFiles,
    config_override: Option<&Path>,
    token_store_dir: Option<&Path>,
    json: bool,
) -> Result<()> {
    let loaded = load(config_override)?;
    if loaded.effective.read_only() {
        bail!("{}", crystalline_service::engine::EngineError::ReadOnly);
    }
    let api_url = loaded
        .effective
        .github
        .as_ref()
        .and_then(|g| g.api_url.clone());
    // Before any file is read or GitHub is asked: the environment decides.
    if loaded.overlay.github_app(api_url.as_deref()).is_some() {
        bail!("{}", crystalline_service::engine::APP_FROM_ENV);
    }
    let client_id = files.client_id.trim().to_string();
    if client_id.is_empty() {
        bail!("--client-id is empty");
    }
    let credentials = crystalline_remote::AppCredentials {
        app_id: files.app_id,
        client_id,
        private_key: read_secret_file("--private-key-file", &files.private_key)?,
        client_secret: files
            .client_secret
            .as_deref()
            .map(|path| read_secret_file("--client-secret-file", path))
            .transpose()?,
        webhook_secret: files
            .webhook_secret
            .as_deref()
            .map(|path| read_secret_file("--webhook-secret-file", path))
            .transpose()?,
        slug: None,
        host: String::new(),
    };
    let token_store_dir = sealing_route(&loaded, token_store_dir).await?;
    let status = app_home(&loaded, token_store_dir)?
        .save(&loaded.overlay, credentials)
        .await?;
    let told = notify_daemon_app_changed().await;
    print_github_app_status(&status, json)?;
    if !json {
        report_daemon_notice(&told);
    }
    Ok(())
}

/// `crystalline github app remove`: deletes the saved App and its keychain
/// marker, then tells a running daemon to drop the App it holds.
pub async fn github_app_remove(
    config_override: Option<&Path>,
    token_store_dir: Option<&Path>,
    json: bool,
) -> Result<()> {
    let loaded = load(config_override)?;
    if loaded.effective.read_only() {
        bail!("{}", crystalline_service::engine::EngineError::ReadOnly);
    }
    let token_store_dir = sealing_route(&loaded, token_store_dir).await?;
    let removal = app_home(&loaded, token_store_dir)?.remove(&loaded.overlay)?;
    let told = notify_daemon_app_changed().await;
    if json {
        let mut report = serde_json::json!({
            "removed": true,
            "keychain_unreadable": removal.keychain_unreadable,
            "daemon": told.as_str(),
        });
        if let DaemonNotice::Refused(e) = &told {
            report["daemon_error"] = serde_json::json!(e);
        }
        println!("{report}");
    } else {
        println!(
            "Removed the GitHub App. Origin operations use this instance's GitHub sign-in again."
        );
        if let Some(reason) = &removal.keychain_unreadable {
            println!(
                "The keychain could not be read ({reason}), so a GitHub App saved there may remain. Run crystalline github app remove again once the keychain is unlocked."
            );
        }
        report_daemon_notice(&told);
    }
    Ok(())
}

/// Where `github app set` and `remove` keep the App: on Postgres it is
/// sealed in the database by this process ([`route_sealing_command`]),
/// refused before anything is written without the key or while another
/// instance owns the database, and the test seam's folder gives way to the
/// vault. On Turso `token_store_dir` as given.
///
/// [`route_sealing_command`]: crystalline_service::route_sealing_command
async fn sealing_route<'a>(
    loaded: &crystalline_service::LoadedConfig,
    token_store_dir: Option<&'a Path>,
) -> Result<Option<&'a Path>> {
    match crystalline_service::route_sealing_command(&loaded.effective).await? {
        crystalline_service::SecretRoute::Local => Ok(token_store_dir),
        _ => Ok(None),
    }
}

/// The line a person reads when a running daemon could not be told.
fn report_daemon_notice(told: &DaemonNotice) {
    if let DaemonNotice::Refused(e) = told {
        println!("A running daemon could not be told ({e}); restart it so it picks up the change.");
    }
}

/// Prints an App status, as compact JSON or as lines a person reads.
fn print_github_app_status(
    status: &crystalline_service::engine::GithubAppStatus,
    json: bool,
) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string(status)?);
        return Ok(());
    }
    if !status.configured {
        println!("No GitHub App is configured. Run: crystalline github app set --help");
        if let Some(error) = &status.error {
            println!("{error}");
        }
        return Ok(());
    }
    let unknown = || "?".to_string();
    println!(
        "GitHub App {} (id {}, client id {}) from the {}",
        status.slug.clone().unwrap_or_else(unknown),
        status
            .app_id
            .map(|id| id.to_string())
            .unwrap_or_else(unknown),
        status.client_id.clone().unwrap_or_else(unknown),
        status.source.clone().unwrap_or_else(unknown),
    );
    let set = |on: bool| if on { "set" } else { "not set" };
    println!(
        "  client secret: {}, webhook secret: {}",
        set(status.client_secret_set),
        set(status.webhook_secret_set)
    );
    match &status.installations {
        Some(accounts) if accounts.is_empty() => println!("  not installed on any account yet"),
        Some(accounts) => println!("  installed on: {}", accounts.join(", ")),
        None => {}
    }
    if let Some(error) = &status.error {
        println!("  [problem] {error}");
    }
    Ok(())
}

#[cfg(test)]
mod register_request_tests {
    use super::*;

    /// A relative `--path` goes to the daemon as an absolute one: the daemon
    /// works in a folder of its own, so a relative one would name another
    /// place there.
    #[test]
    fn a_relative_path_is_sent_absolute() {
        let request = register_request("file", Some("kb"), Some(Path::new("kb"))).unwrap();
        let sent = request["path"].as_str().unwrap();
        assert!(Path::new(sent).is_absolute(), "{request}");
        assert_eq!(
            Path::new(sent),
            std::env::current_dir().unwrap().join("kb"),
            "{request}"
        );
        assert_eq!(request["cmd"], "domain_register");
        assert_eq!(request["kind"], "file");
        assert_eq!(request["name"], "kb");
    }

    #[test]
    fn a_virtual_registration_sends_no_path() {
        let request = register_request("virtual", Some("notes"), None).unwrap();
        assert!(request["path"].is_null(), "{request}");
        assert_eq!(request["kind"], "virtual");
    }
}

#[cfg(test)]
mod share_identity_tests {
    use super::*;

    /// A vault lookup that failed leaves the App not checked; one that
    /// answered says whether an App is saved.
    #[test]
    fn a_failed_vault_lookup_leaves_the_app_not_checked() {
        use crystalline_core::config::GithubAppPresence;
        use crystalline_remote::{AppLookup, AppStore, RemoteError};
        let refused = Err(RemoteError::Refused("timed out".to_string()));
        assert_eq!(
            crystalline_service::engine::presence_from_lookup(refused),
            GithubAppPresence::Sealed
        );
        let empty = Ok(AppLookup {
            store: AppStore::Vault {
                name: "github-app".to_string(),
            },
            credentials: None,
            keychain_failed: None,
            marker: None,
        });
        assert_eq!(
            crystalline_service::engine::presence_from_lookup(empty),
            GithubAppPresence::None
        );
    }

    /// A share identity that was not checked is said so after a personal
    /// connect; a checked one gives the hint only outside personal mode.
    #[test]
    fn the_share_identity_note_after_a_personal_connect() {
        use crystalline_core::config::{
            EffectiveShareIdentity, GithubAppPresence, ShareIdentityMode,
        };
        let sealed = EffectiveShareIdentity::resolve(None, GithubAppPresence::Sealed);
        assert_eq!(
            share_identity_note(&sealed).as_deref(),
            Some("Shares run on: sealed in the database (not checked)")
        );
        let no_app = EffectiveShareIdentity::resolve(None, GithubAppPresence::None);
        assert!(
            share_identity_note(&no_app)
                .unwrap()
                .starts_with("Run: crystalline config set github.share_identity personal")
        );
        let personal = EffectiveShareIdentity::resolve(
            Some(ShareIdentityMode::Personal),
            GithubAppPresence::None,
        );
        assert_eq!(share_identity_note(&personal), None);
    }
}

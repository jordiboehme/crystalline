//! The ctl control protocol: newline-delimited JSON over the socket.
//!
//! Each request is one JSON line `{ "v": 1, "cmd": ..., ... }`; each response is
//! one line `{ "v": 1, "ok": true, "data": ... }` or
//! `{ "v": 1, "ok": false, "error": ... }`. Commands: sync, status, reindex,
//! file_stamps, collect_orphaned_domains, reflection_overdue, name_report,
//! fix_local_spellings, finish_rename_questions,
//! sessions, holder, tool, configure, domain_rename, origin_add,
//! origin_update, origin_status,
//! origin_share, origin_withdraw, origin_changes, origin_discard, origin_resolve,
//! provision, domain_register, routing_config, skill_sightings, served_skills,
//! maintenance_stamp,
//! desktop_offer,
//! forget_domain, forget_credential, sources_reload, mounted_routing,
//! update_facts, shutdown. This is the operator channel plus the `tool`
//! command, which dispatches a daemon-attached CLI data verb to the shared
//! engine and returns raw engine JSON; an MCP client's data operations still
//! go over the MCP handshake.

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use interprocess::local_socket::tokio::Stream as IpcStream;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crystalline_remote::ops::DiscardTarget;

use crate::daemon::Shared;
use crate::engine::{ConfigureAction, EmbedOutcome, Engine, ShareActor};

/// The protocol version carried on every ctl envelope.
pub const CTL_VERSION: u64 = 1;

/// Serve the ctl protocol on a connection until the peer disconnects or a
/// `shutdown` command is handled.
pub async fn serve_ctl(stream: IpcStream, shared: Arc<Shared>) {
    let (read, mut write) = tokio::io::split(stream);
    let mut reader = BufReader::new(read);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (response, shutdown) = match serde_json::from_str::<Value>(trimmed) {
            Ok(req) => handle(&req, &shared).await,
            Err(e) => (envelope_err(format!("invalid json: {e}")), false),
        };
        let mut out = serde_json::to_string(&response).unwrap_or_default();
        out.push('\n');
        if write.write_all(out.as_bytes()).await.is_err() {
            break;
        }
        let _ = write.flush().await;
        if shutdown {
            shared.trigger_shutdown("ctl shutdown");
            break;
        }
    }
}

/// One ctl request answered as the daemon would on its control socket, over
/// `engine` with nothing else running: the seam an integration test drives
/// the socket's verbs through.
#[cfg(feature = "testing")]
#[doc(hidden)]
pub async fn answer_for_test(engine: Arc<Engine>, req: &Value) -> Value {
    handle(req, &Arc::new(Shared::for_test(engine))).await.0
}

/// [`answer_for_test`] with the daemon's update state in place of the one
/// a test daemon detects for an exe it does not have.
#[cfg(feature = "testing")]
#[doc(hidden)]
pub async fn answer_for_test_with_update(
    engine: Arc<Engine>,
    update: Arc<crate::update::UpdateState>,
    req: &Value,
) -> Value {
    let mut shared = Shared::for_test(engine);
    shared.update = update;
    handle(req, &Arc::new(shared)).await.0
}

/// Handle one ctl request, returning the response envelope and whether the
/// daemon should shut down after replying.
///
/// Whoever reaches the control socket is the owner of this machine, so an
/// error may name a file of it ([`crystalline_engine::owner_call`]). The verbs
/// of a loop's runner are left out: what they answer goes into the record of a
/// run, which other people read.
pub(crate) async fn handle(req: &Value, shared: &Arc<Shared>) -> (Value, bool) {
    let cmd = req.get("cmd").and_then(Value::as_str).unwrap_or("");
    let owner = !crate::automation_ctl::AUTOMATION_COMMANDS.contains(&cmd);
    crystalline_engine::owner_call::within_if(owner, handle_request(req, shared)).await
}

async fn handle_request(req: &Value, shared: &Arc<Shared>) -> (Value, bool) {
    let localized = localized_request(req, &shared.engine).await;
    let req = localized.as_ref().unwrap_or(req);
    let cmd = req.get("cmd").and_then(Value::as_str).unwrap_or("");
    // An `origin_*` command on a mounted domain is its server's to answer
    // (Task 13): `crystalline origin status|update|share|withdraw|resolve`
    // on it go there as the tool each stands for.
    if cmd.starts_with("origin_")
        && let Some(routed) = crate::route::origin_command_routed(&shared.engine, req).await
    {
        return match routed {
            Ok(data) => (envelope_ok(data), false),
            Err(e) => (envelope_err(e.to_string()), false),
        };
    }
    match cmd {
        "status" => {
            let intent = crate::instance::serve_intent();
            let mut data = json!({
                "pid": shared.pid,
                "version": crystalline_core::VERSION,
                "uptime_secs": shared.uptime_secs(),
                "sessions": shared.session_count(),
                // The bounded life, when this daemon has one: seconds of
                // idleness it leaves after, null for a daemon that outlives
                // its clients. `crystalline status` renders it as a line.
                "idle_exit_secs": shared.idle_exit().map(|d| d.as_secs()),
                "http": shared.http_addr.clone(),
                // The effective `auth.mcp` this daemon resolved from the
                // address it binds: `on`, `explicit` and `http`. `status` and
                // `doctor` show it, so they never disagree with the door.
                "auth_mcp": shared.engine.auth_mcp_state(),
                "http_sessions": shared.http_session_count(),
                "read_only": shared.engine.read_only(),
                // The config file this daemon reads, null when it has none
                // to name. Here and not in `Engine::status_report`, which
                // answers people who may not see a path of this machine.
                "config_path": shared
                    .engine
                    .config_file_path()
                    .map(|path| crate::shaping::canonical_config_path(&path)),
                // How this daemon came to be running, and the Host allow-list
                // it serves with: a probe that cannot see these cannot tell a
                // managed daemon from one a client spawned. Both come from the
                // intent this process recorded before it took the lock, so
                // `started_by` is "unknown" when nothing recorded one rather
                // than when the daemon is old.
                "started_by": intent.map(|i| i.started_by.as_str()).unwrap_or("unknown"),
                "allowed_hosts": intent.map(|i| i.allowed_hosts.clone()).unwrap_or_default(),
                // Where this daemon runs, read now: its working directory and,
                // on Windows, its job and package identity. `crystalline
                // status` prints it as one line, `doctor` in full.
                "runs_in": crate::runs_in::RunsIn::here(),
                // Since when GitHub has not said who may use the domains
                // connected through the GitHub App (RFC 3339), null while it
                // answers. `doctor` names it.
                "github_access_degraded_since": shared
                    .engine
                    .github_access_degraded()
                    .map(|since| since.rfc3339()),
                // The part of that outage where the last answers still
                // serve, and the repositories GitHub does not show to the
                // App at all (their domains are closed).
                "github_access_stale_since": shared
                    .engine
                    .github_access_stale_since()
                    .map(|since| since.rfc3339()),
                "github_access_closed": shared.engine.github_access_closed(),
                "github_agent_identity_admin": shared.engine.github_agent_identity_is_admin().await,
            });
            // How this daemon signs in to its Postgres database with RDS IAM:
            // its token's end and its last signing error, never the token.
            // Absent with a password. `crystalline status` shows it in place
            // of the command's own.
            #[cfg(feature = "postgres")]
            if let Some(auth) = crate::durable::database_auth_here(&shared.engine.config()) {
                data["database_auth"] = auth.to_json();
            }
            match shared.engine.status_report().await {
                Ok(report) => {
                    if let (Value::Object(a), Value::Object(b)) = (&mut data, report) {
                        a.extend(b);
                    }
                    // The connected servers, and the local domains they hide.
                    data["sources"] = crate::route::sources_status(&shared.engine);
                    let mut hidden: Vec<String> =
                        shared.engine.shadowed_domains().into_iter().collect();
                    hidden.sort();
                    data["shadowed_domains"] = json!(hidden);
                    (envelope_ok(data), false)
                }
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // Who this daemon is, from memory: the record it published plus its
        // state folder. A client asks this before it attaches, instead of
        // trusting a `service.json` that may be stale or private, so it must
        // never touch the store (`status` does).
        "holder" => (envelope_ok(holder_data(shared.pid)), false),
        // The install method detected at start, whether the update check is
        // on, and the last check in its answered shape (`UpdateFacts`), from
        // memory: `status` asks this and reads the cache file only when the
        // daemon cannot answer.
        "update_facts" => {
            let facts = shared.update.facts(shared.engine.update_settings().0);
            match serde_json::to_value(facts) {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        "sessions" => (
            envelope_ok(json!({
                "count": shared.session_count(),
                "sessions": shared.sessions_json(),
            })),
            false,
        ),
        // Dispatch a data verb to the shared engine and return its JSON, so a
        // daemon-attached CLI data command receives engine JSON directly rather
        // than the MCP stream's format-dependent tool envelope (TOON by
        // default). The engine methods self-guard read-only mutations, so this
        // keeps the same refusals the MCP path gave.
        //
        // The caller is this machine's owner, so a call for a domain from a
        // connected server goes to that server and a call over all domains
        // asks every server too (`crate::route`). With no server connected
        // the answer is exactly the engine's.
        "tool" => {
            let tool = req.get("tool").and_then(Value::as_str).unwrap_or("");
            let args = req.get("args").cloned().unwrap_or_else(|| json!({}));
            // A caller on a budget (the recall hook) says how long a source
            // may take; it never waits longer than the route's own limits.
            // Zero is no budget at all, so it is read as none given.
            let deadline = req
                .get("deadline_ms")
                .and_then(Value::as_u64)
                .filter(|ms| *ms > 0)
                .map(std::time::Duration::from_millis);
            // A hook says that nobody asked for its call, and the connected
            // servers hear it too.
            let automatic = req.get(crystalline_remote::AUTOMATIC_KEY);
            let agent = crystalline_remote::ForwardedAgent {
                automatic: automatic.and_then(Value::as_bool).unwrap_or(false),
                ..Default::default()
            };
            match crate::route::run_tool_routed(&shared.engine, tool, args, &agent, deadline).await
            {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // `crystalline connect`, `disconnect` and `domain rename --local`
        // wrote sources.json from their own process: read it again (with this
        // machine's domains as they stand now), and ask the sources once in
        // the background.
        "sources_reload" => {
            let said = match shared.engine.sources() {
                Some(sources) => {
                    let mut said = sources.set_local(shared.engine.local_domains());
                    said.extend(sources.reload());
                    // A source that went (a disconnect) takes what this
                    // machine installed from it along.
                    crate::route::retire_gone_sources(&shared.engine).await;
                    let refreshing = sources.clone();
                    tokio::spawn(async move {
                        refreshing
                            .refresh(crystalline_remote::ONE_DOMAIN_LIMIT)
                            .await;
                    });
                    // Both halves can say the same thing: once is enough.
                    let mut once = Vec::new();
                    for announcement in said {
                        if !once.contains(&announcement) {
                            once.push(announcement);
                        }
                    }
                    once
                }
                None => Vec::new(),
            };
            let said: Vec<String> = said.iter().map(ToString::to_string).collect();
            (envelope_ok(json!({ "announcements": said })), false)
        }
        // Session start: every source's routing model, refreshed through its
        // etag within the deadline, then the mounted part from the caches.
        "mounted_routing" => {
            // How long the caller waits for this answer. The refresh itself
            // runs with the configured deadline in a task of its own, so a
            // server that is slow but up is never counted as failed (marked
            // down, its pool dropped) because a caller stopped waiting. It
            // finishes in the background and updates the cache.
            let refresh_deadline =
                std::time::Duration::from_millis(shared.engine.config().remote_deadline_ms());
            let wait = req
                .get("deadline_ms")
                .and_then(Value::as_u64)
                .map(std::time::Duration::from_millis)
                .unwrap_or(refresh_deadline);
            // `shadowed` is said only when this daemon has its sources: one
            // serving an explicit --db or --config has none, and a hook then
            // reads the caches itself rather than lose the hidden copies and
            // the mounts both.
            let (routing, shadowed) = match shared.engine.sources() {
                Some(sources) => {
                    sources.reload_if_changed();
                    crate::route::sync_local(&shared.engine, &sources).await;
                    let unasked = if sources.is_empty() {
                        Default::default()
                    } else {
                        refresh_within(&sources, refresh_deadline, wait).await
                    };
                    (
                        sources.mounted_routing_unasked(&unasked),
                        Some(sources.shadowed()),
                    )
                }
                None => (crystalline_remote::MountedRouting::default(), None),
            };
            let domains: Vec<Value> = routing
                .domains
                .iter()
                .map(|m| {
                    json!({
                        "name": m.local,
                        "source": m.source,
                        "bullets": m.bullets,
                        "domain_read_only": m.domain_read_only,
                        "reflect_open": m.reflect_open,
                    })
                })
                .collect();
            let mut answer = json!({ "domains": domains, "stale": routing.stale });
            if let Some(shadowed) = shadowed {
                answer["shadowed"] = json!(shadowed);
            }
            (envelope_ok(answer), false)
        }
        "sync" => {
            let domain = req.get("domain").and_then(Value::as_str);
            let embed = req.get("embed").and_then(Value::as_bool).unwrap_or(false);
            let take_over = req
                .get("take_over")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let accept_disk = req
                .get("accept_disk")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match shared
                .engine
                .sync_with(domain, take_over, accept_disk)
                .await
            {
                Ok(mut data) => {
                    // After the sync has returned: a synced MANIFEST may
                    // declare a new name, and a pre-0.20.0 entry is caught up.
                    let names = shared.engine.adopt_domain_names_after("the sync").await;
                    if let Value::Object(map) = &mut data {
                        map.insert("names".to_string(), names);
                    }
                    maybe_embed(shared, embed, &mut data).await;
                    (envelope_ok(data), false)
                }
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // The recorded file stamps of one named domain, or of every registered
        // file domain when none is named. Served from this daemon's own open
        // store, so a caller that needs to read the index while the daemon
        // holds the file never has to open it a second time: that is the
        // collision `crystalline doctor` used to die on.
        "file_stamps" => {
            let domain = req.get("domain").and_then(Value::as_str);
            match shared.engine.domain_file_stamps(domain).await {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // What the index still holds for domains nobody registers any more,
        // and, unless `dry_run`, the removal of those rows. The grace period
        // is never applied here: a person is asking, and the daemon's own
        // timer is the path that waits the week out. Served from this
        // daemon's own open store for the reason `file_stamps` is: it holds
        // the index file, and `crystalline doctor` must not have to stop it
        // to tidy up.
        "collect_orphaned_domains" => {
            let dry_run = req.get("dry_run").and_then(Value::as_bool).unwrap_or(true);
            match shared.engine.collect_orphaned_domains(None, dry_run).await {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // The Reflection pages a reflect run missed, which `crystalline
        // doctor` warns about: read here for the reason `file_stamps` is,
        // and through the reader, so a doctor run never waits for a write.
        "reflection_overdue" => match shared
            .engine
            .overdue_reflection_pages(&crate::ReflectionCaller::owner())
            .await
        {
            Ok(data) => (envelope_ok(data), false),
            Err(e) => (envelope_err(e.to_string()), false),
        },
        // The domain name findings `crystalline doctor` shows, and the fix
        // it runs for links spelled with a name only this machine uses.
        // Served here for the reason `file_stamps` is: this daemon holds the
        // index, and doctor must not have to stop it to ask or to fix.
        "name_report" => match shared.engine.name_report().await {
            Ok(data) => (envelope_ok(data), false),
            Err(e) => (envelope_err(e.to_string()), false),
        },
        "fix_local_spellings" => match shared.engine.fix_local_spellings().await {
            Ok(fixed) => (envelope_ok(json!({ "fixed": fixed })), false),
            Err(e) => (envelope_err(e.to_string()), false),
        },
        // The other fix `crystalline doctor --fix` runs for names: every
        // rename a MANIFEST made that nobody has answered is finished, as
        // the machine owner.
        "finish_rename_questions" => match shared.engine.finish_rename_questions().await {
            Ok(data) => (envelope_ok(data), false),
            Err(e) => (envelope_err(e.to_string()), false),
        },
        "reindex" => {
            let full = req.get("full").and_then(Value::as_bool).unwrap_or(false);
            let embed = req.get("embed").and_then(Value::as_bool).unwrap_or(false);
            match shared.engine.reindex(full).await {
                Ok(mut data) => {
                    maybe_embed(shared, embed, &mut data).await;
                    (envelope_ok(data), false)
                }
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // Virtual-domain routing bullets for `prompt system`, served from the
        // daemon's warm state so the prompt stays inside its latency budget.
        // The locked virtual domains ride along under `$read_only`: no domain
        // name passes the validator; a hand-registered $ name is left out of
        // the answer, so an older client still parses it as bullets.
        "routing_bullets" => {
            let (bullets, read_only) = shared.engine.virtual_routing().await;
            (
                envelope_ok(routing_bullets_answer(bullets, read_only)),
                false,
            )
        }
        // Scaffold a virtual domain's MANIFEST from markdown the CLI built.
        "scaffold_manifest" => {
            let domain = req.get("domain").and_then(Value::as_str).unwrap_or("");
            let markdown = req.get("markdown").and_then(Value::as_str).unwrap_or("");
            match shared
                .engine
                .scaffold_virtual_manifest(domain, markdown)
                .await
            {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // Load engram files into a virtual domain, completing them unless
        // `complete` is false (a move of Crystalline's own engrams).
        "domain_import" => {
            let domain = req.get("domain").and_then(Value::as_str).unwrap_or("");
            let path = req.get("path").and_then(Value::as_str).unwrap_or("");
            let overwrite = req
                .get("overwrite")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let dry_run = req.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
            let complete = req.get("complete").and_then(Value::as_bool).unwrap_or(true);
            match shared
                .engine
                .import_domain_with(
                    domain,
                    std::path::Path::new(path),
                    overwrite,
                    dry_run,
                    complete,
                )
                .await
            {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // Rename or merge a tag across the engrams that carry it.
        "retag" => {
            let old = req.get("old").and_then(Value::as_str).unwrap_or("");
            let new = req.get("new").and_then(Value::as_str).unwrap_or("");
            let domain = req.get("domain").and_then(Value::as_str);
            let merge = req.get("merge").and_then(Value::as_bool).unwrap_or(false);
            let dry_run = req.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
            // The merge records the fold as a tag alias unless the caller opted
            // out; an absent field defaults to recording, so existing callers
            // that never send it keep the recording behavior.
            let record_alias = !req
                .get("no_alias")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match shared
                .engine
                .retag(old, new, domain, merge, dry_run, record_alias)
                .await
            {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // Export a domain's engrams to a filesystem folder.
        "domain_export" => {
            let domain = req.get("domain").and_then(Value::as_str).unwrap_or("");
            let path = req.get("path").and_then(Value::as_str).unwrap_or("");
            let force = req.get("force").and_then(Value::as_bool).unwrap_or(false);
            let dry_run = req.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
            match shared
                .engine
                .export_domain(domain, std::path::Path::new(path), force, dry_run)
                .await
            {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // Show, set or reset a setting from the settings registry. `set` and
        // `unset` refuse on a read-only daemon (the engine method itself
        // checks) unless the configuration is kept in the database, where a
        // settings change from the operator is no knowledge write; `show` is
        // always allowed.
        "configure" => {
            let action = req.get("action").and_then(Value::as_str).unwrap_or("show");
            let outcome = match action {
                "show" => shared.engine.configure(&ConfigureAction::Show).await,
                "set" => {
                    let key = req.get("key").and_then(Value::as_str).unwrap_or("");
                    let value = req.get("value").and_then(Value::as_str).unwrap_or("");
                    shared
                        .engine
                        .configure_as_operator(&ConfigureAction::Set {
                            key: key.to_string(),
                            value: value.to_string(),
                        })
                        .await
                }
                "unset" => {
                    let key = req.get("key").and_then(Value::as_str).unwrap_or("");
                    shared
                        .engine
                        .configure_as_operator(&ConfigureAction::Unset {
                            key: key.to_string(),
                        })
                        .await
                }
                other => Err(crate::engine::EngineError::Invalid(format!(
                    "unknown configure action '{other}'; expected show, set or unset"
                ))),
            };
            match outcome {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // Connect a new domain to a GitHub repository: downloads its tracked
        // subtree, registers it in the global config and indexes it.
        // Unregister a domain, the same entry point the JSON API and the MCP
        // tool call. As the machine owner: whoever reaches this socket is on
        // the machine that holds the files.
        "domain_remove" => {
            let domain = req.get("domain").and_then(Value::as_str).unwrap_or("");
            let purge = req.get("purge").and_then(Value::as_bool).unwrap_or(false);
            // Whose unshared work this removal was told it may end. Absent is
            // an empty list, which is a removal that has confirmed nothing and
            // refuses the moment anybody else is drafting here.
            let end_drafts: Vec<String> = req
                .get("end_drafts")
                .and_then(Value::as_array)
                .map(|actors| {
                    actors
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            // A mounted domain is removed by its server (Task 15).
            // The person's yes to the server's question, bound to it.
            let confirm = req
                .get("confirm")
                .and_then(|c| serde_json::from_value(c.clone()).ok());
            // The place `--local` or `--server` picked for a name of two
            // domains: `local` is this machine's own, also a hidden one.
            let server = req.get("server").and_then(Value::as_str);
            let local = req.get("local").and_then(Value::as_bool) == Some(true)
                || server == Some(crystalline_remote::LOCAL_PLACE);
            if !local
                && let Some(routed) = crate::route::remove_mounted(
                    &shared.engine,
                    domain,
                    purge,
                    &end_drafts,
                    server,
                    confirm,
                )
                .await
            {
                return match routed {
                    Ok(data) => (envelope_ok(data), false),
                    Err(e) => (envelope_err(e.to_string()), false),
                };
            }
            let work = shared.engine.unregister_domain(
                domain,
                &crate::scope::Scope::Unrestricted,
                purge,
                &end_drafts,
            );
            let removed = if local {
                crystalline_engine::hidden_pick::reaching(domain, work).await
            } else {
                work.await
            };
            match removed {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // Whether a domain reviews changes before they land, and the per-actor
        // answer that ends its drafts on the way out - the same entry point the
        // JSON API calls. As the machine owner, for the reason the removal
        // above states.
        "domain_review" => {
            let domain = req.get("domain").and_then(Value::as_str).unwrap_or("");
            let overlay = req.get("mode").and_then(Value::as_str) == Some("overlay");
            let preview = req.get("preview").and_then(Value::as_bool).unwrap_or(false);
            // The same rule the JSON API states and the CLI bails on, so the
            // three surfaces answer one malformed request one way: folds say
            // what happens to each actor's drafts, which is a question about
            // leaving review mode.
            if folds_on_the_way_in(req) {
                return (envelope_err(FOLDS_ON_THE_WAY_IN.to_string()), false);
            }
            let confirm = if preview {
                crate::review::ReviewModeConfirm::Preview
            } else {
                crate::review::ReviewModeConfirm::Confirmed {
                    folds: req
                        .get("folds")
                        .and_then(Value::as_object)
                        .map(|map| {
                            map.iter()
                                .map(|(actor, choice)| {
                                    (
                                        actor.clone(),
                                        if choice.as_str() == Some("fold") {
                                            crate::review::FoldChoice::Fold
                                        } else {
                                            crate::review::FoldChoice::Discard
                                        },
                                    )
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                }
            };
            let mode = overlay.then_some(crystalline_core::config::ReviewMode::Overlay);
            match shared
                .engine
                .set_review_mode(domain, mode, confirm, &crate::scope::Scope::Unrestricted)
                .await
            {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // Rename a domain everywhere the caller can write, or (`local_only`)
        // on this machine alone: the same entry point the JSON API's rename
        // route calls. As the machine owner, for the reason `domain_remove`
        // and `domain_review` above state; `domain` is not in
        // `DOMAIN_REFERENCE_COMMANDS` because `Engine::rename_domain` already
        // localizes it against the name table itself, before anything else it
        // does.
        "domain_rename" => {
            let domain = req.get("domain").and_then(Value::as_str).unwrap_or("");
            let new = req.get("new").and_then(Value::as_str).unwrap_or("");
            let local_only = req
                .get("local_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match shared
                .engine
                .rename_domain(domain, new, local_only, &crate::scope::Scope::Unrestricted)
                .await
            {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        "origin_add" => {
            let repo = req.get("repo").and_then(Value::as_str).unwrap_or("");
            let domain = req.get("domain").and_then(Value::as_str);
            let path = req.get("path").and_then(Value::as_str);
            let branch = req.get("branch").and_then(Value::as_str);
            let folder = req.get("folder").and_then(Value::as_str);
            // Absent or null is "not said"; a value nobody knows is refused
            // rather than read as not said, which would be asked again.
            let readers = match req.get("readers").and_then(Value::as_str) {
                None => None,
                Some(value) => match crate::params::Readers::parse(value) {
                    Some(readers) => Some(readers),
                    None => {
                        return (
                            envelope_err(format!(
                                "readers must be shared or private, got '{value}'"
                            )),
                            false,
                        );
                    }
                },
            };
            match shared
                .engine
                .origin_add(repo, domain, path, branch, folder, readers)
                .await
            {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // The drafts a name holds, and an admin's explicit end of them: the
        // machine owner's, so not on the remote allow list.
        "account_drafts" => {
            let Some(account) = req.get("account").and_then(Value::as_str) else {
                return (
                    envelope_err("account_drafts needs an account".to_string()),
                    false,
                );
            };
            match shared.engine.account_drafts(account).await {
                Ok(drafts) => (envelope_ok(json!({ "drafts": drafts })), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        "discard_account_drafts" => {
            let Some(account) = req.get("account").and_then(Value::as_str) else {
                return (
                    envelope_err("discard_account_drafts needs an account".to_string()),
                    false,
                );
            };
            match shared
                .engine
                .discard_account_drafts(account, crate::engine::OWNER_IDENTITY_NAME)
                .await
            {
                Ok(report) => (envelope_ok(report), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // A credential the CLI just deleted from this machine's store, so this
        // daemon stops serving the deleted token out of its process cache.
        // `account` absent or null is this machine's own credential; a string
        // is one person's. Nothing is deleted here - the delete already
        // happened in the process that sent this - and nothing is refused on a
        // read-only instance, since dropping a cached secret is not a mutation
        // this instance serves.
        //
        // Except with `"delete": true`, from a CLI that cannot delete the
        // credential itself: on Postgres it is sealed in the database this
        // daemon owns. The daemon deletes it and drops its cache, and answers
        // `deleted` (whether there was one); an answer without an error means
        // no token is left.
        "forget_credential" => {
            let account = match optional_account(req, "account") {
                Ok(account) => account,
                Err(message) => return (envelope_err(message), false),
            };
            if req.get("delete").and_then(Value::as_bool) == Some(true) {
                return match shared
                    .engine
                    .delete_saved_credential(account.as_deref())
                    .await
                {
                    Ok(deleted) => (
                        envelope_ok(json!({
                            "forgotten": account.as_deref().unwrap_or("instance"),
                            "deleted": deleted,
                        })),
                        false,
                    ),
                    Err(e) => (envelope_err(e.to_string()), false),
                };
            }
            match shared
                .engine
                .forget_cached_credential_settled(account.as_deref())
                .await
            {
                Ok(()) => (
                    envelope_ok(json!({
                        "forgotten": account.as_deref().unwrap_or("instance"),
                    })),
                    false,
                ),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // This daemon's GitHub App, as it runs it: read only, with GitHub
        // asked for the slug and the installations. No secret is in it.
        "github_app_status" => (
            envelope_ok(json!(shared.engine.github_app_status().await)),
            false,
        ),
        // What decides access to one domain on this daemon: whether its
        // GitHub App does, and the `_READERS` variable that sets the
        // domain's readers when its environment defines the domain. The
        // CLI's `domain visibility` and `domain members` ask this rather
        // than read their own environment, which a daemon started by a
        // service manager does not share.
        "github_governs" => {
            let domain = req.get("domain").and_then(Value::as_str).unwrap_or("");
            (
                envelope_ok(json!({
                    "domain": domain,
                    "governed": shared.engine.github_app_decides_access(domain).await,
                    "env_readers_var": shared.engine.env_readers_var(domain),
                })),
                false,
            )
        }
        // The CLI just saved or removed the App in this machine's store, so
        // this daemon drops the App it holds and looks for it again on the
        // next origin operation. Nothing is sent but the notice: the
        // credentials never travel over the socket.
        "github_app_changed" => {
            shared.engine.reset_github_app();
            (envelope_ok(json!({ "reset": true })), false)
        }
        // Pull one origin-connected domain (or every one) up to date.
        "origin_update" => {
            let domain = req.get("domain").and_then(Value::as_str);
            match shared
                .engine
                .origin_update(domain, &crate::scope::Scope::Unrestricted)
                .await
            {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // Report where one origin-connected domain (or every one) stands
        // relative to its origin, plus this machine's GitHub connection.
        "origin_status" => {
            let domain = req.get("domain").and_then(Value::as_str);
            // Absent reads as false: a client from before detail existed asks
            // for the counts it already knew how to render.
            let detail = req.get("detail").and_then(Value::as_bool).unwrap_or(false);
            // And the same for `diff`, which is newer still: absent reads as
            // false, so a client from before both sides were readable asks for
            // exactly what it always asked for.
            let diff = req.get("diff").and_then(Value::as_bool).unwrap_or(false);
            match shared
                .engine
                .origin_status(domain, detail, diff, &crate::scope::Scope::Unrestricted)
                .await
            {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // Propose one domain's local changes as a pull request against its
        // origin. The control socket is the machine owner's own channel - a
        // CLI process that already holds this machine's state directory - so
        // it acts as `ShareActor::Owner`, here and in the two write verbs
        // below. That is the final answer for this transport, not a
        // placeholder waiting for a session.
        "origin_share" => {
            let share = match share_request(req) {
                Ok(share) => share,
                Err(message) => return (envelope_err(message), false),
            };
            // As a job that this connection waits for: a CLI that is
            // stopped meanwhile drops the wait, not the share.
            match shared
                .engine
                .run_share(
                    share.domain,
                    crate::engine::ShareRequest {
                        title: share.title.map(str::to_string),
                        description: share.description.map(str::to_string),
                        proposal: share.proposal,
                        files: share.files,
                        as_proposal: share.as_proposal,
                    },
                    ShareActor::Owner,
                    None,
                )
                .await
            {
                Ok(crate::engine::ShareRun::Finished(data)) => (envelope_ok(data), false),
                Ok(crate::engine::ShareRun::Running(job)) => (envelope_ok(job.view()), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // Withdraw a share proposal for one domain: close it on the forge,
        // optionally restore the shared files, record it withdrawn.
        "origin_withdraw" => {
            let domain = req.get("domain").and_then(Value::as_str).unwrap_or("");
            let proposal = match optional_number(req, "proposal") {
                Ok(proposal) => proposal,
                Err(message) => return (envelope_err(message), false),
            };
            let revert = req.get("revert").and_then(Value::as_bool).unwrap_or(false);
            match shared
                .engine
                .origin_withdraw(domain, proposal, revert, ShareActor::Owner)
                .await
            {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // Who may read a domain changed in the accounts store from another
        // process (the CLI's `domain visibility`, `domain members`, `domain
        // transfer`): look for Reflection pages that now cite a domain fewer
        // people may read and schedule their backup, so they drop off the
        // backup branch at once instead of at the next recount.
        "readers_changed" => {
            let marked = shared.engine.schedule_too_wide_backups().await;
            (envelope_ok(json!({ "marked": marked })), false)
        }
        // A not-fresh mark, as the machine owner: the CLI's verb, never a
        // run's.
        crate::automation_ctl::MARK_STALE_COMMAND => (
            crate::automation_ctl::mark_stale(
                &shared.engine,
                req,
                &crate::scope::ReflectionCaller::owner(),
            )
            .await,
            false,
        ),
        // The end of a waiting Reflection restore, as the machine owner.
        crate::automation_ctl::SKIP_RESTORE_COMMAND => (
            crate::automation_ctl::skip_restore(&shared.engine, req).await,
            false,
        ),
        // The runner's verbs for the reflect and evolve loops, as the machine
        // owner: no account, so a share falls back to the changed files.
        // The reflect loop's due check asks the connected servers here, so
        // a change in a connected domain a personal domain covers makes a
        // run due; the lease and the run record ask the same way.
        automation if crate::automation_ctl::AUTOMATION_COMMANDS.contains(&automation) => (
            crate::engine::asking_mounts(crate::automation_ctl::answer(
                &shared.engine,
                automation,
                req,
                &crate::scope::Scope::Unrestricted,
            ))
            .await,
            false,
        ),
        // The offline change list of one domain, optionally with both sides
        // of every entry inlined (the CLI's diff), optionally narrowed to one
        // path. Never pulls.
        "origin_changes" => {
            let domain = req.get("domain").and_then(Value::as_str).unwrap_or("");
            let path = req.get("path").and_then(Value::as_str);
            let sides = req.get("sides").and_then(Value::as_bool).unwrap_or(false);
            match origin_changes_inline(&shared.engine, domain, path, sides, &ShareActor::Owner)
                .await
            {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // Put named paths back the way the team has them; the machine owner
        // discards, as the machine owner shares.
        "origin_discard" => {
            let domain = req.get("domain").and_then(Value::as_str).unwrap_or("");
            let targets: Vec<DiscardTarget> = match req.get("targets").and_then(Value::as_array) {
                Some(items) => items
                    .iter()
                    .filter_map(|t| {
                        let path = t.get("path").and_then(Value::as_str)?.to_string();
                        let sha256 = t.get("sha").and_then(Value::as_str).map(str::to_string);
                        Some(DiscardTarget { path, sha256 })
                    })
                    .collect(),
                None => {
                    return (
                        envelope_err(
                            "invalid targets: expected an array of { path, sha }".to_string(),
                        ),
                        false,
                    );
                }
            };
            match shared
                .engine
                .discard_local_changes(domain, &targets, &ShareActor::Owner)
                .await
            {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // Resolve one recorded conflict for one domain. `content_b64` (a
        // caller-supplied merge) travels base64-encoded since the envelope
        // is JSON text and the resolved content may be binary.
        "origin_resolve" => {
            let domain = req.get("domain").and_then(Value::as_str).unwrap_or("");
            let path = req.get("path").and_then(Value::as_str).unwrap_or("");
            let keep = req.get("keep").and_then(Value::as_str);
            let content = match req.get("content_b64").and_then(Value::as_str) {
                Some(b64) => match BASE64.decode(b64) {
                    Ok(bytes) => Some(bytes),
                    Err(e) => return (envelope_err(format!("invalid content_b64: {e}")), false),
                },
                None => None,
            };
            let expected = req.get("expected_upstream_sha256").and_then(Value::as_str);
            match shared
                .engine
                .origin_resolve_expecting(
                    domain,
                    path,
                    keep,
                    content.as_deref(),
                    expected,
                    ShareActor::Owner,
                )
                .await
            {
                Ok(data) => (envelope_ok(data), false),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // Apply, inspect or record a decision for domain-declared artifact
        // provisioning. `status` is always allowed; `allow`, `deny`, `take`,
        // `skip` and `apply` refuse on a read-only daemon (the engine checks)
        // unless the configuration is kept in the database, as for
        // `configure`.
        "provision" => {
            let action_str = req
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("status");
            let domain = req
                .get("domain")
                .and_then(Value::as_str)
                .map(str::to_string);
            // The artifact keys `take` and `skip` name; absent means none.
            let artifacts: Result<Vec<String>, String> = match req.get("artifacts") {
                None | Some(Value::Null) => Ok(Vec::new()),
                Some(Value::Array(items)) => items
                    .iter()
                    .map(|item| {
                        item.as_str().map(str::to_string).ok_or_else(|| {
                            "provision artifacts must be a list of strings".to_string()
                        })
                    })
                    .collect(),
                Some(_) => Err("provision artifacts must be a list of strings".to_string()),
            };
            let action = artifacts.and_then(|artifacts| match action_str {
                "status" => Ok(crate::engine::ProvisionAction::Status),
                "allow" => domain
                    .map(|domain| crate::engine::ProvisionAction::Allow { domain })
                    .ok_or_else(|| "provision allow requires a domain".to_string()),
                "deny" => domain
                    .map(|domain| crate::engine::ProvisionAction::Deny { domain })
                    .ok_or_else(|| "provision deny requires a domain".to_string()),
                "take" => domain
                    .map(|domain| crate::engine::ProvisionAction::Take { domain, artifacts })
                    .ok_or_else(|| "provision take requires a domain".to_string()),
                "skip" => domain
                    .map(|domain| crate::engine::ProvisionAction::Skip { domain, artifacts })
                    .ok_or_else(|| "provision skip requires a domain".to_string()),
                "apply" => Ok(crate::engine::ProvisionAction::Apply),
                other => Err(format!(
                    "unknown provision action '{other}'; expected status, allow, deny, take, skip or apply"
                )),
            });
            // A decision on a mounted domain goes to its server, which keeps
            // it on the connected account (0.39.0).
            if let Ok(action) = &action
                && let Some((domain, _, artifacts)) = action.decision()
            {
                let args = json!({
                    "action": action_str,
                    "domain": domain,
                    "artifacts": artifacts,
                });
                let agent = crystalline_remote::ForwardedAgent::default();
                if let Some(routed) =
                    crate::route::provision_mounted(&shared.engine, &args, &agent).await
                {
                    return match routed {
                        Ok(data) => (envelope_ok(data), false),
                        Err(e) => (envelope_err(e.to_string()), false),
                    };
                }
            }
            // An apply fetches the connected domains' bundles first; a source
            // that cannot be reached keeps its cache and is named.
            let fetch_notes = if matches!(action, Ok(crate::engine::ProvisionAction::Apply)) {
                crate::route::refresh_connected_bundles(&shared.engine).await
            } else {
                Vec::new()
            };
            match action {
                Ok(action) => match shared
                    .engine
                    .provision_as_operator(&action, &crate::scope::Scope::Unrestricted)
                    .await
                {
                    Ok(mut data) if matches!(action, crate::engine::ProvisionAction::Apply) => {
                        let notes = fetch_notes;
                        if !notes.is_empty()
                            && let Some(object) = data.as_object_mut()
                        {
                            let notices = object.entry("notices").or_insert_with(|| json!([]));
                            if let Some(list) = notices.as_array_mut() {
                                list.extend(notes.into_iter().map(Value::String));
                            }
                        }
                        (envelope_ok(data), false)
                    }
                    Ok(data) if matches!(action, crate::engine::ProvisionAction::Status) => {
                        let agent = crystalline_remote::ForwardedAgent::default();
                        let data = crate::route::provision_status_with_sources(
                            &shared.engine,
                            data,
                            &agent,
                        )
                        .await;
                        (envelope_ok(data), false)
                    }
                    Ok(data) => (envelope_ok(data), false),
                    Err(e) => (envelope_err(e.to_string()), false),
                },
                Err(msg) => (envelope_err(msg), false),
            }
        }
        "shutdown" => (envelope_ok(json!({ "stopping": true })), true),
        // The Stop hook's stamps in this machine's maintenance state, for a
        // hook inside Claude Desktop's app package: the file is the daemon's
        // and a packaged write would create a private copy that shadows it.
        "maintenance_stamp" => {
            let at = req
                .get("at")
                .and_then(Value::as_str)
                .and_then(crystalline_core::time::parse_rfc3339)
                .map(|t| t.stamp())
                .unwrap_or_else(crystalline_core::time::now);
            match req.get("stamp").and_then(Value::as_str).unwrap_or("") {
                "first_seen" => crate::maintenance::record_first_seen(at),
                "nudge" => crate::maintenance::record_nudge(at),
                "reflect_nudge" => crate::maintenance::record_reflect_nudge(at),
                other => {
                    return (
                        envelope_err(format!(
                            "unknown maintenance stamp '{other}'; expected first_seen, nudge or reflect_nudge"
                        )),
                        false,
                    );
                }
            }
            (envelope_ok(json!({ "stamped": true })), false)
        }
        // The Claude Desktop extension update for a bridge inside Claude
        // Desktop's app package, which may not write the build or the record
        // under AppData itself (`desktop_update`). Answers at once; the offer
        // runs on a thread of its own.
        crate::desktop_update::DESKTOP_OFFER_COMMAND => {
            match crate::desktop_update::answer_ctl(req) {
                Ok(data) => (envelope_ok(data), false),
                Err(msg) => (envelope_err(msg), false),
            }
        }
        // The configuration `prompt system` builds its routing block from,
        // for a CLI inside Claude Desktop's app package: its own read of the
        // config file can open the package's private copy (issue 153). Asked
        // outside a package too, because `config.yaml` alone says neither what
        // a database holds nor that this daemon keeps its settings in one
        // (`in_database`).
        "routing_config" => {
            let (config, env_domains) = shared.engine.routing_config();
            match serde_json::to_value(&config) {
                Ok(config) => (
                    envelope_ok(json!({
                        "config": config,
                        "env_domains": env_domains,
                        "in_database": shared.engine.config_in_document(),
                    })),
                    false,
                ),
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // Every domain skill of this server with whether the machine's
        // decision serves it, for the new-skill notice `prompt system`
        // prints at session start. Reads no skill file but `SKILL.md`; a
        // selected skill engram's files are opened, not read. A domain that
        // cannot be listed is left out with a warning, not an error.
        "skill_sightings" => match shared.engine.skill_sightings().await {
            Ok(sightings) => (envelope_ok(json!({ "sightings": sightings })), false),
            Err(e) => (envelope_err(e.to_string()), false),
        },
        // The machine's skill engrams, to be copied as files for a harness
        // that reads skills from disk (`Engine::served_skill_files`): every
        // file's digest, and its bytes (base64) only for the skills
        // `with_bytes` names as `[domain, name]` pairs.
        "served_skills" => {
            let with_bytes: Vec<(String, String)> = req
                .get("with_bytes")
                .and_then(Value::as_array)
                .map(|pairs| {
                    pairs
                        .iter()
                        .filter_map(|pair| {
                            let pair = pair.as_array()?;
                            Some((
                                pair.first()?.as_str()?.to_string(),
                                pair.get(1)?.as_str()?.to_string(),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
            match shared.engine.served_skill_files(&with_bytes).await {
                Ok(skills) => {
                    let skills: Vec<Value> = skills.iter().map(served_skill_json).collect();
                    (envelope_ok(json!({ "skills": skills })), false)
                }
                Err(e) => (envelope_err(e.to_string()), false),
            }
        }
        // Register a local file domain or a virtual domain the way `domain
        // add` does on the CLI's own side, for a CLI that may not write the
        // config itself: one inside Claude Desktop's app package, where a
        // new file under AppData lands in the package's private copy. The
        // same code and rules (a MANIFEST is required, nothing is
        // scaffolded); the CLI sends an absolute path and syncs afterwards.
        "domain_register" => {
            if shared.engine.read_only() {
                return (
                    envelope_err(crate::engine::EngineError::ReadOnly.to_string()),
                    false,
                );
            }
            let kind = req.get("kind").and_then(Value::as_str).unwrap_or("file");
            let name = req.get("name").and_then(Value::as_str);
            let path = req
                .get("path")
                .and_then(Value::as_str)
                .map(std::path::PathBuf::from);
            // The daemon works in a folder of its own, so a relative path
            // would name another place here than where the client stood.
            if let Some(relative) = path.as_ref().filter(|p| p.is_relative()) {
                return (
                    envelope_err(format!(
                        "domain_register needs an absolute folder, and {} is relative",
                        relative.display()
                    )),
                    false,
                );
            }
            let _admin = shared.engine.domain_admin().await;
            let config = shared
                .engine
                .config_override()
                .map(std::path::Path::to_path_buf);
            let kept = shared.engine.kept_folder();
            let state = shared.engine.state_folder();
            let unknown = |other: &str| {
                anyhow::anyhow!("unknown domain_register kind '{other}'; expected file or virtual")
            };
            let no_name = || {
                anyhow::anyhow!(
                    "`domain add --virtual` needs a name; there is no folder to derive one from"
                )
            };
            // On Postgres this engine holds the configuration document and is
            // its only writer: the registration runs over it, under its lock.
            let in_document = shared
                .engine
                .register_in_document(|loaded, save| match kind {
                    "file" => crystalline_engine::registration::register_file_domain_saving(
                        loaded,
                        name,
                        path.as_deref(),
                        kept.as_deref(),
                        state.as_deref(),
                        save,
                    ),
                    "virtual" => match name {
                        Some(name) => {
                            crystalline_engine::registration::register_virtual_domain_saving(
                                loaded,
                                name,
                                kept.as_deref(),
                                state.as_deref(),
                                save,
                            )
                        }
                        None => Err(no_name()),
                    },
                    other => Err(unknown(other)),
                });
            let registered = match in_document {
                Some(registered) => registered,
                None => match kind {
                    "file" => crystalline_engine::registration::register_file_domain(
                        name,
                        path.as_deref(),
                        config.as_deref(),
                        kept.as_deref(),
                        state.as_deref(),
                    ),
                    "virtual" => match name {
                        Some(name) => crystalline_engine::registration::register_virtual_domain(
                            name,
                            config.as_deref(),
                            kept.as_deref(),
                            state.as_deref(),
                        ),
                        None => Err(no_name()),
                    },
                    other => Err(unknown(other)),
                },
            };
            match registered {
                Ok(done) => {
                    if !done.adopted {
                        shared.engine.discover_registered_domain(&done.name);
                        // The sources look at config.yaml's stamp for a new
                        // registration, and a document one never moves it.
                        if shared.engine.config_in_document() {
                            shared.engine.sync_sources_local();
                        }
                    }
                    match serde_json::to_value(&done) {
                        Ok(data) => (envelope_ok(data), false),
                        Err(e) => (envelope_err(e.to_string()), false),
                    }
                }
                Err(e) => (envelope_err(format!("{e:#}")), false),
            }
        }
        // Best-effort: `domain remove` calls this so a live daemon stops
        // watching the removed path right away instead of on its next
        // restart. Index rows are never touched here, only the watcher and
        // the engine's registrations in memory.
        "forget_domain" => {
            let domain = req.get("domain").and_then(Value::as_str).unwrap_or("");
            shared.engine.forget_domain_removed_elsewhere(domain);
            (envelope_ok(json!({ "forgotten": domain })), false)
        }
        other => (
            envelope_err(format!(
                "unknown ctl command '{other}'; expected status, sessions, holder, tool, sync, reindex, \
                 routing_bullets, scaffold_manifest, domain_import, domain_export, \
                 domain_remove, domain_review, domain_rename, retag, collect_orphaned_domains, \
                 reflection_overdue, name_report, fix_local_spellings, finish_rename_questions, configure, \
                 origin_add, origin_update, \
                 origin_status, origin_share, origin_withdraw, origin_changes, origin_discard, \
                 origin_resolve, provision, domain_register, routing_config, skill_sightings, \
                 served_skills, maintenance_stamp, \
                 desktop_offer, forget_domain, update_facts or shutdown"
            )),
            false,
        ),
    }
}

/// One skill engram as the `served_skills` command sends it: its prefix,
/// name, description, domain, permalink and version, and each file's path,
/// digest and bytes (base64).
pub fn served_skill_json(skill: &crystalline_core::served_skill::ServedSkill) -> Value {
    use crystalline_core::served_skill::SkillOrigin;
    let (domain, permalink, version) = match &skill.origin {
        SkillOrigin::Engram {
            domain,
            permalink,
            version,
        } => (domain.as_str(), permalink.as_str(), version.as_str()),
        SkillOrigin::Folder { domain } => (domain.as_str(), "", ""),
        SkillOrigin::BuiltIn => ("", "", ""),
    };
    let files: Vec<Value> = skill
        .files
        .iter()
        .map(|f| json!({ "path": f.path, "sha256": f.sha256, "bytes": BASE64.encode(&f.bytes) }))
        .collect();
    json!({
        "prefix": skill.prefix,
        "name": skill.name,
        "description": skill.description,
        "domain": domain,
        "permalink": permalink,
        "version": version,
        "files": files,
    })
}

/// A skill engram back from [`served_skill_json`], `None` when the value
/// does not read as one.
pub fn served_skill_from_json(
    value: &Value,
) -> Option<crystalline_core::served_skill::ServedSkill> {
    use crystalline_core::served_skill::{ServedSkill, SkillFile, SkillOrigin};
    let text = |key: &str| value.get(key)?.as_str().map(str::to_string);
    let files = value
        .get("files")?
        .as_array()?
        .iter()
        .map(|f| {
            Some(SkillFile {
                path: f.get("path")?.as_str()?.to_string(),
                bytes: BASE64.decode(f.get("bytes")?.as_str()?).ok()?,
                sha256: f.get("sha256").and_then(Value::as_str).map(str::to_string),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(ServedSkill {
        prefix: text("prefix")?,
        name: text("name")?,
        description: text("description").unwrap_or_default(),
        origin: SkillOrigin::Engram {
            domain: text("domain")?,
            permalink: text("permalink").unwrap_or_default(),
            version: text("version").unwrap_or_default(),
        },
        files,
    })
}

/// The change list of `domain` as the CLI reads it: `Engine::local_changes`,
/// narrowed to `path` when one is named (a path not among the changes is
/// the engine's own not-found), and with `Engine::local_change`'s two texts
/// inlined per entry when `sides` is asked for. Uncapped: this is the CLI's
/// surface, and a pager is where a megabyte of prose belongs.
///
/// The inlined form is read through `Engine::local_changes_detailed` rather
/// than asked for per path, so the whole answer costs one detection walk
/// however many files differ.
pub(crate) async fn origin_changes_inline(
    engine: &Engine,
    domain: &str,
    path: Option<&str>,
    sides: bool,
    actor: &ShareActor,
) -> crate::engine::Result<Value> {
    if let Some(path) = path {
        let mut listed = engine.local_changes(domain, actor).await?;
        // Resolved through the detail, which is what refuses an unknown path
        // by name; the list is then exactly that one entry.
        let one = engine.local_change(domain, path, actor, None).await?;
        listed["changes"] = json!([one]);
        // Her draft conflict at this path, with the team side's digest, so
        // the resolve line can name the text she compared against, and the
        // resolve is refused if that text moves first.
        if let Some(conflict) = engine.draft_conflict_at(domain, actor, path).await? {
            listed["draft_conflict"] = conflict;
        }
        return Ok(listed);
    }
    if sides {
        return engine.local_changes_detailed(domain, actor).await;
    }
    engine.local_changes(domain, actor).await
}

/// Run a background-equivalent embed pass and record the count on the response.
async fn maybe_embed(shared: &Arc<Shared>, embed: bool, data: &mut Value) {
    embed_onto_response(&shared.engine, embed, data).await;
}

/// The body of [`maybe_embed`], against the engine alone so it can be tested
/// without a daemon around it.
///
/// One pass walks the backlog at a time, so a `--embed` that arrives while the
/// daemon is already embedding is folded into the running pass rather than
/// starting a second one. That is reported as `embed_scheduled`, never as
/// `embedded_chunks: 0`: the zero would tell a person on a large first index -
/// exactly the case `--embed` is passed for - that nothing was embedded, when
/// the running pass is in fact covering their request.
async fn embed_onto_response(engine: &Engine, embed: bool, data: &mut Value) {
    if !embed {
        return;
    }
    let outcome = engine.embed_pending_outcome().await;
    let Value::Object(map) = data else {
        return;
    };
    match outcome {
        Ok(EmbedOutcome::Embedded { chunks, pruned }) => {
            map.insert("embedded_chunks".to_string(), json!(chunks));
            // Only when there was something to clear, so a report from an
            // install that never changed model stays byte-identical.
            if pruned > 0 {
                map.insert("pruned_stale_embeddings".to_string(), json!(pruned));
            }
        }
        Ok(EmbedOutcome::AlreadyRunning) => {
            map.insert("embed_scheduled".to_string(), json!(true));
        }
        Ok(EmbedOutcome::Paused {
            chunks,
            retry_in,
            kind,
        }) => {
            map.insert("embedded_chunks".to_string(), json!(chunks));
            map.insert(
                "embed_paused".to_string(),
                json!({ "kind": kind.as_str(), "retry_in_secs": retry_in.as_secs() }),
            );
        }
        Err(e) => {
            map.insert("embed_error".to_string(), json!(e.to_string()));
        }
    }
}

/// An `origin_share` request as the daemon reads it.
#[derive(Debug, PartialEq)]
struct ShareRequest<'a> {
    domain: &'a str,
    title: Option<&'a str>,
    description: Option<&'a str>,
    proposal: Option<u64>,
    files: Option<Vec<String>>,
    as_proposal: Option<bool>,
}

/// Reads an `origin_share` request, the one `client::origin_share_request`
/// builds. `as_proposal` must be a boolean when it is there at all: a value of
/// another type is refused rather than read as absent, which would let the
/// share commit directly.
fn share_request(req: &Value) -> Result<ShareRequest<'_>, String> {
    let as_proposal = match req.get("as_proposal") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(other) => return Err(format!("as_proposal must be true or false, not {other}")),
    };
    Ok(ShareRequest {
        domain: req.get("domain").and_then(Value::as_str).unwrap_or(""),
        title: req.get("title").and_then(Value::as_str),
        description: req.get("description").and_then(Value::as_str),
        proposal: optional_number(req, "proposal")?,
        files: optional_string_list(req, "files")?,
        as_proposal,
    })
}

/// An optional proposal number from the envelope: absent or null is `None`,
/// a whole non-negative number is that number, and anything else is a
/// refusal naming the key.
///
/// Deliberately not `and_then(Value::as_u64)`, which reads a negative, a
/// fraction or a string as absence. For `origin_share` that silent downgrade
/// would turn "amend layer #6" into "stack a new layer", which opens a
/// proposal the caller never asked for; for `origin_withdraw` it turns
/// "withdraw layer #6" into "withdraw the top layer", which closes a proposal
/// the caller never named. A refusal the caller can read is the only safe
/// answer to a value we cannot interpret.
fn optional_number(req: &Value, key: &str) -> Result<Option<u64>, String> {
    match req.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("invalid {key}: expected a proposal number, got {value}")),
    }
}

/// The account a credential verb addresses: absent or null is this machine's
/// own credential, a string is one person's.
///
/// A value that is neither refuses. The absent case means "the machine's", so
/// a number or an object read leniently would not merely be ignored - it would
/// forget a different credential from the one the caller named, and answer ok.
fn optional_account(req: &Value, key: &str) -> Result<Option<String>, String> {
    match req.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(name)) => Ok(Some(name.clone())),
        Some(other) => Err(format!(
            "invalid {key}: expected an account name, got {other}"
        )),
    }
}

/// The file selection a share carries, when the caller named one.
///
/// Absent and an empty array are different answers, so an absent key stays
/// `None` - the whole delta - rather than becoming a selection of nothing.
///
/// An element that is not a string refuses the whole request instead of being
/// dropped. Dropping it would share a DIFFERENT set of files from the one that
/// was asked for and report success for it, which is the one outcome a
/// selection exists to prevent; and the drop is invisible, because the layer
/// below only ever sees the paths that survived. A path that IS a string and
/// names nothing is a separate matter, and already answered there: the share
/// refuses it by name.
fn optional_string_list(req: &Value, key: &str) -> Result<Option<Vec<String>>, String> {
    match req.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str().map(str::to_string).ok_or_else(|| {
                    format!("invalid {key}: expected an array of paths, got {item} in it")
                })
            })
            .collect::<Result<Vec<String>, String>>()
            .map(Some),
        Some(value) => Err(format!(
            "invalid {key}: expected an array of paths, got {value}"
        )),
    }
}

/// What every surface says to fold answers sent on the way IN to review mode.
/// One string rather than three copies: the sentence a client reads must be
/// the same sentence wherever it meets the rule.
const FOLDS_ON_THE_WAY_IN: &str = "folds say what happens to each actor's private drafts, which is a question about LEAVING \
     review mode: a domain on its way in has none yet. Send mode 'overlay' on its own";

/// Whether a `domain_review` request carries fold answers on the way IN.
///
/// Any `folds` MAP, not only a non-empty one, exactly as the JSON API reads it
/// (`rest::domains_admin::set_review_mode`): the rule a client learns is
/// "folds are a question about leaving", and an empty map waved through here
/// would make it "folds with something in them are" on this socket and the
/// other rule everywhere else. An explicit null is not a map and is the absent
/// key.
fn folds_on_the_way_in(req: &Value) -> bool {
    req.get("mode").and_then(Value::as_str) == Some("overlay")
        && req.get("folds").is_some_and(Value::is_object)
}

/// The commands whose `domain` names a domain that already exists, so any of
/// its names will do. `origin_add` is not one: the name it carries is the one
/// a new registration takes, and mapping it through the table would let a new
/// domain collide with the one an alias already points at. Nor is
/// `forget_domain`: it names a domain that was just removed, and mapping that
/// name could only land on a different, live domain.
const DOMAIN_REFERENCE_COMMANDS: [&str; 25] = [
    "sync",
    "file_stamps",
    "scaffold_manifest",
    "domain_import",
    "retag",
    "domain_export",
    "domain_remove",
    "domain_review",
    "origin_update",
    "origin_status",
    "origin_share",
    "origin_withdraw",
    "origin_changes",
    "origin_discard",
    "origin_resolve",
    "provision",
    "automation_prompt",
    "automation_lease_take",
    "automation_lease_renew",
    "automation_lease_release",
    "automation_run_record",
    "automation_share",
    "automation_runs",
    "reflect_mark_stale",
    "reflect_restore_skip",
];

/// `req` with its `domain` spelled as the local name, when it is a command
/// that names an existing domain and names it by its canonical name or an
/// alias; `None` when there is nothing to change. The control socket is the
/// machine owner's, so every domain is visible to it.
async fn localized_request(req: &Value, engine: &Engine) -> Option<Value> {
    let cmd = req.get("cmd").and_then(Value::as_str)?;
    if !DOMAIN_REFERENCE_COMMANDS.contains(&cmd) {
        return None;
    }
    let typed = req.get("domain").and_then(Value::as_str)?;
    let local = engine
        .localize_visible(typed, &std::collections::HashSet::new())
        .await;
    if local == typed {
        return None;
    }
    let mut req = req.clone();
    req["domain"] = Value::String(local);
    Some(req)
}

/// The `holder` answer of the daemon `pid`: the record it published plus its
/// state folder and config file, all from memory. Shared with the standby's
/// responder, which answers the same question before any store is open.
pub(crate) fn holder_data(pid: u32) -> Value {
    let mut data = match crate::instance::published_record() {
        Some(record) => serde_json::to_value(record).unwrap_or_else(|_| json!({})),
        None => json!({
            "pid": pid,
            "version": crystalline_core::VERSION,
            "mcp_line_options": true,
        }),
    };
    // A record published without a serve intent (the `hold-lock`
    // test command) carries no `runs_in`; read it now instead.
    if data.get("runs_in").is_none_or(Value::is_null) {
        data["runs_in"] = json!(crate::runs_in::RunsIn::here());
    }
    data["state_dir"] = json!(
        crystalline_core::config::state_dir()
            .ok()
            .map(|dir| dir.display().to_string())
    );
    // The config file it loaded, spelled the way a client spells its
    // own, so `status` and `doctor` can compare the two.
    data["config_path"] = json!(crate::instance::holder_config_path());
    // The id of the key its sealed vault uses, null without one: a CLI that
    // seals beside this daemon compares its own (spec section D). An id,
    // never the key.
    data["secret_key_id"] = json!(crystalline_remote::vault::installed_key_id());
    data
}

pub(crate) fn envelope_ok(data: Value) -> Value {
    json!({ "v": CTL_VERSION, "ok": true, "data": data })
}

pub(crate) fn envelope_err(message: impl Into<String>) -> Value {
    json!({ "v": CTL_VERSION, "ok": false, "error": message.into() })
}

/// [`envelope_err`] with the `kind` of the error, which a connected machine
/// reads to tell an argument error from a refusal. A server older than
/// 0.27.0 sends none.
pub(crate) fn envelope_err_kind(message: impl Into<String>, kind: &str) -> Value {
    let mut envelope = envelope_err(message);
    envelope["kind"] = Value::String(kind.to_string());
    envelope
}

/// Refresh every source's routing within `refresh_deadline` in the
/// background (single flight: a refresh already running is joined, never
/// started again), and wait for it at most `wait`. Answers the sources whose
/// copy is not known to be current: the ones the refresh did not get to ask
/// (this process was still setting up its network connection), and, when
/// the wait ran out first, every source the refresh has not confirmed yet.
/// Those are served from their caches with a line saying they could not be
/// checked; none of them is marked as failed for it.
async fn refresh_within(
    sources: &std::sync::Arc<crystalline_remote::SourceSet>,
    refresh_deadline: std::time::Duration,
    wait: std::time::Duration,
) -> std::collections::BTreeSet<String> {
    let running = sources.refresh_in_background(refresh_deadline);
    let mut outcome = running.outcome.clone();
    let done = tokio::time::timeout(wait, outcome.wait_for(Option::is_some)).await;
    if let Ok(Ok(unasked)) = done
        && let Some(unasked) = unasked.as_ref()
    {
        return unasked.clone();
    }
    // Still running (or its task ended without an outcome): a source whose
    // cache was not written since the refresh began has not answered yet.
    sources
        .records()
        .into_iter()
        .filter(|record| {
            crystalline_remote::read_cached(
                &record.host_dir(sources.remote_dir()),
                crystalline_remote::ROUTING_FILE,
                &record.account,
            )
            .is_none_or(|cached| {
                cached.fetched_at < running.started && cached.last_failure.is_none()
            })
        })
        .map(|record| record.name)
        .collect()
}

/// The `routing_bullets` answer: each virtual domain's bullets under its
/// name, and the read-only names under `$read_only`. A name that starts with
/// `$` (only a hand-registered one can) is left out of both.
fn routing_bullets_answer(
    bullets: std::collections::BTreeMap<String, Vec<String>>,
    read_only: std::collections::BTreeSet<String>,
) -> Value {
    let mut answer: serde_json::Map<String, Value> = bullets
        .into_iter()
        .filter(|(name, _)| !name.starts_with('$'))
        .map(|(name, lines)| (name, json!(lines)))
        .collect();
    let read_only: Vec<String> = read_only
        .into_iter()
        .filter(|name| !name.starts_with('$'))
        .collect();
    answer.insert(
        crate::client::ROUTING_READ_ONLY_KEY.to_string(),
        json!(read_only),
    );
    Value::Object(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hand-registered virtual domain whose name starts with `$` is left out
    /// of the `routing_bullets` answer, as bullets and as a read-only name, so
    /// it can never collide with the `$read_only` key.
    #[test]
    fn the_routing_bullets_answer_leaves_out_a_dollar_name() {
        let bullets = std::collections::BTreeMap::from([
            ("notes".to_string(), vec!["- notes".to_string()]),
            ("$read_only".to_string(), vec!["- shadow".to_string()]),
            ("$odd".to_string(), vec!["- odd".to_string()]),
        ]);
        let read_only = std::collections::BTreeSet::from(["notes".to_string(), "$odd".to_string()]);
        assert_eq!(
            routing_bullets_answer(bullets, read_only),
            json!({ "notes": ["- notes"], "$read_only": ["notes"] })
        );
    }

    /// What `crystalline origin share kb --proposal` sends over the control
    /// socket is what the daemon reads: `as_proposal` crosses as given, so the
    /// share opens a proposal instead of committing directly, and `--direct`
    /// and no flag cross too.
    #[test]
    fn origin_share_carries_as_proposal_across_the_control_socket() {
        let files = vec!["notes/a.md".to_string()];
        for as_proposal in [Some(true), Some(false), None] {
            let sent = crate::client::origin_share_request(
                "kb",
                Some("Title"),
                None,
                None,
                Some(&files),
                as_proposal,
            );
            // Through the wire form, as the socket carries it.
            let line = serde_json::to_string(&sent).unwrap();
            let received: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(
                share_request(&received),
                Ok(ShareRequest {
                    domain: "kb",
                    title: Some("Title"),
                    description: None,
                    proposal: None,
                    files: Some(files.clone()),
                    as_proposal,
                }),
                "{line}"
            );
        }
        let wrong = json!({ "cmd": "origin_share", "domain": "kb", "as_proposal": "true" });
        assert_eq!(
            share_request(&wrong),
            Err("as_proposal must be true or false, not \"true\"".to_string())
        );
    }

    /// `holder` answers from memory: who this daemon is, while something
    /// else holds the store for the whole call.
    #[tokio::test]
    async fn holder_answers_who_this_daemon_is_without_the_store() {
        let store = crystalline_index::TursoStore::open_in_memory()
            .await
            .unwrap();
        let engine = Arc::new(Engine::new(
            Arc::new(crystalline_index::StoreLock::new(store)),
            crystalline_core::config::GlobalConfig::default(),
            None,
            None,
        ));
        let shared = Arc::new(Shared::for_test(engine.clone()));
        // The store is held for the whole call: `holder` must not need it.
        let store = engine.store();
        let _held = store.lock().await;
        let (reply, shutdown) = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            handle(&json!({ "v": 1, "cmd": "holder" }), &shared),
        )
        .await
        .expect("holder never waits for the store");
        assert!(!shutdown);
        assert_eq!(reply["ok"], true, "{reply}");
        assert_eq!(reply["data"]["pid"], std::process::id());
        assert_eq!(reply["data"]["version"], crystalline_core::VERSION);
        assert_eq!(reply["data"]["mcp_line_options"], true);
        assert!(reply["data"].get("runs_in").is_some());
        assert!(reply["data"].get("state_dir").is_some());
        assert!(reply["data"].get("config_path").is_some(), "{reply}");
    }

    /// The CLI's `domain add eng` beside a running daemon writes the config
    /// file from its own process and then asks the daemon to `sync` `eng`.
    /// `eng-knowledge` declares `domain_name: eng`, and the daemon's table was
    /// built before the registration, but the new local name wins: the sync
    /// reaches the new domain, not the one whose canonical name it shadows.
    #[tokio::test]
    async fn a_sync_after_another_process_registers_a_shadowing_name_syncs_it() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = |name: &str, declared: &str| {
            let root = tmp.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(
                root.join("MANIFEST.md"),
                crystalline_core::manifest_template(declared, "2026-01-01"),
            )
            .unwrap();
            crystalline_core::config::DomainEntry::file(root)
        };
        let mut cfg = crystalline_core::config::GlobalConfig::default();
        cfg.domains
            .insert("eng-knowledge".to_string(), folder("eng-knowledge", "eng"));
        let config_path = tmp.path().join("config.yaml");
        let store = crystalline_index::TursoStore::open_in_memory()
            .await
            .unwrap();
        let engine = Arc::new(
            Engine::new(
                Arc::new(crystalline_index::StoreLock::new(store)),
                cfg.clone(),
                None,
                Some(config_path.clone()),
            )
            .with_state_dir(tmp.path().join("state")),
        );
        let shared = Arc::new(Shared::for_test(engine));
        let (before, _) = handle(&json!({ "cmd": "sync", "domain": "eng" }), &shared).await;
        assert_eq!(before["data"]["reports"][0]["domain"], "eng-knowledge");

        // What the CLI's registration writes, from outside this engine.
        cfg.domains
            .insert("eng".to_string(), folder("eng-new", "eng-new"));
        crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();

        let (reply, _) = handle(&json!({ "cmd": "sync", "domain": "eng" }), &shared).await;
        assert_eq!(reply["ok"], true, "{reply}");
        assert_eq!(reply["data"]["reports"][0]["domain"], "eng", "{reply}");
    }

    /// A command naming an existing domain takes its canonical name or an
    /// alias: `sync` with `eng` syncs `eng-knowledge`, whose MANIFEST
    /// declares that name.
    #[tokio::test]
    async fn a_command_names_a_domain_by_its_canonical_name_or_an_alias() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng-knowledge");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("MANIFEST.md"),
            crystalline_core::manifest_template("eng", "2026-01-01"),
        )
        .unwrap();
        // Named on purpose, so the adoption after the first sync keeps the
        // name rather than renaming the domain to the one it declares.
        let mut entry = crystalline_core::config::DomainEntry::file(root)
            .with_name_origin(crystalline_core::config::NameOrigin::Explicit);
        entry.aliases = vec!["old-eng".to_string()];
        let mut cfg = crystalline_core::config::GlobalConfig::default();
        cfg.domains.insert("eng-knowledge".to_string(), entry);
        let store = crystalline_index::TursoStore::open_in_memory()
            .await
            .unwrap();
        let engine = Arc::new(
            Engine::new(
                Arc::new(crystalline_index::StoreLock::new(store)),
                cfg,
                None,
                Some(tmp.path().join("config.yaml")),
            )
            .with_state_dir(tmp.path().join("state")),
        );
        let shared = Arc::new(Shared::for_test(engine));

        for spelling in ["eng", "old-eng"] {
            let (reply, shutdown) =
                handle(&json!({ "cmd": "sync", "domain": spelling }), &shared).await;
            assert!(!shutdown);
            assert_eq!(reply["ok"], true, "{spelling}: {reply}");
            assert_eq!(
                reply["data"]["reports"][0]["domain"], "eng-knowledge",
                "{spelling}: {reply}"
            );
        }
    }

    /// `crystalline --db <other> domain remove` edits this daemon's config file
    /// and then sends `forget_domain`. The name leaves the daemon although it
    /// started with it, and comes back with the folder it is added with.
    #[tokio::test]
    async fn a_domain_another_process_removed_leaves_the_daemon_for_good() {
        use crystalline_core::config::{DomainEntry, GlobalConfig, load_yaml, save_yaml};
        use crystalline_engine::engine::WatchEvent;
        let tmp = tempfile::tempdir().unwrap();
        let folder = |name: &str| {
            let root = tmp.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(
                root.join("MANIFEST.md"),
                crystalline_core::manifest_template("eng", "2026-01-01"),
            )
            .unwrap();
            root
        };
        let (old, new) = (folder("old"), folder("new"));
        let mut cfg = GlobalConfig::default();
        cfg.domains
            .insert("eng".to_string(), DomainEntry::file(&old));
        let path = tmp.path().join("config.yaml");
        save_yaml(&path, &cfg).unwrap();
        let store = crystalline_index::TursoStore::open_in_memory()
            .await
            .unwrap();
        let (tx, mut watched) = tokio::sync::mpsc::unbounded_channel();
        let engine = Arc::new(
            Engine::new(
                Arc::new(crystalline_index::StoreLock::new(store)),
                cfg,
                None,
                Some(path.clone()),
            )
            .with_state_dir(tmp.path().join("state"))
            .with_watch_channel(tx),
        );
        engine.sync(None).await.unwrap();
        let mut look = engine.start_config_look();
        let shared = Arc::new(Shared::for_test(engine.clone()));
        let forget = json!({ "v": 1, "cmd": "forget_domain", "domain": "eng" });
        let served_from = || {
            let domains = engine.local_domains();
            assert!(domains.len() < 2);
            domains
                .first()
                .map(|_| engine.config().domains.get("eng").cloned())
        };

        // The file still holds it, or cannot be read: it stays.
        let good = std::fs::read(&path).unwrap();
        for text in [good.as_slice(), b"domains: [unclosed\n"] {
            std::fs::write(&path, text).unwrap();
            let (reply, _) = handle(&forget, &shared).await;
            assert_eq!(reply["ok"], true, "{reply}");
            assert!(served_from().flatten().is_some());
        }
        std::fs::remove_file(&path).unwrap();
        handle(&forget, &shared).await;
        assert!(served_from().flatten().is_some(), "no file is no news");
        std::fs::write(&path, &good).unwrap();

        // What the other process writes.
        let mut file: GlobalConfig = load_yaml(&path).unwrap();
        file.domains.shift_remove("eng");
        save_yaml(&path, &file).unwrap();
        let (reply, _) = handle(&forget, &shared).await;
        assert_eq!(reply["ok"], true, "{reply}");
        assert_eq!(served_from(), None, "it is not served any more");
        assert!(
            engine.look_at_config(&mut look).await.is_empty(),
            "and no look brings it back"
        );

        while watched.try_recv().is_ok() {}
        file.domains
            .insert("eng".to_string(), DomainEntry::file(&new));
        save_yaml(&path, &file).unwrap();
        assert_eq!(engine.look_at_config(&mut look).await, ["eng"]);
        let mut armed = Vec::new();
        while let Ok(event) = watched.try_recv() {
            if let WatchEvent::Add(name, root) = event {
                armed.push((name, root));
            }
        }
        assert_eq!(armed, [("eng".to_string(), new)]);
    }

    /// The ctl `sync` runs the name adoption once its sync has returned, and
    /// answers what it did under `names`: a derived domain whose MANIFEST
    /// declares another name is renamed to it on this machine.
    #[tokio::test]
    async fn a_ctl_sync_adopts_a_declared_name_and_reports_it() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng-knowledge");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("MANIFEST.md"),
            crystalline_core::manifest_template("eng", "2026-01-01"),
        )
        .unwrap();
        let mut cfg = crystalline_core::config::GlobalConfig::default();
        cfg.domains.insert(
            "eng-knowledge".to_string(),
            crystalline_core::config::DomainEntry::file(root)
                .with_name_origin(crystalline_core::config::NameOrigin::Derived),
        );
        let config_path = tmp.path().join("config.yaml");
        crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
        let store = crystalline_index::TursoStore::open_in_memory()
            .await
            .unwrap();
        let engine = Arc::new(
            Engine::new(
                Arc::new(crystalline_index::StoreLock::new(store)),
                cfg,
                None,
                Some(config_path.clone()),
            )
            .with_state_dir(tmp.path().join("state")),
        );
        let shared = Arc::new(Shared::for_test(engine));

        let (reply, _) = handle(&json!({ "cmd": "sync" }), &shared).await;
        assert_eq!(reply["ok"], true, "{reply}");
        let names = reply["data"]["names"].as_array().expect("a names list");
        assert!(
            names
                .iter()
                .any(|n| n["action"] == "renamed" && n["domain"] == "eng"),
            "{reply}"
        );
        let saved: crystalline_core::config::GlobalConfig =
            crystalline_core::config::load_yaml(&config_path).unwrap();
        assert!(saved.domains.contains_key("eng"), "{reply}");
        assert!(!saved.domains.contains_key("eng-knowledge"), "{reply}");
    }

    /// `origin_share`'s amend target is the parameter this guards: absent
    /// means "stack a new layer", a number means "amend that layer", and a
    /// value that is neither must refuse rather than quietly become the
    /// first of those and open a proposal nobody asked for. `origin_withdraw`
    /// reads the same key with the same stakes: absent means "the top layer",
    /// so an unreadable value there would close a layer nobody named.
    #[test]
    fn an_optional_number_refuses_a_present_but_unreadable_value() {
        assert_eq!(optional_number(&json!({}), "proposal"), Ok(None));
        assert_eq!(
            optional_number(&json!({ "proposal": Value::Null }), "proposal"),
            Ok(None)
        );
        assert_eq!(
            optional_number(&json!({ "proposal": 6 }), "proposal"),
            Ok(Some(6))
        );

        for bad in [json!(-1), json!(1.5), json!("6"), json!([6]), json!(true)] {
            let refused = optional_number(&json!({ "proposal": bad }), "proposal")
                .expect_err("a value that is not a proposal number is refused");
            assert!(refused.starts_with("invalid proposal:"), "{refused}");
            let envelope = envelope_err(refused);
            assert_eq!(envelope["ok"], false);
            assert!(
                envelope["error"]
                    .as_str()
                    .unwrap()
                    .contains("expected a proposal number"),
                "{envelope}"
            );
        }
    }

    /// The one malformed `domain_review` request, refused the same way on all
    /// three surfaces.
    ///
    /// Any `folds` MAP, not only a non-empty one, exactly as the JSON API
    /// reads it: the rule a client learns is "folds are a question about
    /// leaving", and an empty map waved through here would make it "folds with
    /// something in them are" on this socket and the other rule everywhere
    /// else. An explicit null is not a map and is the absent key - a client
    /// holding the field as nullable and sending what it holds is saying it
    /// has no answers, which is what absence means.
    #[test]
    fn folds_on_the_way_in_are_refused_exactly_as_the_api_refuses_them() {
        assert!(folds_on_the_way_in(
            &json!({ "mode": "overlay", "folds": {} })
        ));
        assert!(folds_on_the_way_in(
            &json!({ "mode": "overlay", "folds": { "ada": "fold" } })
        ));
        assert!(!folds_on_the_way_in(&json!({ "mode": "overlay" })));
        assert!(!folds_on_the_way_in(
            &json!({ "mode": "overlay", "folds": Value::Null })
        ));
        // On the way OUT the answers are the whole point of the request.
        assert!(!folds_on_the_way_in(
            &json!({ "mode": "direct", "folds": { "ada": "discard" } })
        ));
        assert!(!folds_on_the_way_in(
            &json!({ "mode": "direct", "folds": {} })
        ));
    }

    /// Which credential a forget addresses: absent is the machine's own, so a
    /// value read leniently would forget a different one from the one named
    /// and report success for it.
    #[test]
    fn a_credential_verb_refuses_an_account_that_is_not_a_name() {
        assert_eq!(optional_account(&json!({}), "account"), Ok(None));
        assert_eq!(
            optional_account(&json!({ "account": Value::Null }), "account"),
            Ok(None),
            "absent and null are both this machine's own"
        );
        assert_eq!(
            optional_account(&json!({ "account": "alice" }), "account"),
            Ok(Some("alice".to_string()))
        );

        for bad in [json!(7), json!(true), json!(["alice"]), json!({})] {
            let refused = optional_account(&json!({ "account": bad }), "account")
                .expect_err("a value that is not an account name is refused");
            assert!(refused.starts_with("invalid account:"), "{refused}");
        }
    }

    /// A share's file selection decides what the team is asked to review, so
    /// an element the reader cannot make a path of refuses the request rather
    /// than being dropped: a dropped element shares a different set of files
    /// from the one asked for and calls it success.
    #[test]
    fn a_file_selection_refuses_an_element_that_is_not_a_path() {
        assert_eq!(optional_string_list(&json!({}), "files"), Ok(None));
        assert_eq!(
            optional_string_list(&json!({ "files": Value::Null }), "files"),
            Ok(None),
            "absent and null both mean the whole delta"
        );
        assert_eq!(
            optional_string_list(&json!({ "files": [] }), "files"),
            Ok(Some(Vec::new())),
            "an empty array is a selection of nothing, not the whole delta"
        );
        assert_eq!(
            optional_string_list(&json!({ "files": ["notes/a.md", "notes/b.md"] }), "files"),
            Ok(Some(vec![
                "notes/a.md".to_string(),
                "notes/b.md".to_string()
            ]))
        );

        for bad in [
            json!(["notes/a.md", 7]),
            json!(["notes/a.md", null]),
            json!([["notes/a.md"]]),
            json!({ "path": "notes/a.md" }),
            json!("notes/a.md"),
        ] {
            let refused = optional_string_list(&json!({ "files": bad }), "files")
                .expect_err("a selection that is not a list of paths is refused");
            assert!(refused.starts_with("invalid files:"), "{refused}");
            assert!(refused.contains("expected an array of paths"), "{refused}");
        }
    }

    /// Both origin arms that carry an amend or withdraw target read it
    /// through the guard rather than through `as_u64`, so neither can
    /// silently downgrade an unreadable value to "no target given".
    #[test]
    fn both_origin_arms_read_their_proposal_through_the_guard() {
        let source = include_str!("control.rs");
        for arm in ["\"origin_share\" =>", "\"origin_withdraw\" =>"] {
            let start = source.find(arm).unwrap_or_else(|| panic!("no {arm} arm"));
            let rest = &source[start + arm.len()..];
            // Up to the next arm at the same indentation, which is where this
            // one's body ends. That eight-space prefix is the assumption this
            // slice rests on: these arms sit two levels in, inside `match`
            // inside `handle`. Reindent them (another nesting level, a helper
            // function around them) and the slice runs past the arm into its
            // neighbours, where a stray `optional_number` would keep this
            // test green over an arm that no longer calls it - so move this
            // pattern with the code rather than leaving it to match by luck.
            let mut body = &rest[..rest.find("\n        \"").unwrap_or(rest.len())];
            // The share arm reads its request through `share_request`, so the
            // guard is looked for in that function's body.
            if body.contains("share_request(req)") {
                let start = source
                    .find("fn share_request(")
                    .expect("share_request is defined");
                let rest = &source[start..];
                body = &rest[..rest.find("\n}\n").unwrap_or(rest.len())];
            }
            assert!(
                body.contains("optional_number(req, \"proposal\")"),
                "{arm} must read its proposal through optional_number"
            );
            assert!(
                !body.contains("get(\"proposal\").and_then(Value::as_u64)"),
                "{arm} must not read its proposal as a bare as_u64"
            );
        }
    }

    // --- the embed field on a daemon response -------------------------------

    /// A provider that holds every batch until the test opens it, and says so
    /// when a batch arrives, so a pass can be put in flight without polling.
    struct HeldEmbedder {
        arrived: tokio::sync::Semaphore,
        release: tokio::sync::Semaphore,
    }

    impl HeldEmbedder {
        fn new() -> Self {
            Self {
                arrived: tokio::sync::Semaphore::new(0),
                release: tokio::sync::Semaphore::new(0),
            }
        }
        /// Wait until the provider is holding a batch, which is to say until a
        /// pass has claimed the gate and is inside it.
        async fn wait_for_a_batch(&self) {
            self.arrived.acquire().await.unwrap().forget();
        }
        /// Let every held batch through, and every later one.
        fn open(&self) {
            self.release.close();
        }
    }

    #[async_trait::async_trait]
    impl crystalline_index::EmbeddingProvider for HeldEmbedder {
        async fn embed(&self, texts: &[String]) -> crystalline_index::Result<Vec<Vec<f32>>> {
            self.arrived.add_permits(1);
            // Err once the test closes the semaphore, which is the open gate.
            let _ = self.release.acquire().await;
            Ok(vec![vec![0.1_f32; 4]; texts.len()])
        }
        fn model_id(&self) -> &str {
            "test-model"
        }
        fn dims(&self) -> usize {
            4
        }
        fn max_input_tokens(&self) -> usize {
            512
        }
    }

    fn virtual_engine(
        store: std::sync::Arc<crystalline_index::StoreLock<dyn crystalline_index::Store>>,
    ) -> Engine {
        let mut cfg = crystalline_core::config::GlobalConfig::default();
        cfg.domains.insert(
            "notes".to_string(),
            crystalline_core::config::DomainEntry::virtual_domain(),
        );
        Engine::new(store, cfg, None, None)
    }

    fn a_note(title: &str) -> crate::params::WriteParams {
        crate::params::WriteParams {
            path: None,
            base64: None,
            domain: "notes".to_string(),
            title: title.to_string(),
            content: Some(format!("the body of {title}, long enough to make a chunk")),
            folder: None,
            engram_type: None,
            tags: Vec::new(),
            status: None,
            metadata: None,
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        }
    }

    /// `sync --embed` and `reindex --embed` through a running daemon report a
    /// count. One pass walks the backlog at a time, so a request that arrives
    /// while the daemon is already embedding is folded into the running pass -
    /// and reporting that as `embedded_chunks: 0` would tell a person on a
    /// large first index, exactly the case `--embed` is for, that nothing
    /// happened. It says `embed_scheduled` instead, and the count is reported
    /// only when this call actually walked the backlog.
    #[tokio::test]
    async fn a_turned_away_embed_reports_scheduled_rather_than_a_zero_count() {
        let store = crystalline_index::TursoStore::open_in_memory()
            .await
            .unwrap();
        let store: std::sync::Arc<crystalline_index::StoreLock<dyn crystalline_index::Store>> =
            std::sync::Arc::new(crystalline_index::StoreLock::new(store));
        let engine = std::sync::Arc::new(virtual_engine(store));
        let embedder = std::sync::Arc::new(HeldEmbedder::new());
        engine.set_provider(embedder.clone());
        for i in 0..3 {
            engine
                .write_engram(&a_note(&format!("Note {i}")))
                .await
                .unwrap();
        }

        // A pass is walking the backlog, held at its first batch.
        let pass = tokio::spawn({
            let e = engine.clone();
            async move { e.embed_pending().await }
        });
        embedder.wait_for_a_batch().await;
        assert!(engine.embed_in_flight(), "a pass holds the gate");

        let mut data = json!({ "domains": 1 });
        embed_onto_response(&engine, true, &mut data).await;
        assert_eq!(
            data["embed_scheduled"], true,
            "the running pass covers this request: {data}"
        );
        assert!(
            data.get("embedded_chunks").is_none(),
            "and no count is reported for work another pass is doing: {data}"
        );

        // Let the pass finish, then a request that really does walk the backlog
        // reports its count and no schedule flag.
        embedder.open();
        pass.await.unwrap().unwrap();
        let mut data = json!({ "domains": 1 });
        embed_onto_response(&engine, true, &mut data).await;
        assert_eq!(
            data["embedded_chunks"], 0,
            "the backlog was drained by the pass: {data}"
        );
        assert!(
            data.get("embed_scheduled").is_none(),
            "nothing was folded into another pass: {data}"
        );

        // A pass that embeds reports the count it embedded.
        engine.write_engram(&a_note("Note 3")).await.unwrap();
        let mut data = json!({ "domains": 1 });
        embed_onto_response(&engine, true, &mut data).await;
        assert_eq!(data["embedded_chunks"], 1, "{data}");

        // And `embed: false` writes no embed field at all.
        let mut data = json!({ "domains": 1 });
        embed_onto_response(&engine, false, &mut data).await;
        assert!(data.get("embedded_chunks").is_none(), "{data}");
        assert!(data.get("embed_scheduled").is_none(), "{data}");
    }

    /// The daemon's `mounted_routing` answer carries each mounted row's
    /// `domain_read_only` from the source's cached routing model, so the
    /// session-start block can mark a locked mounted domain.
    #[tokio::test]
    async fn mounted_routing_carries_each_rows_read_only_mark() {
        use crystalline_remote::{
            Cached, CredentialKind, ROUTING_FILE, SourceRecord, SourceSet, update_sources,
            write_cached,
        };
        let tmp = tempfile::tempdir().unwrap();
        let remote_dir = tmp.path().join("remote");
        let record = SourceRecord {
            url: "http://127.0.0.1:9".to_string(),
            name: "acme".to_string(),
            account: "keeper".to_string(),
            kind: CredentialKind::Token,
            token_endpoint: None,
            revocation_endpoint: None,
            connected_at: crystalline_core::time::now(),
            mounts: Vec::new(),
            domains: None,
            from_env: false,
        };
        let host = record.host_dir(&remote_dir);
        update_sources(&remote_dir, |file| {
            file.upsert(record.clone());
            Ok(())
        })
        .unwrap();
        write_cached(
            &host,
            ROUTING_FILE,
            &Cached {
                account: "keeper".to_string(),
                etag: "e".to_string(),
                fetched_at: crystalline_core::time::now(),
                data: json!({ "domains": [
                    { "name": "locked", "bullets": ["Route here"], "domain_read_only": true },
                    { "name": "open", "bullets": ["Route there"] },
                ] }),
                last_failure: None,
            },
        )
        .unwrap();

        let store = crystalline_index::TursoStore::open_in_memory()
            .await
            .unwrap();
        let engine = Arc::new(Engine::new(
            Arc::new(crystalline_index::StoreLock::new(store)),
            crystalline_core::config::GlobalConfig::default(),
            None,
            None,
        ));
        engine.set_sources(Arc::new(SourceSet::load(remote_dir, Vec::new(), |_| None)));
        let shared = Arc::new(Shared::for_test(engine));

        let (reply, _) = handle(
            &json!({ "v": 1, "cmd": "mounted_routing", "deadline_ms": 1 }),
            &shared,
        )
        .await;
        assert_eq!(reply["ok"], true, "{reply}");
        let rows = reply["data"]["domains"].as_array().unwrap();
        let row = |name: &str| rows.iter().find(|d| d["name"] == name).unwrap();
        assert_eq!(row("locked")["domain_read_only"], true, "{reply}");
        assert_eq!(row("open")["domain_read_only"], false, "{reply}");
    }
}

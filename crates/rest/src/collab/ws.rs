//! The collab upgrade route and its socket loop. Everything refusable is
//! refused BEFORE upgrade, as problem+json on the plain GET: editor role,
//! read_only, the strict same-host Origin rule, capacity and eligibility.
//! CSRF does not apply (a GET, which the guard exempts by method), and no
//! allowlist exists: the Origin must carry the request's own Host, nothing
//! else.

use std::sync::Arc;

use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::response::Response;
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use tokio::sync::broadcast;

use super::control::{self, Control};
use super::session::{
    BEING_MOVED, CollabSession, CollabSessions, ConnId, Frame, JoinError, Joined, MovedTo, RoomDoc,
};
use crate::{ApiError, ApiPath, ApiQuery, Identity, ProblemDetail, RestState};

/// One session frame can legitimately carry a whole document (SyncStep2), so
/// the ceiling tracks the REST body limit plus protocol overhead - far below
/// axum's 64 MiB default.
pub const WS_MAX_MESSAGE_BYTES: usize = crate::MAX_BODY_BYTES + 1024 * 1024;
/// How often the server pings an idle socket, so a dead peer behind a proxy
/// that keeps the connection nominally open is still noticed.
const PING_INTERVAL_SECS: u64 = 30;
/// 4400-4499 = permanent, do not reconnect (the y-websocket convention). The
/// `Closed` control that precedes it carries the reason.
pub const CLOSE_DELETED: u16 = 4404;

/// Whose draft to open, when it is not the caller's own.
#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct JoinQuery {
    /// The actor whose draft of this page to open a session over. Absent is
    /// the caller's own document, which is what the editor asks for unless a
    /// share-link brought somebody here.
    pub overlay: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/v1/collab/{domain}/{permalink}",
    tag = "engrams",
    operation_id = "collab_join",
    summary = "Upgrade to a real-time co-editing session on one engram.",
    description = "WebSocket upgrade for the y-sync + awareness protocol over \
                   the engram's shared text. Editor role, a live session \
                   cookie and a same-host Origin header are all required and \
                   checked before the upgrade; a read-only instance refuses \
                   like every write. CSRF headers do not apply to the upgrade \
                   GET. Refusals are problem+json.\n\nA room is one document. \
                   In a domain that reviews changes that means one person's \
                   draft of the page: your own by default, and somebody \
                   else's when `overlay` names them - which needs both a live \
                   share-link of theirs and a live join this session opened \
                   on it, because seeing a draft and editing it are two \
                   steps. What is typed in such a room lands in that person's \
                   draft, to be folded or discarded with it.\n\nBeside the \
                   y-sync messages the server sends JSON controls as y-protocols \
                   custom message 4. A room ends with `{\"kind\": \"closed\", \
                   \"reason\": ...}` followed by close code 4404; do not \
                   reconnect. The reasons are `deleted`, `moved`, \
                   `switched_off`, `left` and `internal`. `moved` means the \
                   engram got a new address (a move with a new permalink or \
                   domain, or a rename of its domain): the room saved its text \
                   first (or the server kept it), and the control carries the \
                   new `path` and `permalink`, plus `domain` when the domain \
                   changed. While a move runs, a join over the old address is \
                   refused with 409.",
    params(
        ("domain" = String, Path, description = "The domain."),
        ("permalink" = String, Path, description = "The engram's permalink; may contain slashes."),
        JoinQuery,
    ),
    responses(
        (status = 101, description = "Switching protocols: the session is joined."),
        (status = 401, description = "No identity.", body = ProblemDetail, content_type = "application/problem+json"),
        (status = 403, description = "No write right on the domain (a viewer, or on a domain GitHub governs no GitHub write), a read-only instance, or a missing/foreign Origin.", body = ProblemDetail, content_type = "application/problem+json"),
        (status = 404, description = "No such engram.", body = ProblemDetail, content_type = "application/problem+json"),
        (status = 409, description = "On a shared database, another instance hosts this file domain and writes it; the detail names it. Or a move of this engram is running.", body = ProblemDetail, content_type = "application/problem+json"),
        (status = 422, description = "`overlay` names somebody whose draft a live share-link shows this caller, and this session has not joined it: seeing a draft and editing it are two steps. The detail is the sentence that says how to take the second.", body = ProblemDetail, content_type = "application/problem+json"),
        (status = 503, description = "Session or participant capacity reached.", body = ProblemDetail, content_type = "application/problem+json"),
    ),
)]
pub async fn join(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath((domain, permalink)): ApiPath<(String, String)>,
    ApiQuery(query): ApiQuery<JoinQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    // The same gate the save routes carry, and for the same reason: a
    // co-editing socket is a write channel. A domain this caller may not see
    // answers the 404 an unregistered one does, before the upgrade.
    crate::require_domain_write(&state, &identity, &domain).await?;
    if state.engine.read_only() {
        return Err(ApiError::forbidden(
            "this instance is read-only, so collaborative editing is disabled",
        ));
    }
    // A read-only domain takes no save, so no room opens on it, and on a
    // shared database neither does a file domain another instance hosts: a
    // room is opened to write, so this is the write check, which claims a
    // lock nobody holds or whose holder went silent. Asked after
    // `require_domain_write`, which already answered a hidden domain as
    // unregistered.
    state
        .engine
        .refuse_read_only_domain(&domain, &identity.scope())
        .await?;
    require_same_host_origin(&headers)?;
    // Whose document this room is a room over, decided before the upgrade for
    // the reason every other refusal here is decided there: a socket that
    // opened and then told its holder they may not be in it would be a refusal
    // nobody can read.
    let room = match whose_document(
        &state,
        &identity,
        &domain,
        &permalink,
        query.overlay.as_deref(),
    )
    .await
    {
        Ok(room) => room,
        // Nothing at this address: when a move took the engram away a short
        // while ago, the editor is told where it went, as an open room was.
        Err(err) if err.status == axum::http::StatusCode::NOT_FOUND => {
            let key = (domain.clone(), RoomDoc::Engram(permalink.clone()), None);
            return match state.collab.moved_from(&key) {
                Some(to) => moved_answer(&state, &identity, ws, to, err).await,
                None => Err(err),
            };
        }
        Err(err) => return Err(err),
    };
    // The join runs under the state's join pass, and the pass is what makes a
    // domain unregistration's room sweep final: an unregister holds the same
    // fence for write across its sweep and the engine's `domain_remove`, so a
    // join is either complete (and swept) before that starts, or it waits and
    // then finds a domain that is gone. The guard covers exactly the join -
    // never the socket's life - and `CollabSessions::join` holding the
    // registry lock across its open is the other half of the argument (see
    // `CollabSessions::dispose_domain`).
    let joined = {
        let _pass = state.join_pass().await;
        state
            .collab
            .join_as(
                &domain,
                &permalink,
                room.overlay.as_deref(),
                identity.scope(),
            )
            .await
    };
    let joined = match joined {
        Ok(joined) => joined,
        Err(JoinError::Moved(to)) => {
            let miss = ApiError::not_found(format!("no engram '{permalink}' in domain '{domain}'"));
            return moved_answer(&state, &identity, ws, to, miss).await;
        }
        Err(err) => return Err(join_error(err)),
    };
    // **The address the room opened is the path the link was for.** The two
    // are resolved by different ladders - a grant matches only the drafts the
    // link was for, by permalink or title, while a room resolves its address
    // through the owner's own view, over ALL of their drafts - so one of the
    // owner's OTHER drafts can answer the name the grant was checked against,
    // and the greeting would hand it over. Checked here
    // rather than before the join because the room is what resolves the
    // address, and answered with the ordinary miss: which of somebody's drafts
    // answers to a name is not a caller's to learn. The connection is already
    // registered by this line, so it unwinds through the same `finish` a
    // failed upgrade does.
    //
    // It is also the first half of what makes the saver's eviction lookup
    // sound: that asks the join registry about the ROOM's path, and this is
    // where the room's path and the join's path are first made the same path.
    // The second half is `CollabSession`'s pinned path, which is what keeps
    // them the same on every tick after this one - a room's address is
    // re-derived from its own text at every save, and the pin is what stops
    // that text from moving the room.
    if let Some(granted) = &room.granted
        && joined.session.path().await != *granted
    {
        finish(&state.collab, &joined.session, joined.conn).await;
        return Err(ApiError::not_found(format!(
            "no engram '{permalink}' in domain '{domain}'"
        )));
    }
    // A connection that is in somebody else's document is watched: the join
    // that put it there can end while it sits there - the author takes the
    // link back, the draft is folded or discarded or renamed, the person
    // presses Leave in another window - and the saver closes it on its next
    // tick. Recorded after the join rather than inside it, so the registry
    // keeps the one signature the whole surface calls; the cost is that a tick
    // landing in this instant looks past one connection, and it looks again a
    // quarter of a second later.
    if let Some((account, holder)) = &room.guest {
        joined
            .session
            .watch_guest(joined.conn, account, holder)
            .await;
    }
    let sessions = state.collab.clone();
    // The failure twin of on_upgrade: the connection is REGISTERED in the
    // session already, so a handshake that dies after this handler returns
    // must run the same unwind - otherwise the participant slot leaks, the
    // session never reports empty, never final-saves and never disposes.
    let failed = {
        let sessions = sessions.clone();
        let session = joined.session.clone();
        let conn = joined.conn;
        move |_err| {
            tokio::spawn(async move {
                finish(&sessions, &session, conn).await;
            });
        }
    };
    Ok(ws
        .max_message_size(WS_MAX_MESSAGE_BYTES)
        .max_frame_size(WS_MAX_MESSAGE_BYTES)
        .on_failed_upgrade(failed)
        .on_upgrade(move |socket| run(socket, sessions, joined)))
}

/// `GET /collab-reflection/{domain}/{*path}` - co-edit a reflection. The
/// Reflection's edit right, not the engram write gate; no draft overlay.
#[utoipa::path(
    get,
    path = "/api/v1/collab-reflection/{domain}/{path}",
    tag = "reflection",
    operation_id = "join_reflection_room",
    summary = "Upgrade to a real-time co-editing session on one reflection.",
    description = "WebSocket upgrade for the same y-sync + awareness protocol \
                   the engram room speaks, over a reflection page. The \
                   Reflection's edit right is required (curate for \
                   `PACT.md`), not engram access, plus a live session cookie \
                   and a same-host Origin header; a read-only instance or \
                   domain refuses. There is no draft overlay: every save \
                   lands in the file. The room text is the page without its \
                   `reflection:` frontmatter block, for every participant, and \
                   the checksum in `hello` and `save_state` is the file's. \
                   Section ids are added when the room closes. A save \
                   records as the author of a changed section the signed-in \
                   account of each connection that sent an edit since the \
                   save before; the names in awareness are for display \
                   only. Refusals are problem+json.\n\nThe room ends with \
                   the same `closed` control the engram room sends. A move of \
                   the page, or a rename of its domain, ends it with reason \
                   `moved` after the room saved its text (or the server kept \
                   it), and the control carries the new `path`, plus `domain` \
                   when the domain changed. While a move runs, a join over the \
                   old path is refused with 409.",
    params(
        ("domain" = String, Path, description = "The domain."),
        ("path" = String, Path, description = "The reflection's path inside reflections/; may contain slashes."),
    ),
    responses(
        (status = 101, description = "Switching protocols: the session is joined."),
        (status = 401, description = "The anonymous viewer of a domain it reads: it reads the Reflection and never changes it.", body = ProblemDetail, content_type = "application/problem+json"),
        (status = 403, description = "Below edit access (curate for PACT.md), a read-only instance or domain, or a missing/foreign Origin.", body = ProblemDetail, content_type = "application/problem+json"),
        (status = 404, description = "No such reflection, or no such domain this caller may see.", body = ProblemDetail, content_type = "application/problem+json"),
        (status = 409, description = "The Reflection is not here, or a move of this page is running.", body = ProblemDetail, content_type = "application/problem+json"),
        (status = 422, description = "Not a reflection path.", body = ProblemDetail, content_type = "application/problem+json"),
        (status = 503, description = "Session or participant capacity reached.", body = ProblemDetail, content_type = "application/problem+json"),
    ),
)]
pub async fn join_reflection(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath((domain, path)): ApiPath<(String, String)>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    // The anonymous viewer first, as on every Reflection write: a domain it
    // may not read answers as unregistered, a public one with 401.
    crate::reflections::refuse_anonymous(
        &state,
        &identity,
        &domain,
        crate::reflections::ANONYMOUS_EDIT,
    )
    .await?;
    // The gate before anything that could tell a caller about the page.
    let caller = crate::reflections::caller(&identity);
    state
        .engine
        .require_reflection_edit(&domain, &path, &caller)
        .await
        .map_err(crate::reflections::reflection_error)?;
    state
        .engine
        .refuse_read_only_domain(&domain, &crate::scope::Scope::Unrestricted)
        .await
        .map_err(crate::reflections::reflection_error)?;
    if state.engine.read_only() {
        return Err(ApiError::forbidden(
            "this instance is read-only, so collaborative editing is disabled",
        ));
    }
    crystalline_core::reflection::validate_reflection_path(&path)
        .map_err(ApiError::unprocessable)?;
    require_same_host_origin(&headers)?;
    // Under the join pass, for the reason `join` gives.
    let joined = {
        let _pass = state.join_pass().await;
        // The signed-in account, the name a REST write of the page records
        // too: a save names it when this connection edited, never a name
        // the client put into awareness.
        state
            .collab
            .join_reflection_as(&domain, &path, &caller.author.name, identity.scope())
            .await
    };
    let joined = match joined {
        Ok(joined) => joined,
        Err(JoinError::Moved(to)) => {
            let miss = ApiError::not_found(format!("no reflection '{path}' in domain '{domain}'"));
            return moved_answer(&state, &identity, ws, to, miss).await;
        }
        Err(err) => return Err(join_error(err)),
    };
    let sessions = state.collab.clone();
    // The failure twin of on_upgrade, as in `join`.
    let failed = {
        let sessions = sessions.clone();
        let session = joined.session.clone();
        let conn = joined.conn;
        move |_err| {
            tokio::spawn(async move {
                finish(&sessions, &session, conn).await;
            });
        }
    };
    Ok(ws
        .max_message_size(WS_MAX_MESSAGE_BYTES)
        .max_frame_size(WS_MAX_MESSAGE_BYTES)
        .on_failed_upgrade(failed)
        .on_upgrade(move |socket| run(socket, sessions, joined)))
}

/// Which document the upgrade is for, and whether the caller is a guest in it.
struct Room {
    /// Whose document: `None` for the one a direct domain keeps, `Some(actor)`
    /// for that actor's draft of the page.
    overlay: Option<String>,
    /// The holder the caller's join belongs to, when the document is not
    /// their own. `None` in their own document and in a direct domain's, which
    /// is nearly always. The holder rather than the account, because that is
    /// what the saver's eviction has to ask the registry about on every tick:
    /// this browser session's join ending is what puts this socket out, and
    /// another holder of the same account is nothing to do with it.
    guest: Option<(String, crate::join::Holder)>,
    /// The path of the draft the caller's share-link was minted on, when a
    /// link is what got them in. The room has to land on this exact path or it
    /// is not the document the link opened.
    granted: Option<String>,
}

/// Which document this caller may open a room over, here.
///
/// **Visibility and editing are two states, and this is where the second one
/// is checked for a socket.** A domain that takes changes directly has one
/// document and everybody is in it. A domain that reviews changes has one per
/// author: your own needs nothing at all, and somebody else's needs a live
/// share-link of theirs naming this account AND a live join this session
/// opened on it - the `/draft/<token>` screen is where both are done, and the
/// bar at the top of the editor is what says you are inside. A link with no
/// join is answered with the same teaching sentence a write at that path gets,
/// so a person meets one rule wherever they meet it.
///
/// A name nobody handed this caller is answered exactly as a page nobody wrote
/// is: whether somebody else is drafting there is not this caller's to learn.
async fn whose_document(
    state: &RestState,
    identity: &Identity,
    domain: &str,
    permalink: &str,
    wanted: Option<&str>,
) -> Result<Room, ApiError> {
    if !state.engine.reviews_changes(domain) {
        if wanted.is_some() {
            return Err(ApiError::not_found(format!(
                "'{domain}' takes changes directly, so there are no drafts in it to open a \
                 session over; the page itself is at this address, with no owner named"
            )));
        }
        return Ok(Room {
            overlay: None,
            guest: None,
            granted: None,
        });
    }
    let scope = identity.scope();
    // Unreachable through this route today - `require_domain_write` above
    // refuses every caller with no account of their own - and stated rather
    // than assumed, because the alternative is a room whose saves land under
    // somebody's name by default.
    let mine = crate::scope::overlay_actor(&scope)
        .ok_or_else(|| ApiError::forbidden(crate::engine::OVERLAY_NEEDS_IDENTITY))?;
    let Some(owner) = wanted.filter(|owner| *owner != mine) else {
        return Ok(Room {
            overlay: Some(mine),
            guest: None,
            granted: None,
        });
    };
    let Some((owner, path, draft_permalink)) = state
        .engine
        .granted_draft_named(domain, permalink, Some(owner), &scope)
        .await?
    else {
        return Err(ApiError::not_found(format!(
            "no engram '{permalink}' in domain '{domain}'"
        )));
    };
    // **The holder, never the account.** A join an agent opened is that
    // agent's, and opening a room in this person's browser because their agent
    // is inside a draft would be the registry's whole distinction thrown away
    // at the one surface that cannot present a key. Unreachable as a `None`
    // here - `require_domain_write` refused every identity-less caller before
    // this - and answered with the account-named holder rather than unwrapped.
    let holder = identity
        .holder()
        .unwrap_or_else(|| crate::join::Holder::Browser(format!("account:{mine}")));
    if !state
        .engine
        .joins()
        .holds(&mine, &holder, domain, &owner, &path)
    {
        return Err(
            crate::engine::EngineError::Refused(crate::engine::granted_needs_join(
                &owner,
                &draft_permalink,
            ))
            .into(),
        );
    }
    Ok(Room {
        overlay: Some(owner),
        guest: Some((mine, holder)),
        granted: Some(path),
    })
}

/// The Origin header is REQUIRED and its authority must equal the request's
/// own Host. No allowlist, no configuration: cross-origin upgrades are
/// refused before any protocol traffic, which is the whole of the CSRF story
/// for a WebSocket - a browser sends Origin on an upgrade it cannot be talked
/// out of, and no CORS layer exists here to widen it.
///
/// Compared case-insensitively because a host is: a user who types
/// `http://LocalHost:8765` is sent `Host: LocalHost:8765` beside a lowercased
/// `Origin`, and a byte comparison would refuse their own machine.
fn require_same_host_origin(headers: &HeaderMap) -> Result<(), ApiError> {
    static ORIGIN_REFUSALS: std::sync::LazyLock<crystalline_core::log_limit::OncePer> =
        std::sync::LazyLock::new(crystalline_core::log_limit::OncePer::default);
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let origin = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| {
            ApiError::forbidden("a collab upgrade requires a same-host Origin header")
        })?;
    // An opaque origin ("null", from a sandboxed frame) strips to nothing and
    // fails the comparison below, which is the intended answer.
    let authority = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
        .unwrap_or("");
    if host.is_empty() || !authority.eq_ignore_ascii_case(host) {
        // Behind a proxy that rewrites the Host every editor lands here, so
        // the operator must see both values; once per pair per ten minutes.
        // Debug-formatted: both come from the client.
        if let Some(suppressed) = ORIGIN_REFUSALS.decide_now(&format!("{host}\n{origin}")) {
            tracing::warn!(
                host = ?host,
                origin = ?origin,
                suppressed,
                "refused a co-editing connection whose Origin does not match its Host"
            );
        }
        return Err(ApiError::forbidden(
            "this Origin does not match the host being asked, so the upgrade is refused",
        ));
    }
    Ok(())
}

/// [`moved_upgrade`] for a caller who may see where the document went; a
/// move into a domain this caller may not see answers `miss`, the plain 404,
/// so the domain's name never reaches them.
async fn moved_answer(
    state: &RestState,
    identity: &Identity,
    ws: WebSocketUpgrade,
    to: MovedTo,
    miss: ApiError,
) -> Result<Response, ApiError> {
    if !state.collab.may_see_move(&to, &identity.scope()).await {
        return Err(miss);
    }
    Ok(moved_upgrade(ws, to))
}

/// The answer to a join over an address a move took the document away from:
/// the upgrade goes through, the socket is sent the same `moved` close a room
/// open at the time of the move got, and it closes for good. An editor that
/// was still joining then shows where the document went, as an open one does.
fn moved_upgrade(ws: WebSocketUpgrade, to: MovedTo) -> Response {
    ws.on_upgrade(move |mut socket| async move {
        let closed = Bytes::from(control::encode(&to.control()));
        if socket.send(WsMessage::Binary(closed)).await.is_ok() {
            let _ = socket
                .send(WsMessage::Close(Some(CloseFrame {
                    code: CLOSE_DELETED,
                    reason: "closed".into(),
                })))
                .await;
        }
    })
}

fn join_error(err: JoinError) -> ApiError {
    match err {
        // A move holds the document: the request is fine, the document is
        // busy for a moment, and the editor's next try finds it moved.
        JoinError::Engine(crate::engine::EngineError::Conflict(text))
            if text.ends_with(BEING_MOVED) =>
        {
            ApiError::conflict(text)
        }
        JoinError::Engine(engine) => engine.into(),
        // Answered with an upgrade by both routes before they get here.
        JoinError::Moved(to) => {
            ApiError::not_found(format!("this document was moved to '{}'", to.path))
        }
        JoinError::ServerFull => busy("this server is at its concurrent session limit"),
        JoinError::SessionFull => busy("this document's session is at its participant limit"),
    }
}

/// A 503 for capacity: the request is fine and will work later, which is what
/// separates it from every other refusal on this route.
fn busy(detail: &str) -> ApiError {
    ApiError {
        status: axum::http::StatusCode::SERVICE_UNAVAILABLE,
        title: "busy",
        detail: detail.to_string(),
        token_required: None,
        retry_after: None,
        home_url: None,
        reason: None,
        cause: None,
    }
}

/// The per-connection loop: frames in to the session, fan-out frames back, a
/// keepalive ping, and the unwind (awareness removal, final save, disposal).
///
/// One task per socket, deliberately: reading and closing in two tasks would
/// let a frame be processed after `remove_conn` ran, and `handle_frame`'s
/// `entry().or_default()` would resurrect the connection it had just removed.
/// So [`finish`] runs strictly after this loop ends, here and nowhere else.
async fn run(socket: WebSocket, sessions: Arc<CollabSessions>, joined: Joined) {
    let Joined {
        session,
        conn,
        mut rx,
        greeting,
    } = joined;
    let (mut sink, mut stream) = socket.split();
    if sink
        .send(WsMessage::Binary(Bytes::from(greeting)))
        .await
        .is_err()
    {
        finish(&sessions, &session, conn).await;
        return;
    }
    let mut ping = tokio::time::interval(std::time::Duration::from_secs(PING_INTERVAL_SECS));
    ping.tick().await; // the immediate first tick is not a keepalive
    'conn: loop {
        tokio::select! {
            incoming = stream.next() => match incoming {
                Some(Ok(WsMessage::Binary(bytes))) => {
                    // catch_unwind, not bare: yrs can panic on pathological
                    // text (y-crdt#386), and this path - conflict resolution
                    // converging the document - runs outside the saver's own
                    // catch_unwind seam. An unwind past this loop would skip
                    // the finish() below and leak the connection.
                    let handled = futures::FutureExt::catch_unwind(
                        std::panic::AssertUnwindSafe(session.handle_frame(conn, &bytes)),
                    )
                    .await;
                    let Ok(replies) = handled else {
                        // Session-fatal, exactly as it is in the saver: the
                        // room is told, saving stops, and the unwind below
                        // still removes this connection. `final_save` is
                        // disposal-guarded, so poisoning first makes it a
                        // no-op rather than a write through a broken doc.
                        tracing::error!(
                            epoch = %session.epoch(),
                            "a collab frame panicked; closing the session"
                        );
                        session.poison().await;
                        break 'conn;
                    };
                    for reply in replies {
                        if sink.send(WsMessage::Binary(Bytes::from(reply))).await.is_err() {
                            break 'conn;
                        }
                    }
                }
                Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break 'conn,
                Some(Ok(_)) => {} // Ping/Pong are answered by axum; Text is not ours
            },
            frame = rx.recv() => match frame {
                Ok(Frame { from, to, bytes }) => {
                    if from == Some(conn) {
                        continue; // never echo a sender's own update back
                    }
                    // Addressed to one connection: the eviction of a session
                    // whose join has ended. Skipped BEFORE the closing check
                    // below, or one guest being put outside the draft would
                    // tear down every socket in the room, the owner's
                    // included.
                    if to.is_some_and(|only| only != conn) {
                        continue;
                    }
                    let closing = is_session_closed(&bytes);
                    if sink.send(WsMessage::Binary(bytes)).await.is_err() {
                        break 'conn;
                    }
                    if closing {
                        let _ = sink
                            .send(WsMessage::Close(Some(CloseFrame {
                                code: CLOSE_DELETED,
                                reason: "closed".into(),
                            })))
                            .await;
                        break 'conn;
                    }
                }
                // Too far behind the room: this receiver has permanently
                // missed updates and is desynced with no recovery but a
                // reload, so closing is the only honest answer. Never
                // continue: the next frame would be applied onto a document
                // missing the ones in between.
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    let (domain, document, _) = session.key();
                    tracing::info!(
                        domain,
                        document = ?document,
                        conn,
                        skipped,
                        "a co-editing connection fell behind its room and was closed"
                    );
                    break 'conn;
                }
                Err(broadcast::error::RecvError::Closed) => break 'conn,
            },
            _ = ping.tick() => {
                if sink.send(WsMessage::Ping(Bytes::new())).await.is_err() {
                    break 'conn;
                }
            }
        }
    }
    finish(&sessions, &session, conn).await;
}

/// Whether a fan-out frame is the session's `Closed` control, which ends every
/// connection with the permanent close code.
fn is_session_closed(bytes: &[u8]) -> bool {
    use yrs::sync::Message;
    use yrs::updates::decoder::Decode;
    matches!(
        Message::decode_v1(bytes),
        Ok(Message::Custom(control::CONTROL_TAG, payload))
            if matches!(control::decode(&payload), Some(Control::Closed { .. }))
    )
}

/// The unwind every exit path shares: drop the connection, and when it was the
/// last one, land whatever is unsaved and let the registry drop the room.
async fn finish(sessions: &Arc<CollabSessions>, session: &Arc<CollabSession>, conn: ConnId) {
    let last = session.remove_conn(conn).await;
    if last {
        session.final_save().await;
        // Takes the session rather than its key: a frontmatter rename can move
        // the permalink this connection joined under while it was open.
        sessions.dispose_if_empty(session).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                axum::http::HeaderName::try_from(*name).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    /// The whole Origin rule: the header is required, its authority must be
    /// the Host this very request named, and nothing widens that.
    #[test]
    fn only_the_requests_own_host_may_open_a_session() {
        let ok = |pairs: &[(&str, &str)]| require_same_host_origin(&headers(pairs)).is_ok();

        assert!(ok(&[
            ("host", "127.0.0.1:8765"),
            ("origin", "http://127.0.0.1:8765")
        ]));
        assert!(ok(&[
            ("host", "notes.example"),
            ("origin", "https://notes.example")
        ]));
        // A host is case-insensitive, so the browser's lowercased Origin still
        // matches a Host the user typed with capitals.
        assert!(ok(&[
            ("host", "LocalHost:8765"),
            ("origin", "http://localhost:8765")
        ]));

        // Missing entirely: refused, never waved through.
        assert!(!ok(&[("host", "notes.example")]));
        // Another origin, a bare host, an opaque origin, a port mismatch, a
        // prefix that only looks like the host, and no Host at all.
        for origin in [
            "http://evil.example",
            "notes.example",
            "null",
            "http://notes.example:8765",
            "http://notes.example.evil",
            "https://evil.example/?x=http://notes.example",
        ] {
            assert!(
                !ok(&[("host", "notes.example"), ("origin", origin)]),
                "{origin} must not open a session on notes.example"
            );
        }
        assert!(!ok(&[("origin", "http://notes.example")]));
    }

    /// A refused Origin is logged with both values, once per (host, origin)
    /// pair per ten minutes: behind an ingress that rewrites the Host every
    /// editor is refused, and the operator must see why without a line per
    /// upgrade.
    #[test]
    fn a_refused_origin_is_named_once_per_host_and_origin() {
        let (lines, _guard) = crate::test_logs::capture();
        let pair = headers(&[
            ("host", "rewritten.internal:8080"),
            ("origin", "https://wiki.rebind.test"),
        ]);
        for _ in 0..3 {
            assert!(require_same_host_origin(&pair).is_err());
        }
        let other = headers(&[
            ("host", "rewritten.internal:8080"),
            ("origin", "https://other.rebind.test"),
        ]);
        assert!(require_same_host_origin(&other).is_err());
        let written = lines.take();
        let warned: Vec<&String> = written.iter().filter(|l| l.contains("WARN")).collect();
        assert_eq!(warned.len(), 2, "{written:#?}");
        assert!(
            warned[0].contains("host=\"rewritten.internal:8080\""),
            "{warned:?}"
        );
        assert!(
            warned[0].contains("origin=\"https://wiki.rebind.test\""),
            "{warned:?}"
        );
        assert!(warned[0].contains("suppressed=0"), "{warned:?}");
        assert!(
            warned[1].contains("origin=\"https://other.rebind.test\""),
            "{warned:?}"
        );
    }

    /// A join refused because a move holds the document is a 409, the busy
    /// answer; any other conflict keeps the shared mapping.
    #[test]
    fn a_join_during_a_move_is_a_409() {
        use axum::http::StatusCode;
        let moving = join_error(JoinError::Engine(crate::engine::EngineError::Conflict(
            format!("'guides/a.md' {BEING_MOVED}"),
        )));
        assert_eq!(moving.status, StatusCode::CONFLICT);
        assert_eq!(
            join_error(JoinError::Engine(crate::engine::EngineError::Conflict(
                "something else".into()
            )))
            .status,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }

    /// Capacity is a 503 and an engram that cannot be read keeps its own
    /// status, so a client can tell "try again later" from "this file cannot".
    #[test]
    fn every_join_refusal_maps_to_the_status_its_client_branches_on() {
        use axum::http::StatusCode;
        assert_eq!(
            join_error(JoinError::ServerFull).status,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            join_error(JoinError::SessionFull).status,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            join_error(JoinError::Engine(crate::engine::EngineError::NotFound(
                "no engram".into()
            )))
            .status,
            StatusCode::NOT_FOUND
        );
    }

    /// The closing arm fires on the `Closed` control and on nothing else: an
    /// ordinary control or update must not tear a socket down.
    #[test]
    fn only_the_closed_control_ends_every_connection() {
        assert!(is_session_closed(&control::encode(&Control::closed(
            "deleted"
        ))));
        assert!(is_session_closed(&control::encode(&Control::closed(
            "internal"
        ))));
        assert!(!is_session_closed(&control::encode(&Control::Merged)));
        assert!(!is_session_closed(&control::encode(&Control::Saved {
            checksum: "abc".to_string(),
            permalink: "alpha".to_string(),
        })));
        assert!(!is_session_closed(&[0xff, 0xff, 0xff]));
    }
}

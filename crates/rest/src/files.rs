//! Attachment bytes: serving, uploading and deleting the files an engram
//! carries, plus the metadata listing a file browser renders.
//!
//! Everything that decides what an attachment *is* lives below the engine's
//! seam - the `assets/` prefix rule, the extension allowlist, the path rules,
//! the hash, the mime, the size ceiling and the maintenance state a write
//! marks. This module is the HTTP shape around it: who may call, what the
//! headers say, and which status a refusal takes.
//!
//! **The one rule this layer owns is the response headers on a read.** A served
//! attachment is the only place this API hands a browser bytes somebody
//! uploaded, so every answer carries `X-Content-Type-Options: nosniff` (the
//! declared mime is the only one, never one a sniffer guesses from the bytes)
//! and `Content-Security-Policy: default-src 'none'; sandbox` (an SVG or an
//! HTML-shaped payload gets a unique opaque origin and can load nothing, so it
//! cannot reach the session that fetched it). `Content-Disposition` then follows
//! the mime alone: images, PDFs and text render in place because that is the
//! point of attaching them, and everything else - the office formats - arrives
//! as a download named after the file.
//!
//! Two statuses are worth naming, because the difference is what a client
//! branches on. A path the rules refuse is **400** on every verb, with the rule
//! that refused it in the detail: the caller can fix the request. A path that is
//! well formed and holds nothing is **404**: the caller cannot. The engine
//! reports the first as `Invalid` and the second as `NotFound`, and the only
//! translation this module makes is bending `Invalid` down from the generic 422
//! that [`crate::ApiError`]'s classification would otherwise give it -
//! a malformed path is a malformed request, not an unprocessable one.

use axum::Json;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use crystalline_core::attachment::is_inline_attachment_mime;
use crystalline_index::AttachmentRow;

use super::auth::Identity;
use super::{
    ApiError, ApiPath, ProblemDetail, REVALIDATE, RestState, create_only, if_none_match_matches,
    refuse_read_only, require_domain_read, require_domain_write,
};
use crate::engine::{ASSET_EXISTS, EngineError};

/// The `Content-Security-Policy` every attachment is served under: no origin
/// may be reached for anything, and the response is sandboxed into a unique
/// opaque origin so a scriptable payload cannot touch the instance it came
/// from.
pub(crate) const ATTACHMENT_CSP: &str = "default-src 'none'; sandbox";

/// One attachment's metadata, the row a file browser draws.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
#[schema(description = "One attachment a domain carries: where it lives, what \
                        it is, how big it is and when it last changed.")]
pub struct AttachmentView {
    /// The domain-relative path, always under `assets/`.
    #[schema(example = "assets/architecture.png")]
    pub path: String,
    /// The mime the bytes are served under, derived from the extension.
    #[schema(example = "image/png")]
    pub mime: String,
    /// Byte length.
    #[schema(example = 20481)]
    pub size: u64,
    /// Last modification instant, RFC 3339.
    #[schema(example = "2026-08-18T09:12:00+00:00")]
    pub modified: String,
    /// Lowercase hex SHA-256 of the bytes, the same token the read's `ETag`
    /// carries.
    #[schema(example = "9f2a1c05e2b7")]
    pub sha256: String,
}

impl From<AttachmentRow> for AttachmentView {
    fn from(row: AttachmentRow) -> AttachmentView {
        AttachmentView {
            path: row.path,
            mime: row.mime,
            size: row.size,
            modified: row.modified,
            sha256: row.sha256,
        }
    }
}

/// What the listing answers: every attachment of one domain, ordered by path.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
#[schema(description = "Every attachment one domain carries, ordered by path. \
                        Metadata only: the bytes are fetched one file at a \
                        time.")]
pub struct AttachmentsResponse {
    /// The rows, ordered by path.
    pub attachments: Vec<AttachmentView>,
}

/// What an upload answers: enough for a client to write the markdown reference
/// and to cache what it just sent.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
#[schema(
    description = "The attachment as stored: the path to reference it by, \
                        the mime it will be served under, its size and the \
                        checksum a read's `ETag` will carry."
)]
pub struct UploadedAttachment {
    /// The domain-relative path it was stored at, the target an engram body
    /// references.
    #[schema(example = "assets/architecture.png")]
    pub path: String,
    /// The mime the bytes will be served under.
    #[schema(example = "image/png")]
    pub mime: String,
    /// Byte length as stored.
    #[schema(example = 20481)]
    pub size: u64,
    /// Lowercase hex SHA-256 of the stored bytes.
    #[schema(example = "9f2a1c05e2b7")]
    pub sha256: String,
    /// Present and true when the file landed in a draft rather than in the
    /// folder the team reviewed, on a domain that reviews changes before they
    /// land: the bytes are in an overlay, not in the shared tree, and they
    /// reach the team when that draft is shared. Whose draft depends on the
    /// write: this account's own ordinarily, and the OWNER's where a live join
    /// routed the upload into somebody else's draft - so `true` says "not the
    /// team's file yet" rather than "nobody but you can read it". Absent on a
    /// domain that takes changes directly, where an upload is the domain's
    /// file the moment it lands.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = true)]
    pub draft: Option<bool>,
    /// Present and true when the path already held exactly these bytes, so
    /// nothing was written. Uploading the same bytes to a path that already
    /// holds them succeeds this way, also with `If-None-Match: *`, so a retry
    /// after a timeout is safe. Absent on every other upload.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = true)]
    pub unchanged: Option<bool>,
}

/// `GET /domains/{domain}/files/{*path}` - one attachment's bytes.
///
/// Read auth like every other read here, and served on a read-only instance:
/// serving what it already holds is what a mirror is for.
///
/// The answer carries a strong `ETag` - the quoted SHA-256 of exactly the bytes
/// being sent - so a client that offers it back in `If-None-Match` is answered
/// 304 with no body. The hash is the file's own content, not a timestamp, so an
/// attachment that was rewritten with identical bytes is correctly reported
/// unchanged.
#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/files/{path}",
    tag = "attachments",
    operation_id = "read_attachment",
    summary = "One attachment's bytes.",
    description = "Serves the stored bytes under the mime the extension \
                   allowlist assigns - never one guessed from the content and \
                   never one the uploader claimed. Every answer carries \
                   `X-Content-Type-Options: nosniff` and a \
                   `default-src 'none'; sandbox` content security policy, so an \
                   attachment can never script against the instance serving \
                   it. Images, PDFs and text are dispositioned `inline`; the \
                   office formats arrive as a download.\n\nThe `ETag` is the \
                   strong quoted SHA-256 of the bytes, so `If-None-Match` \
                   answers 304 without a body, and `Cache-Control: no-cache` \
                   keeps a stored copy revalidating instead of going \
                   heuristically fresh, so a file replaced at the same path is \
                   picked up on its next use. A malformed path is 400 with the \
                   rule that refused it; a well-formed path holding nothing is \
                   404.",
    params(
        ("domain" = String, Path, description = "The registered domain."),
        (
            "path" = String,
            Path,
            description = "The domain-relative attachment path. It always \
                           starts with `assets/` and may contain slashes: \
                           `assets/diagrams/flow.png`.",
            example = "assets/diagrams/flow.png",
        ),
        (
            "If-None-Match" = Option<String>,
            Header,
            description = "The quoted SHA-256 of bytes already held. A match \
                           answers 304 with no body.",
            example = "\"9f2a1c05e2b7\"",
        ),
    ),
    responses(
        (
            status = 200,
            description = "The bytes, under the mime the allowlist assigns.",
            // Raw bytes. Declared as a string because utoipa's schema for
            // `Vec<u8>` is an array of integers, which would describe this
            // response as JSON; the content type carries the meaning.
            body = String,
            content_type = "application/octet-stream",
            headers(
                ("etag" = String, description = "The strong quoted SHA-256 of the bytes served."),
                ("cache-control" = String, description = "Always `no-cache`: store it, but revalidate before every use."),
                ("x-content-type-options" = String, description = "Always `nosniff`."),
                ("content-security-policy" = String, description = "Always `default-src 'none'; sandbox`."),
                ("content-disposition" = String, description = "`inline` for images, PDFs and text; `attachment; filename=\"...\"` otherwise."),
            ),
        ),
        (
            status = 304,
            description = "The `If-None-Match` token matches the stored bytes; \
                           no body is sent. Carries the `ETag` it matched and \
                           the same `Cache-Control`, so the stored response it \
                           refreshes keeps having to revalidate.",
        ),
        (
            status = 400,
            description = "The path breaks an attachment path rule: not under \
                           `assets/`, a `.` or `..` segment, a hidden segment, \
                           a refused character, too long, or an extension that \
                           is not on the allowlist.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 401,
            description = "No identity.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The trusted-header identity names a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain, or no attachment at that path.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn read(
    State(state): State<RestState>,
    identity: Identity,
    headers: HeaderMap,
    ApiPath((domain, path)): ApiPath<(String, String)>,
) -> Result<Response, ApiError> {
    // The bytes an engram carries are the engram's domain's, so they are
    // reached through the same visibility check the engram is.
    require_domain_read(&state, &identity, &domain).await?;
    // Through this reader's own view of the domain: on a domain that reviews
    // changes, a file they uploaded is theirs alone until it is shared, and a
    // file they deleted reads absent for them and unchanged for everybody else.
    // The registered-set screen is the caller's own, composed ahead of the
    // actor dimension the way every other view here composes it.
    let (bytes, row) = state
        .engine
        .attachment_read_as(&domain, &path, &identity.scope())
        .await
        .map_err(malformed_path_is_a_bad_request)?;
    Ok(attachment_response(&headers, bytes, &row))
}

/// The answer for one stored file, the same for every route that serves one
/// (an engram attachment and a Reflection's file): a strong `ETag` (304 on
/// `If-None-Match`), `Cache-Control: no-cache`, `nosniff`, the sandbox CSP
/// and the disposition the mime decides. One helper, so the two routes
/// answer a file with the same headers by construction.
pub(crate) fn attachment_response(
    headers: &HeaderMap,
    bytes: Vec<u8>,
    row: &AttachmentRow,
) -> Response {
    let etag = format!("\"{}\"", row.sha256);
    if if_none_match_matches(headers, &row.sha256) {
        // The validator and `Cache-Control`, no body: the shape is stated
        // once, on `if_none_match_matches`.
        return (
            StatusCode::NOT_MODIFIED,
            [
                (header::ETAG, etag),
                (header::CACHE_CONTROL, REVALIDATE.to_string()),
            ],
        )
            .into_response();
    }
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, row.mime.clone()),
            (header::ETAG, etag),
            (header::CACHE_CONTROL, REVALIDATE.to_string()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
            (header::CONTENT_SECURITY_POLICY, ATTACHMENT_CSP.to_string()),
            (header::CONTENT_DISPOSITION, disposition(row)),
        ],
        bytes,
    )
        .into_response()
}

/// `PUT /domains/{domain}/files/{*path}` - store an attachment, creating it or
/// replacing what is there.
///
/// The body is the raw bytes: no multipart, so a client sends the file itself
/// and the path it should live at rides the URL rather than a form field. The
/// declared content type is ignored on purpose - the extension allowlist
/// decides what this file is, at upload and at every later read, so the two can
/// never disagree.
///
/// Gate order: editor, the CSRF token the shared guard checks, the read-only
/// refusal, then the engine's own path, allowlist and size rules. A body over
/// the surface's 10 MiB limit is refused 413 by the body limit before this
/// handler runs at all.
#[utoipa::path(
    put,
    path = "/api/v1/domains/{domain}/files/{path}",
    tag = "attachments",
    operation_id = "write_attachment",
    summary = "Upload an attachment, creating or replacing it.",
    description = "Editor only. The request body is the raw file - not \
                   multipart - and the declared content type is ignored: the \
                   extension allowlist decides the mime, at upload and at every \
                   later read.\n\nThe path must start with `assets/`, hold no \
                   `.`, `..` or hidden segment, no backslash, colon, `#` or \
                   `%`, be at most 256 bytes and end in an allowlisted \
                   extension; anything else is 400 naming the rule. The \
                   domain is marked as owing a consolidation sweep, because a \
                   person just added something the agent has not read yet.\n\n\
                   On a domain that reviews changes the bytes land in the \
                   caller's own files overlay and the folder the team reviewed \
                   is not touched, which is what `draft` in the answer says. \
                   With `X-Crystalline-Join` naming a live join the bytes \
                   follow it into the OWNER's files overlay instead, to be \
                   folded or discarded with the draft that references them.\n\n\
                   With `If-None-Match: *` the upload only creates: a path \
                   that already holds different bytes is refused with 412. On \
                   a domain that reviews changes that is the file the caller \
                   sees there (its own draft bytes, or a reviewed file it has \
                   not deleted).\n\n\
                   Uploading the same bytes to a path that already holds them \
                   answers 200 with `unchanged: true` and writes nothing, with \
                   `If-None-Match: *` or without, so a retry after a timeout \
                   is safe.",
    params(
        ("domain" = String, Path, description = "The registered domain."),
        (
            "path" = String,
            Path,
            description = "Where to store it, domain-relative and under \
                           `assets/`.",
            example = "assets/diagrams/flow.png",
        ),
        (
            "X-Crystalline-Join" = Option<String>,
            Header,
            description = "The key of a live join this session opened on a \
                           draft share-link (`POST /draft-links/join`). It \
                           routes the upload into the draft owner's files \
                           overlay rather than the caller's own. A key naming \
                           no live join of this account's is refused 403 and \
                           nothing is stored.",
        ),
        (
            "If-None-Match" = Option<String>,
            Header,
            description = "`*` to only create: a path that already holds \
                           different bytes is refused with 412 and left as it \
                           is; the same bytes answer 200 with `unchanged: \
                           true`. Any other value is 422.",
        ),
    ),
    request_body(
        description = "The raw file bytes.",
        content_type = "application/octet-stream",
        content = String,
    ),
    responses(
        (
            status = 200,
            description = "Stored. The path to reference it by, its mime, its \
                           size and its checksum; `unchanged: true` when the \
                           path already held exactly these bytes.",
            body = UploadedAttachment,
        ),
        (
            status = 400,
            description = "The path breaks an attachment path rule or carries \
                           an extension that is not on the allowlist.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 401,
            description = "No identity, or an anonymous one: an anonymous \
                           identity never writes.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The caller may not write this domain (not an \
                           editor, or on a domain GitHub governs, no GitHub \
                           write), the CSRF token is \
                           missing or wrong, the instance is read-only, or a \
                           presented `X-Crystalline-Join` names no live join \
                           of this account's.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 409,
            description = "The path is a file only the previous host of a host \
                           move has; the detail names the remedy.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 412,
            description = "`If-None-Match: *` and the path already holds \
                           different bytes; nothing was stored. Pick another \
                           name.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 413,
            description = "The body is over the 10 MiB limit this API accepts, \
                           which is also the attachment size ceiling.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 422,
            description = "`If-None-Match` carried something other than `*`; \
                           or a teaching refusal from a domain that reviews \
                           changes: a write into the folder the team reviewed \
                           rather than into a draft, a path where a share-link \
                           shows somebody else's draft and this session has \
                           not joined it, or a caller with no account of their \
                           own and so no draft to write into. The detail is \
                           the sentence that says what to do instead.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn write(
    State(state): State<RestState>,
    identity: Identity,
    headers: axum::http::HeaderMap,
    ApiPath((domain, path)): ApiPath<(String, String)>,
    // Last, and the only extractor here that consumes the body.
    body: Bytes,
) -> Result<Json<UploadedAttachment>, ApiError> {
    require_domain_write(&state, &identity, &domain).await?;
    refuse_read_only(&state)?;
    let create_only = create_only(&headers)?;
    // Through this account's own view of the domain: on a domain that reviews
    // changes the bytes land in that account's overlay and the folder the team
    // reviewed is not touched, which is what `draft` in the answer says.
    //
    // Unless this session is working inside somebody else's draft, in which
    // case the bytes follow the join into the OWNER's files overlay, to be
    // staged, folded and discarded with the draft that references them.
    let join = super::draft_links::join_of(&state, &identity, &headers)?;
    let written = state
        .engine
        .attachment_write_joined(
            &domain,
            &path,
            body.to_vec(),
            &identity.scope(),
            join.as_ref(),
            create_only,
        )
        .await
        .map_err(malformed_path_is_a_bad_request)?;
    Ok(Json(UploadedAttachment {
        path: written.row.path,
        mime: written.row.mime,
        size: written.row.size,
        sha256: written.row.sha256,
        draft: written.draft.then_some(true),
        unchanged: written.unchanged.then_some(true),
    }))
}

/// `DELETE /domains/{domain}/files/{*path}` - remove an attachment.
///
/// The bytes and the metadata row go together, whichever of the two a
/// hand-edited domain had left. Nothing else is touched: an engram that still
/// references the path keeps its reference, and the consolidation sweep is what
/// reports the now-dangling link.
#[utoipa::path(
    delete,
    path = "/api/v1/domains/{domain}/files/{path}",
    tag = "attachments",
    operation_id = "delete_attachment",
    summary = "Delete an attachment.",
    description = "Editor only. Removes the bytes and the metadata row \
                   together. An engram that still references the path keeps its \
                   reference - the consolidation sweep is what reports the \
                   dangling link, rather than this route rewriting somebody's \
                   markdown.\n\nOn a domain that reviews changes nothing is \
                   removed from the folder the team reviewed: the deletion is \
                   recorded in the caller's own files overlay, to be applied \
                   when the draft is folded. With `X-Crystalline-Join` naming \
                   a live join it is recorded in the draft OWNER's overlay \
                   instead, exactly as an upload follows the join.",
    params(
        ("domain" = String, Path, description = "The registered domain."),
        ("path" = String, Path, description = "The attachment path.", example = "assets/diagrams/flow.png"),
        (
            "X-Crystalline-Join" = Option<String>,
            Header,
            description = "The key of a live join this session opened on a \
                           draft share-link (`POST /draft-links/join`). It \
                           routes the deletion into the draft owner's files \
                           overlay rather than the caller's own. A key naming \
                           no live join of this account's is refused 403 and \
                           nothing is removed.",
        ),
    ),
    responses(
        (status = 204, description = "Deleted."),
        (
            status = 400,
            description = "The path breaks an attachment path rule.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 401,
            description = "No identity, or an anonymous one.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The caller may not write this domain (not an \
                           editor, or on a domain GitHub governs, no GitHub \
                           write), the CSRF token is \
                           missing or wrong, the instance is read-only, or a \
                           presented `X-Crystalline-Join` names no live join \
                           of this account's.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain, or no attachment at that path.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 409,
            description = "The file is one only the previous host of a host move \
                           has, whose row a delete here would drop; the detail \
                           names the remedy.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 422,
            description = "A teaching refusal from a domain that reviews \
                           changes: a deletion aimed at the folder the team \
                           reviewed rather than at a draft, a path where a \
                           share-link shows somebody else's draft and this \
                           session has not joined it, or a caller with no \
                           account of their own. The detail is the sentence \
                           that says what to do instead.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn remove(
    State(state): State<RestState>,
    identity: Identity,
    headers: axum::http::HeaderMap,
    ApiPath((domain, path)): ApiPath<(String, String)>,
) -> Result<StatusCode, ApiError> {
    require_domain_write(&state, &identity, &domain).await?;
    refuse_read_only(&state)?;
    // The deletion follows the join exactly as the upload does: see `write`.
    let join = super::draft_links::join_of(&state, &identity, &headers)?;
    state
        .engine
        .attachment_delete_joined(&domain, &path, &identity.scope(), join.as_ref())
        .await
        .map_err(malformed_path_is_a_bad_request)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /domains/{domain}/attachments` - every attachment the domain carries.
///
/// Metadata only, ordered by path: a domain full of slide decks costs one query
/// rather than a download.
#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/attachments",
    tag = "attachments",
    operation_id = "list_attachments",
    summary = "Every attachment a domain carries.",
    description = "Metadata only, ordered by path: no bytes are read, so \
                   listing a domain full of slide decks costs one query. Each \
                   row carries the path to fetch it by, its mime, its size, when \
                   it last changed and its checksum.",
    params(("domain" = String, Path, description = "The registered domain.")),
    responses(
        (status = 200, description = "The rows, ordered by path.", body = AttachmentsResponse),
        (
            status = 401,
            description = "No identity.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The trusted-header identity names a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn list(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
) -> Result<Json<AttachmentsResponse>, ApiError> {
    require_domain_read(&state, &identity, &domain).await?;
    let rows = state
        .engine
        .attachment_list_as(&domain, &identity.scope())
        .await?;
    Ok(Json(AttachmentsResponse {
        attachments: rows.into_iter().map(AttachmentView::from).collect(),
    }))
}

/// A path the attachment rules refuse is a 400 rather than the 422 the generic
/// classification gives an `Invalid`.
///
/// The distinction this preserves is the one a client acts on: 400 means the
/// request itself is malformed and the caller can correct it, 404 means the
/// address is fine and nothing is there. A create-only upload onto a path
/// that holds a file is 412, its own precondition having failed. Every other
/// variant keeps its usual status (a write onto a path only the previous
/// host of a host move has is 409 there).
pub(crate) fn malformed_path_is_a_bad_request(e: EngineError) -> ApiError {
    match e {
        EngineError::Invalid(detail) => ApiError::bad_request(detail),
        // A create-only upload onto a path that holds a file.
        EngineError::Conflict(detail) if detail.ends_with(ASSET_EXISTS) => {
            ApiError::precondition_failed_plain(detail)
        }
        other => other.into(),
    }
}

/// The `Content-Disposition` for one attachment: `inline` when a browser should
/// render it where it stands, a named download otherwise.
fn disposition(row: &AttachmentRow) -> String {
    if is_inline_attachment_mime(&row.mime) {
        return "inline".to_string();
    }
    format!("attachment; filename=\"{}\"", download_filename(&row.path))
}

/// The suggested filename for a download: the path's final segment, defanged to
/// filename-safe ASCII.
///
/// The same treatment `archive::archive_filename` gives a domain name, and for
/// the same reason: nothing a stored path can carry may put a quote, a
/// separator or a header break into the header this builds. Attachment paths are
/// already validated against backslashes, colons, `#` and control characters,
/// but not against quotes or non-ASCII, and a header value is the wrong place to
/// discover that.
pub(crate) fn download_filename(path: &str) -> String {
    let last = path.rsplit('/').next().unwrap_or(path);
    let safe: String = last
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if safe.is_empty() {
        "attachment".to_string()
    } else {
        safe
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(path: &str, mime: &str) -> AttachmentRow {
        AttachmentRow {
            path: path.to_string(),
            sha256: "abc123".to_string(),
            mime: mime.to_string(),
            size: 3,
            modified: "2026-08-18T09:12:00+00:00".to_string(),
        }
    }

    #[test]
    fn the_disposition_follows_the_mime_and_names_the_file() {
        assert_eq!(disposition(&row("assets/a.png", "image/png")), "inline");
        assert_eq!(
            disposition(&row("assets/a.pdf", "application/pdf")),
            "inline"
        );
        assert_eq!(
            disposition(&row("assets/a.json", "application/json")),
            "inline"
        );
        assert_eq!(
            disposition(&row(
                "assets/talks/deck.pptx",
                "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            )),
            "attachment; filename=\"deck.pptx\"",
            "a download is named after the file, not after the whole path"
        );
    }

    /// A script or a page in a skill folder is plain text: shown in place,
    /// never rendered as a page or run as a script.
    #[test]
    fn a_skill_script_downloads_as_plain_text() {
        for path in [
            "assets/skills/n/scripts/run.sh",
            "assets/skills/n/page.html",
            "assets/skills/n/app.js",
        ] {
            let mime = crystalline_core::asset_mime(path).unwrap();
            assert_eq!(mime, "text/plain", "{path}");
            assert_eq!(disposition(&row(path, mime)), "inline", "{path}");
        }
        assert_eq!(
            crystalline_core::asset_mime("assets/skills/n/references/guide.md"),
            Some("text/markdown")
        );
        assert_eq!(
            disposition(&row("assets/skills/n/references/guide.md", "text/markdown")),
            "inline"
        );
    }

    #[test]
    fn a_download_filename_can_never_break_the_header() {
        // A quote is the one character the path rules allow that would end the
        // quoted string early.
        assert_eq!(download_filename("assets/o\"ops.pptx"), "o-ops.pptx");
        assert_eq!(download_filename("assets/my deck.pptx"), "my-deck.pptx");
        assert_eq!(download_filename("assets/schöne.pptx"), "sch-ne.pptx");
        assert_eq!(download_filename("assets/"), "attachment");
    }
}

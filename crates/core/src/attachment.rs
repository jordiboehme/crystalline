//! Attachments: the reserved `assets/` prefix, the extension allowlist, asset
//! path validation and the body reference scanner.
//!
//! An attachment is a file an Engram carries alongside its markdown - a
//! screenshot, a diagram, a slide deck, a data file. Attachments live under the
//! reserved `assets/` prefix at the domain root and are addressed as
//! `crystalline://<domain>/assets/<rel-path>`. Nothing under `assets/` is ever
//! parsed as an Engram.
//!
//! This module is the single source of truth for what may be attached: the
//! extension-to-mime table, the size cap and the path rules. It is pure, so the
//! service engine, the REST layer, the archive and the MCP surface all decide
//! the same way without duplicating a list.

/// The reserved path prefix every attachment lives under, at the domain root.
pub const ASSETS_PREFIX: &str = "assets/";

/// The reserved folder's own name, the [`ASSETS_PREFIX`] without its separator.
/// The two must always agree.
pub const ASSETS_FOLDER: &str = "assets";

/// The largest attachment Crystalline stores, 10 MiB. Equal to the REST and
/// MCP body ceiling, so an upload that passes the transport passes here too.
pub const MAX_ATTACHMENT_BYTES: u64 = 10 * 1024 * 1024;

/// The longest asset path, in bytes, including the `assets/` prefix.
const MAX_ASSET_PATH_BYTES: usize = 256;

/// The mime type Crystalline serves a file under, derived from its extension,
/// or `None` when the extension is not on the allowlist.
///
/// Matching is case-insensitive, so `Deck.PPTX` and `deck.pptx` agree. A
/// client-supplied content type is never trusted; this table decides. `md` is
/// deliberately absent: markdown is an Engram, never an attachment. Only a
/// skill folder holds markdown files, and [`asset_mime`] is what serves them.
///
/// Scripts, markup and config files are `text/plain`: they stay text, and a
/// browser never renders one as a page or runs it as a script.
pub fn attachment_mime(filename: &str) -> Option<&'static str> {
    let (_, extension) = filename.rsplit_once('.')?;
    let extension = extension.to_lowercase();
    let mime = match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odp" => "application/vnd.oasis.opendocument.presentation",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "odt" => "application/vnd.oasis.opendocument.text",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "txt" | "log" => "text/plain",
        "csv" => "text/csv",
        "json" => "application/json",
        "yaml" | "yml" => "application/yaml",
        "toml" => "application/toml",
        "xml" => "application/xml",
        "sh" | "bash" | "zsh" | "ps1" | "py" | "js" | "mjs" | "ts" | "rb" | "pl" | "lua"
        | "sql" | "html" | "css" | "jinja" | "j2" | "tmpl" | "ini" | "cfg" => "text/plain",
        _ => return None,
    };
    Some(mime)
}

/// The mime a skill's markdown file is served under.
const SKILL_MARKDOWN_MIME: &str = "text/markdown";

/// The names a skill folder never holds as a file: the generated `SKILL.md`
/// and the OKF reserved `index.md` and `log.md`. Matched with ASCII case
/// folded.
const RESERVED_SKILL_FILE_NAMES: [&str; 3] = ["SKILL.md", "index.md", "log.md"];

/// The mime a stored file at domain-relative `path` is served under: the
/// name's allowlist entry, plus `text/markdown` for `.md` under
/// `assets/skills/<name>/` only. `None` when neither applies.
pub fn asset_mime(path: &str) -> Option<&'static str> {
    let name = path.rsplit('/').next().unwrap_or(path);
    if is_markdown_name(name) && crate::skill_engram::skill_name_of_asset(path).is_some() {
        return Some(SKILL_MARKDOWN_MIME);
    }
    attachment_mime(name)
}

/// Whether a file name ends in `.md`, in any case.
fn is_markdown_name(name: &str) -> bool {
    name.len() > 3
        && name.is_char_boundary(name.len() - 3)
        && name[name.len() - 3..].eq_ignore_ascii_case(".md")
}

/// Whether a relative link target is written from the domain root into
/// the reserved `assets/` folder: after any leading `./` segments, its first
/// segment is `assets`, in any case (`assets/x.md`, `./Assets/x.md`). That
/// is how attachments are linked from any folder, so such a link is a file
/// link, never a note link, whatever folder the engram is in. A target that
/// climbs (`../assets/x.md`) is not judged here: where it lands depends on
/// the engram's folder ([`link_lands_in_assets`]).
pub(crate) fn root_relative_into_assets(target: &str) -> bool {
    let mut rest = target;
    while let Some(after) = rest.strip_prefix("./") {
        rest = after;
    }
    is_under_assets(rest)
}

/// The attachment path a decoded link target names when it is read the way
/// [`find_asset_refs`] reads a reference: one leading `./` dropped, then the
/// lowercase `assets/` prefix and something after it. `None` for any other
/// spelling, which the index does not count as a reference from the root.
pub(crate) fn asset_ref_of_target(target: &str) -> Option<&str> {
    let path = target.strip_prefix("./").unwrap_or(target);
    path.strip_prefix(ASSETS_PREFIX)
        .is_some_and(|rest| !rest.is_empty())
        .then_some(path)
}

/// Whether a relative link target in the engram at the domain-relative
/// `from_path` names a file under the reserved `assets/` folder: written
/// from the domain root (`root_relative_into_assets`), or landing there
/// once resolved against the engram's folder (`../assets/x.md` from
/// `notes/a.md`). An engram never lives there, so a markdown file such a
/// link names is a file, never a note. A link that climbs into a folder
/// named `assets` further down (`../assets/x.md` from `notes/sub/a.md`,
/// which lands on `notes/assets/x.md`) names an engram like any other.
pub fn link_lands_in_assets(from_path: &str, target: &str) -> bool {
    root_relative_into_assets(target)
        || crate::reflection::links::resolve_in_domain(from_path, target)
            .is_some_and(|landed| is_under_assets(&landed))
}

/// Whether a mime is read and served as text rather than as bytes: every
/// `text/*` plus the structured text formats JSON, YAML, TOML and XML.
pub fn is_text_attachment_mime(mime: &str) -> bool {
    mime.starts_with("text/")
        || matches!(
            mime,
            "application/json" | "application/yaml" | "application/toml" | "application/xml"
        )
}

/// Whether a browser renders the mime in place rather than downloading it:
/// images, PDFs and every text mime. Everything else - the office formats -
/// is served as a download.
pub fn is_inline_attachment_mime(mime: &str) -> bool {
    mime.starts_with("image/") || mime == "application/pdf" || is_text_attachment_mime(mime)
}

/// Whether a forward-slashed, domain-relative path sits under the reserved
/// attachment folder, matching the folder name case-insensitively.
///
/// A stored attachment path has exactly one spelling - [`validate_asset_path`]
/// accepts only the lowercase `assets/` - but the *reservation* has to be wider
/// than that spelling: APFS and NTFS resolve `Assets` and `assets` to one
/// directory, so on the two filesystems most people run a folder that differs
/// only in case IS the reserved folder. Every classifier asks this one
/// question (the engine's engram write refusals, the sync walk, the daemon's
/// watcher), so the reservation gives one answer wherever it is asked.
///
/// Only the first segment is examined, so `assets-notes/x.md` and a root
/// `assets.md` are ordinary knowledge, as they should be.
pub fn is_under_assets(rel: &str) -> bool {
    rel.split('/')
        .next()
        .is_some_and(|first| first.eq_ignore_ascii_case(ASSETS_FOLDER))
}

/// The same path with its reserved folder segment folded to the canonical
/// `assets` spelling, or `None` when the path is not under the folder at all.
///
/// Everything after the first segment is left exactly as it was: only the
/// folder's own case is normalized, because that is the only part two spellings
/// of one directory can disagree about.
pub fn canonical_asset_path(rel: &str) -> Option<String> {
    if !is_under_assets(rel) {
        return None;
    }
    Some(match rel.split_once('/') {
        Some((_, rest)) => format!("{ASSETS_PREFIX}{rest}"),
        None => ASSETS_FOLDER.to_string(),
    })
}

/// Why a file under `assets/` gets no attachment row ([`indexed_asset_path`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetSkip {
    /// The `assets` folder is spelled in another letter case, and on this
    /// disk that is a folder of its own.
    OtherCase,
    /// A path rule refused it.
    Path(AssetPathError),
    /// The extension is not on the allowlist.
    Extension,
    /// The file is over [`MAX_ATTACHMENT_BYTES`].
    OverCap,
}

/// The attachment path a file of `size` bytes at the domain-relative `rel`
/// under the domain folder `root` is indexed as, or why it is not: the one
/// rule sync walks `assets/` by, so a count from the disk (verify's skill
/// limits) counts the files the index counts. A folder spelled `Assets` is
/// read as `assets` where the disk folds case (the canonical path then
/// exists) and skipped where it does not. A hidden file, a disallowed
/// extension, a reserved skill file name and a file over the cap are
/// skipped.
pub fn indexed_asset_path(
    root: &std::path::Path,
    rel: &str,
    size: u64,
) -> Result<String, AssetSkip> {
    let rel = match canonical_asset_path(rel) {
        Some(canonical) if canonical != rel => {
            if !root.join(&canonical).exists() {
                return Err(AssetSkip::OtherCase);
            }
            canonical
        }
        _ => rel.to_string(),
    };
    validate_asset_path(&rel).map_err(AssetSkip::Path)?;
    if asset_mime(&rel).is_none() {
        return Err(AssetSkip::Extension);
    }
    if size > MAX_ATTACHMENT_BYTES {
        return Err(AssetSkip::OverCap);
    }
    Ok(rel)
}

/// Why an asset path was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AssetPathError {
    /// The path does not start with the reserved `assets/` prefix.
    #[error("an attachment path must start with `assets/`")]
    NotUnderAssets,
    /// The path holds an empty segment (a doubled or trailing slash).
    #[error("an attachment path must not hold an empty segment")]
    EmptySegment,
    /// The path holds a `.` or `..` segment.
    #[error("an attachment path must not hold a `.` or `..` segment")]
    DotSegment,
    /// A segment starts with `.`, which would hide the file from sync.
    #[error("an attachment path must not hold a segment starting with `.`")]
    HiddenSegment,
    /// The path holds a backslash, a colon, a `#`, a `%`, a space, a
    /// parenthesis or a control character.
    #[error(
        "an attachment path must not hold a backslash, a colon, a `#`, a `%`, a space, a parenthesis or a control character"
    )]
    BadCharacter,
    /// The path is longer than 256 bytes.
    #[error("an attachment path must be at most 256 bytes")]
    TooLong,
    /// The final segment carries no allowlisted extension.
    #[error("an attachment must carry an allowlisted file extension")]
    DisallowedExtension,
    /// The file is `SKILL.md`, `index.md` or `log.md` inside a skill folder
    /// (`assets/skills/<name>/`).
    #[error("SKILL.md, index.md and log.md are reserved inside a skill folder")]
    ReservedSkillFile,
}

/// Why an imported `assets/` file was refused: its path breaks the asset
/// path rules. Named here so every import route reports it in one wording.
pub const ASSET_PATH_REASON: &str = "path is not a valid assets path";
/// Why an imported `assets/` file was refused: its type is not allowed.
pub const ASSET_EXTENSION_REASON: &str = "extension is not an allowed attachment type";
/// Why an imported `assets/` file was refused: it is past the size limit.
pub const ASSET_SIZE_REASON: &str = "attachment exceeds the size limit";
/// Why an imported `assets/` file was refused: it is markdown.
pub const ASSET_MARKDOWN_REASON: &str = "assets entries must be attachments, not markdown";
/// Why an imported `assets/` file was refused: it is `SKILL.md`, `index.md`
/// or `log.md` inside a skill folder.
pub const ASSET_SKILL_RESERVED_REASON: &str =
    "SKILL.md, index.md and log.md are reserved inside a skill folder";

/// Why an imported file at `path` under `assets/`, `len` bytes long, cannot
/// be stored as an attachment, in the words of the constants above, or
/// `None` when it can.
pub fn asset_refusal(path: &str, len: u64) -> Option<&'static str> {
    match validate_asset_path(path) {
        Ok(()) if len > MAX_ATTACHMENT_BYTES => Some(ASSET_SIZE_REASON),
        Ok(()) => None,
        Err(AssetPathError::DisallowedExtension) if path.to_lowercase().ends_with(".md") => {
            Some(ASSET_MARKDOWN_REASON)
        }
        Err(AssetPathError::DisallowedExtension) => Some(ASSET_EXTENSION_REASON),
        Err(AssetPathError::ReservedSkillFile) => Some(ASSET_SKILL_RESERVED_REASON),
        Err(_) => Some(ASSET_PATH_REASON),
    }
}

/// Check a domain-relative attachment path against every rule.
///
/// Asset paths are never slugified - a filename a human recognizes is the
/// point - so validation carries the whole burden: the path starts with
/// `assets/`, uses forward slashes only, holds no empty, `.`, `..` or
/// dot-leading segment, holds no backslash, colon, `#`, `%`, space, parenthesis
/// or control character, is at most 256 bytes, and its final segment carries an
/// allowlisted extension ([`asset_mime`], so a `.md` file passes inside a skill
/// folder `assets/skills/<name>/` and nowhere else). Inside a skill folder the
/// names `SKILL.md`, `index.md` and `log.md` (ASCII case folded) are refused:
/// the first is generated, the other two are OKF reserved names.
///
/// A colon is refused because it is a path separator on some platforms and a
/// drive designator on Windows, so a segment shaped like `C:` would reach the
/// filesystem as something other than the plain relative name it looks like. A
/// `#` is refused because it opens the image formatting fragment a body target
/// may carry; keeping it out of stored paths is what makes that fragment
/// unambiguous.
///
/// A `%` is refused because it opens a percent escape, and a stored path is
/// read back through two layers that decode one: the MCP surface
/// percent-decodes an attachment identifier before it reaches this validator,
/// and the markdown renderer percent-encodes a link target on its way into
/// HTML. A literal `%` therefore makes one file answer to two spellings - the
/// stored `assets/100%.png` and the encoded `assets/100%25.png` - and the
/// scanner, the rail and the sweep would not have to agree about which one is
/// the reference. Keeping `%` out of stored paths is what keeps that question
/// from existing. The body scanner does decode a reference it finds
/// (`find_asset_refs`), which is what lets an encoded link resolve to the file
/// it renders; a stored path still never carries a literal `%`, so decoding a
/// reference can only ever land on one spelling.
///
/// A space and a parenthesis are refused because a markdown link target cannot
/// carry them reliably - a space ends the target and an unbalanced `)` closes
/// the link - so a file named that way risks being unreferenceable, and an
/// attachment no engram can reference must not exist.
pub fn validate_asset_path(path: &str) -> Result<(), AssetPathError> {
    let Some(rest) = path.strip_prefix(ASSETS_PREFIX) else {
        return Err(AssetPathError::NotUnderAssets);
    };
    if path.len() > MAX_ASSET_PATH_BYTES {
        return Err(AssetPathError::TooLong);
    }
    if path.contains('\\')
        || path.contains(':')
        || path.contains('#')
        || path.contains('%')
        || path.contains(' ')
        || path.contains('(')
        || path.contains(')')
        || path.chars().any(char::is_control)
    {
        return Err(AssetPathError::BadCharacter);
    }

    let mut last = "";
    for segment in rest.split('/') {
        if segment.is_empty() {
            return Err(AssetPathError::EmptySegment);
        }
        if segment == "." || segment == ".." {
            return Err(AssetPathError::DotSegment);
        }
        if segment.starts_with('.') {
            return Err(AssetPathError::HiddenSegment);
        }
        last = segment;
    }
    if crate::skill_engram::skill_name_of_asset(path).is_some()
        && RESERVED_SKILL_FILE_NAMES
            .iter()
            .any(|reserved| last.eq_ignore_ascii_case(reserved))
    {
        return Err(AssetPathError::ReservedSkillFile);
    }
    if asset_mime(path).is_none() {
        return Err(AssetPathError::DisallowedExtension);
    }
    Ok(())
}

/// `assets/deck.pptx` as `assets/deck-2.pptx`: the name an attachment takes
/// when the destination already holds a different file under its own.
///
/// The counter goes before the extension rather than after it, so the file
/// keeps the extension its mime and its allowlist decision rest on, and the
/// stem is shortened as far as it has to be for the result to pass
/// [`validate_asset_path`]. A path already at the length ceiling would
/// otherwise grow past it, and since this name is what the links are
/// rewritten to, an invalid one would be a reference rewritten to a path no
/// write can ever accept. `None` when no
/// valid name can be built even with the stem gone, which leaves the
/// attachment uncarried rather than renamed into nowhere.
pub fn suffixed_asset_path(path: &str, attempt: usize) -> Option<String> {
    let (dir, name) = match path.rsplit_once('/') {
        Some((dir, name)) => (format!("{dir}/"), name),
        None => (String::new(), path),
    };
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) => (stem, Some(extension)),
        None => (name, None),
    };
    let mut keep = stem.len();
    loop {
        let candidate = match extension {
            Some(extension) => format!("{dir}{}-{attempt}.{extension}", &stem[..keep]),
            None => format!("{dir}{}-{attempt}", &stem[..keep]),
        };
        if validate_asset_path(&candidate).is_ok() {
            return Some(candidate);
        }
        if keep == 0 {
            return None;
        }
        // One character at a time, never one byte: a stem cut through a
        // multi-byte character would not be a string at all.
        keep -= 1;
        while keep > 0 && !stem.is_char_boundary(keep) {
            keep -= 1;
        }
    }
}

/// The longest stem or extension `clean_asset_segment` keeps, in bytes.
const MAX_CLEAN_PART_BYTES: usize = 100;

/// One part of a name (stem or extension) in the slug rule.
fn slug_part(part: &str) -> String {
    let mut safe = String::with_capacity(part.len());
    let mut dashed = false;
    for c in part.to_lowercase().chars() {
        if c.is_alphabetic() || c.is_numeric() || c == '.' || c == '_' {
            safe.push(c);
            dashed = false;
        } else if !dashed {
            safe.push('-');
            dashed = true;
        } else {
            continue;
        }
        // A literal `-` kept from the name also collapses with a neighbour.
        if c == '-' {
            dashed = true;
        }
    }
    let mut kept = String::new();
    for c in safe.chars() {
        if kept.len() + c.len_utf8() > MAX_CLEAN_PART_BYTES {
            break;
        }
        kept.push(c);
    }
    kept.trim_start_matches(['.', '-'])
        .trim_end_matches(['.', '-'])
        .to_string()
}

/// One file name as a segment `validate_asset_path` accepts: lowercase, every
/// run of characters other than letters, digits, `.`, `_` and `-` turned into
/// one `-`, leading dots and dashes and trailing dots and dashes dropped, the
/// extension (after the last dot, never a leading one) lowercased, and the
/// stem and the extension each capped at 100 bytes. `None` when nothing is
/// left of the stem.
///
/// This is the Rust twin of `sanitizeAttachmentName` in
/// `fluid/src/api/files.ts`, so a file named by an upload and by an import
/// comes out the same; keep the two in step. The one difference: Fluid names
/// a stem with nothing keepable `attachment`, this answers `None` and lets
/// the caller choose.
pub fn clean_asset_segment(name: &str) -> Option<String> {
    let trimmed = name.trim();
    let (stem, extension) = match trimmed.rfind('.') {
        Some(dot) if dot > 0 => (&trimmed[..dot], slug_part(&trimmed[dot + 1..])),
        _ => (trimmed, String::new()),
    };
    let stem = slug_part(stem);
    if stem.is_empty() {
        return None;
    }
    Some(if extension.is_empty() {
        stem
    } else {
        format!("{stem}.{extension}")
    })
}

/// The distinct `assets/` targets an Engram body references, in order of first
/// appearance.
///
/// Both markdown forms count: `![alt](assets/shot.png)` images and
/// `[text](assets/deck.pdf)` links. A leading `./` is stripped, a title clause
/// after the target (`(assets/x.png "Q3")`) is dropped, and fenced code blocks
/// are skipped so an example in a snippet never counts as a reference. A target
/// carrying a scheme or a leading `/` addresses something outside the domain
/// and is ignored, which the `assets/` prefix test already decides.
///
/// A target is percent-decoded before any of that is read off it, so
/// `assets/caf%C3%A9.png` claims `assets/café.png` and an encoded `%23` opens
/// a fragment; a malformed escape or a sequence that is not valid UTF-8 leaves
/// the target raw. That is the rule Fluid's scanner follows, and the two agree
/// so a reference the page renders is never reported as unreferenced.
///
/// A trailing `#fragment` is stripped: an image formatting directive
/// (`assets/pic.png#right,w=50%`) is a rendering instruction, not part of the
/// path, so it resolves and dedupes as `assets/pic.png`. Since a stored asset
/// path can never hold a `#`, the first one always opens the fragment. A target
/// that is nothing but the prefix once the fragment is gone (`assets/#left`)
/// names no file and is dropped.
pub fn find_asset_refs(body: &str) -> Vec<String> {
    link_targets(body)
        .into_iter()
        .filter(|target| {
            target
                .strip_prefix(ASSETS_PREFIX)
                .is_some_and(|rest| !rest.is_empty())
        })
        .collect()
}

/// Every distinct link target of a markdown body outside fenced code, in
/// order of first appearance, read the way [`find_asset_refs`] reads one.
/// The one target scan: engram attachments and every other kind of document
/// read their references off it.
pub(crate) fn link_targets(body: &str) -> Vec<String> {
    let mut refs: Vec<String> = Vec::new();
    // A fence opens on a marker of at least three backticks or tildes and
    // closes only on the same character repeated at least as many times, the
    // rule the rest of the crate reads fences by. A plain toggle would treat a
    // shorter marker inside a longer fence as a close, which both leaks a
    // fenced reference and drops the genuine ones after the true close.
    let mut fence = crate::parse::FenceTracker::new();
    for line in body.lines() {
        let text = line.trim_end_matches('\r');
        if fence.in_fence(text) {
            continue;
        }
        for target in line_link_targets(line) {
            if !refs.contains(&target) {
                refs.push(target);
            }
        }
    }
    refs
}

/// One hex digit of a percent escape, or `None` for anything else.
fn hex_nibble(byte: Option<&u8>) -> Option<u8> {
    let byte = *byte?;
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Percent-decode a link target the way a browser's `decodeURIComponent`
/// does: `%XX` hex pairs become bytes, the result must be valid UTF-8, and
/// any malformed escape or invalid sequence leaves the target untouched -
/// the same catch-and-keep fallback Fluid's `decodeTarget` uses, so the two
/// scanners read one spelling.
pub(crate) fn percent_decode_target(target: &str) -> String {
    // The common case by far: nothing to decode, so the target allocates once
    // as a whole instead of being pushed back together byte by byte.
    if !target.contains('%') {
        return target.to_string();
    }
    let bytes = target.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            // Both digits must be plain ASCII hex. A parse would also accept a
            // sign (`%+A`), which `decodeURIComponent` throws on, so the pair
            // is read nibble by nibble instead.
            let (Some(hi), Some(lo)) = (hex_nibble(bytes.get(i + 1)), hex_nibble(bytes.get(i + 2)))
            else {
                return target.to_string();
            };
            out.push(hi * 16 + lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    match String::from_utf8(out) {
        Ok(decoded) => decoded,
        Err(_) => target.to_string(),
    }
}

/// Every link target on one line, in order, duplicates included: decoded,
/// without a leading `./`, a title clause or a `#fragment`; an empty target,
/// a bare fragment, is dropped.
fn line_link_targets(line: &str) -> Vec<String> {
    let bytes = line.as_bytes();
    let mut targets = Vec::new();
    let mut idx = 0;
    while let Some(hit) = line[idx..].find("](") {
        let open = idx + hit + 2;
        // Markdown allows balanced parentheses inside a destination, so the
        // closing one is the depth-zero `)`, not the first.
        let mut depth = 1usize;
        let mut end = None;
        for (offset, byte) in bytes[open..].iter().enumerate() {
            match byte {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(open + offset);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        idx = end + 1;
        // Only an ASCII space or control character ends the target
        // (`ends_destination`), so a U+3000 in a file name stays in it.
        let inside = line[open..end].trim_matches(crate::reflection::links::ends_destination);
        let target = inside
            .split(crate::reflection::links::ends_destination)
            .next()
            .unwrap_or("");
        // The whole target decodes before anything is read off it, the order
        // Fluid's scanner uses: an encoded `%23` becomes a real `#` and then
        // opens the formatting fragment, an encoded prefix becomes `assets/`.
        let target = percent_decode_target(target);
        let target = target.strip_prefix("./").unwrap_or(&target);
        // An image formatting fragment is a rendering directive, not part of
        // the path, so it never reaches a reference. `#` cannot occur inside a
        // stored asset path, so the first one always opens the fragment.
        let target = match target.split_once('#') {
            Some((path, _)) => path,
            None => target,
        };
        if !target.is_empty() {
            targets.push(target.to_string());
        }
    }
    targets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_suffixed_name_stays_a_valid_attachment_path() {
        assert_eq!(
            suffixed_asset_path("assets/shot.png", 2).unwrap(),
            "assets/shot-2.png"
        );
        assert_eq!(
            suffixed_asset_path("assets/notes/deck.pptx", 3).unwrap(),
            "assets/notes/deck-3.pptx"
        );

        // At the 256 byte ceiling the stem gives way, never the extension:
        // the name has to stay one a write will accept, because the engram's
        // references are rewritten to it.
        let at_cap = format!("assets/{}.png", "a".repeat(245));
        assert_eq!(at_cap.len(), 256);
        let suffixed = suffixed_asset_path(&at_cap, 2).unwrap();
        assert_eq!(suffixed, format!("assets/{}-2.png", "a".repeat(243)));
        assert!(validate_asset_path(&suffixed).is_ok());
        let long_suffix = suffixed_asset_path(&at_cap, 100).unwrap();
        assert!(validate_asset_path(&long_suffix).is_ok());

        // A multi-byte stem is cut on character boundaries, not byte ones:
        // 255 bytes of path with a two-byte stem character, where `-2` no
        // longer fits and exactly one character has to go.
        let wide = format!("assets/{}.png", "é".repeat(122));
        assert_eq!(wide.len(), 255);
        let cut = suffixed_asset_path(&wide, 2).unwrap();
        assert!(validate_asset_path(&cut).is_ok());
        assert_eq!(cut, format!("assets/{}-2.png", "é".repeat(121)));

        // And a path with no room left at all is refused rather than
        // rewritten into something no write would take.
        let hopeless = format!("assets/{}/x.png", "d".repeat(246));
        assert!(suffixed_asset_path(&hopeless, 2).is_none());
    }

    #[test]
    fn clean_asset_segment_follows_the_slug_rule() {
        let cases = [
            ("Q3 report (final).PDF", Some("q3-report-final.pdf")),
            ("page 3.png", Some("page-3.png")),
            (".hidden.png", Some("hidden.png")),
            ("100%.pdf", Some("100.pdf")),
            ("###", None),
            ("café.png", Some("café.png")),
            // Combining marks are letters of their script, as in Fluid.
            ("हिंदी नोट.png", Some("हिंदी-नोट.png")),
        ];
        for (input, want) in cases {
            assert_eq!(clean_asset_segment(input).as_deref(), want, "{input}");
        }
    }

    #[test]
    fn clean_asset_segment_results_are_valid_asset_paths() {
        for input in [
            "Q3 report (final).PDF",
            "page 3.png",
            ".hidden.png",
            "100%.pdf",
            "café.png",
            "R&D #1.png",
            "a:b\\c.jpg",
        ] {
            let s = clean_asset_segment(input).unwrap();
            assert_eq!(validate_asset_path(&format!("assets/x/{s}")), Ok(()), "{s}");
        }
    }

    #[test]
    fn clean_asset_segment_caps_the_stem_at_100_bytes() {
        let s = clean_asset_segment(&format!("{}.png", "é".repeat(80))).unwrap();
        assert_eq!(s, format!("{}.png", "é".repeat(50)));
    }

    /// Every extension the specification allowlists, with the exact mime the
    /// server must serve it under.
    const SPEC_TABLE: &[(&str, &str)] = &[
        ("png", "image/png"),
        ("jpg", "image/jpeg"),
        ("jpeg", "image/jpeg"),
        ("gif", "image/gif"),
        ("webp", "image/webp"),
        ("svg", "image/svg+xml"),
        ("pdf", "application/pdf"),
        (
            "pptx",
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        ),
        ("odp", "application/vnd.oasis.opendocument.presentation"),
        (
            "docx",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ),
        ("odt", "application/vnd.oasis.opendocument.text"),
        (
            "xlsx",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        ),
        ("ods", "application/vnd.oasis.opendocument.spreadsheet"),
        ("txt", "text/plain"),
        ("csv", "text/csv"),
        ("json", "application/json"),
        ("log", "text/plain"),
        ("yaml", "application/yaml"),
        ("yml", "application/yaml"),
        ("toml", "application/toml"),
        ("xml", "application/xml"),
        ("sh", "text/plain"),
        ("bash", "text/plain"),
        ("zsh", "text/plain"),
        ("ps1", "text/plain"),
        ("py", "text/plain"),
        ("js", "text/plain"),
        ("mjs", "text/plain"),
        ("ts", "text/plain"),
        ("rb", "text/plain"),
        ("pl", "text/plain"),
        ("lua", "text/plain"),
        ("sql", "text/plain"),
        ("html", "text/plain"),
        ("css", "text/plain"),
        ("jinja", "text/plain"),
        ("j2", "text/plain"),
        ("tmpl", "text/plain"),
        ("ini", "text/plain"),
        ("cfg", "text/plain"),
    ];

    #[test]
    fn every_allowlisted_extension_maps_to_its_mime() {
        for (extension, mime) in SPEC_TABLE {
            assert_eq!(
                attachment_mime(&format!("file.{extension}")),
                Some(*mime),
                "extension {extension}"
            );
        }
    }

    #[test]
    fn extension_matching_is_case_insensitive() {
        assert_eq!(
            attachment_mime("Deck.PPTX"),
            Some("application/vnd.openxmlformats-officedocument.presentationml.presentation")
        );
        assert_eq!(attachment_mime("Shot.PNG"), Some("image/png"));
    }

    #[test]
    fn markdown_and_unlisted_extensions_are_not_attachments() {
        assert_eq!(attachment_mime("x.md"), None);
        assert_eq!(attachment_mime("x.exe"), None);
        assert_eq!(attachment_mime("noextension"), None);
    }

    #[test]
    fn script_and_markup_types_are_plain_text() {
        for ext in [
            "sh", "bash", "zsh", "ps1", "py", "js", "mjs", "ts", "rb", "pl", "lua", "sql", "html",
            "css", "jinja", "j2", "tmpl", "ini", "cfg",
        ] {
            assert_eq!(
                attachment_mime(&format!("f.{ext}")),
                Some("text/plain"),
                "{ext}"
            );
        }
        assert_eq!(attachment_mime("env.example"), None);
    }

    #[test]
    fn markdown_is_an_attachment_only_inside_a_skill_folder() {
        assert_eq!(
            asset_mime("assets/skills/n/references/guide.md"),
            Some("text/markdown")
        );
        assert_eq!(
            validate_asset_path("assets/skills/n/references/guide.md"),
            Ok(())
        );
        assert_eq!(
            validate_asset_path("assets/notes.md"),
            Err(AssetPathError::DisallowedExtension)
        );
        // No skill name segment.
        assert_eq!(
            validate_asset_path("assets/skills/guide.md"),
            Err(AssetPathError::DisallowedExtension)
        );
        assert_eq!(
            asset_refusal("assets/notes.md", 1),
            Some(ASSET_MARKDOWN_REASON)
        );
        assert_eq!(attachment_mime("x.md"), None);
        // Every other file keeps the name's mime, in or out of a skill folder.
        assert_eq!(asset_mime("assets/skills/n/run.sh"), Some("text/plain"));
        assert_eq!(asset_mime("assets/shot.png"), Some("image/png"));
        assert_eq!(asset_mime("assets/notes.md"), None);
        assert_eq!(asset_mime("notes/guide.md"), None);
    }

    #[test]
    fn reserved_names_inside_a_skill_folder_are_refused() {
        for p in [
            "assets/skills/n/SKILL.md",
            "assets/skills/n/skill.md",
            "assets/skills/n/ref/index.md",
            "assets/skills/n/log.md",
        ] {
            assert_eq!(
                validate_asset_path(p),
                Err(AssetPathError::ReservedSkillFile),
                "{p}"
            );
            assert_eq!(
                asset_refusal(p, 1),
                Some(ASSET_SKILL_RESERVED_REASON),
                "{p}"
            );
        }
        // Outside a skill folder the names are plain markdown, refused as such.
        assert_eq!(
            validate_asset_path("assets/SKILL.md"),
            Err(AssetPathError::DisallowedExtension)
        );
    }

    #[test]
    fn a_link_into_assets_is_read_from_the_root_or_resolved_from_the_engram() {
        // Written from the root: a file link from any folder.
        assert!(root_relative_into_assets("assets/skills/n/a.md"));
        assert!(root_relative_into_assets("./Assets/x.md"));
        assert!(!root_relative_into_assets("../assets/skills/n/a.md"));
        assert!(!root_relative_into_assets("notes/assets/x.md"));
        assert!(link_lands_in_assets("notes/sub/a.md", "assets/x.md"));
        // Climbing: decided by where it lands.
        assert!(link_lands_in_assets(
            "agent-skills/n.md",
            "../assets/skills/n/a.md"
        ));
        assert!(!link_lands_in_assets("a/b.md", "./../../Assets/x.md"));
        assert!(link_lands_in_assets("a/b/c.md", "./../../Assets/x.md"));
        assert!(!link_lands_in_assets("notes/sub/a.md", "../assets/x.md"));
        assert!(!link_lands_in_assets("notes/a.md", "assets-old/x.md"));
        assert!(!link_lands_in_assets("a.md", "notes/assets/x.md"));
        assert!(!link_lands_in_assets("notes/a.md", "../notes/x.md"));
    }

    #[test]
    fn text_mimes_are_the_structured_ones_plus_every_text_type() {
        assert!(is_text_attachment_mime("text/plain"));
        assert!(is_text_attachment_mime("text/csv"));
        assert!(is_text_attachment_mime("application/json"));
        assert!(is_text_attachment_mime("application/yaml"));
        assert!(is_text_attachment_mime("application/toml"));
        assert!(is_text_attachment_mime("application/xml"));
        assert!(!is_text_attachment_mime("image/png"));
        assert!(!is_text_attachment_mime("application/pdf"));
    }

    #[test]
    fn inline_mimes_are_images_pdfs_and_text_and_office_formats_download() {
        assert!(is_inline_attachment_mime("image/png"));
        assert!(is_inline_attachment_mime("image/svg+xml"));
        assert!(is_inline_attachment_mime("application/pdf"));
        assert!(is_inline_attachment_mime("text/plain"));
        assert!(is_inline_attachment_mime("application/json"));
        assert!(!is_inline_attachment_mime(
            "application/vnd.openxmlformats-officedocument.presentationml.presentation"
        ));
        assert!(!is_inline_attachment_mime(
            "application/vnd.oasis.opendocument.text"
        ));
    }

    #[test]
    fn the_reserved_folder_is_recognized_whatever_its_case() {
        assert!(is_under_assets("assets/shot.png"));
        assert!(is_under_assets("Assets/shot.png"));
        assert!(is_under_assets("ASSETS/deep/deck.pdf"));
        assert!(is_under_assets("assets"));
        // Only the first segment, so a neighbour and a file are ordinary.
        assert!(!is_under_assets("assets-notes/x.md"));
        assert!(!is_under_assets("assets.md"));
        assert!(!is_under_assets("notes/assets/x.png"));
        assert!(!is_under_assets(""));
    }

    #[test]
    fn folding_a_path_touches_the_folder_segment_and_nothing_else() {
        assert_eq!(
            canonical_asset_path("Assets/Deep/Shot.PNG").as_deref(),
            Some("assets/Deep/Shot.PNG")
        );
        assert_eq!(
            canonical_asset_path("assets/shot.png").as_deref(),
            Some("assets/shot.png")
        );
        assert_eq!(canonical_asset_path("ASSETS").as_deref(), Some("assets"));
        assert_eq!(canonical_asset_path("notes/shot.png"), None);
    }

    #[test]
    fn a_nested_allowlisted_path_is_accepted() {
        assert_eq!(validate_asset_path("assets/a/b.png"), Ok(()));
        assert_eq!(validate_asset_path("assets/deck.pdf"), Ok(()));
    }

    #[test]
    fn each_refused_path_names_its_reason() {
        assert_eq!(
            validate_asset_path("notes/a.png"),
            Err(AssetPathError::NotUnderAssets)
        );
        assert_eq!(
            validate_asset_path("assets/../x.png"),
            Err(AssetPathError::DotSegment)
        );
        assert_eq!(
            validate_asset_path("assets/.hidden/x.png"),
            Err(AssetPathError::HiddenSegment)
        );
        assert_eq!(
            validate_asset_path("assets//x.png"),
            Err(AssetPathError::EmptySegment)
        );
        assert_eq!(
            validate_asset_path("assets/x.exe"),
            Err(AssetPathError::DisallowedExtension)
        );
        assert_eq!(
            validate_asset_path("assets/a\\b.png"),
            Err(AssetPathError::BadCharacter)
        );
        let long = format!("assets/{}.png", "a".repeat(300));
        assert!(long.len() > 300);
        assert_eq!(validate_asset_path(&long), Err(AssetPathError::TooLong));
    }

    #[test]
    fn the_scanner_returns_distinct_relative_targets_in_body_order() {
        let body = "\
![d](assets/flow.png)\n\
\n\
[deck](./assets/deck.pdf \"Q3\")\n\
\n\
Again: ![d](assets/flow.png)\n\
\n\
[ext](https://e/x.png) and [abs](/assets/x.png)\n\
\n\
```\n\
![f](assets/fenced.png)\n\
```\n";
        assert_eq!(
            find_asset_refs(body),
            vec!["assets/flow.png".to_string(), "assets/deck.pdf".to_string()]
        );
    }

    #[test]
    fn a_longer_fence_closes_only_on_a_marker_at_least_as_long() {
        // The inner three-backtick line is content, not a close, so the
        // reference beside it stays fenced; the reference after the true
        // four-backtick close is a genuine one and must be found.
        let body = "\
````\n\
```\n\
![y](assets/fenced.png)\n\
````\n\
\n\
![x](assets/real.png)\n";
        assert_eq!(find_asset_refs(body), vec!["assets/real.png".to_string()]);
    }

    #[test]
    fn an_image_format_fragment_is_stripped_and_dedupes_with_the_bare_path() {
        let body = "\
![x](assets/a.png#right,w=50%)\n\
\n\
![x again](assets/a.png)\n\
\n\
[deck](assets/deck.pdf#center)\n";
        assert_eq!(
            find_asset_refs(body),
            vec!["assets/a.png".to_string(), "assets/deck.pdf".to_string()]
        );
    }

    /// Only an ASCII space or control character ends a target, so an
    /// attachment whose name holds a U+3000 or U+00A0 (which
    /// [`validate_asset_path`] accepts) is referenced by its whole name.
    #[test]
    fn a_unicode_space_in_a_target_is_part_of_it() {
        assert_eq!(
            find_asset_refs("![x](assets/a\u{3000}b.png) [d](assets/c\u{a0}d.pdf \"T\")"),
            vec![
                "assets/a\u{3000}b.png".to_string(),
                "assets/c\u{a0}d.pdf".to_string()
            ]
        );
        assert_eq!(validate_asset_path("assets/a\u{3000}b.png"), Ok(()));
    }

    #[test]
    fn a_target_that_is_only_a_fragment_is_not_a_reference() {
        assert_eq!(find_asset_refs("![x](assets/#left)"), Vec::<String>::new());
        assert_eq!(find_asset_refs("![x](assets/#)"), Vec::<String>::new());
    }

    /// `decodeURIComponent` throws on an escape whose digits are not both plain
    /// hex, and on a `%` with fewer than two characters behind it, so both
    /// leave the target raw here too. A signed pair (`%+A`) is the one an
    /// integer parse would have accepted and the browser does not.
    #[test]
    fn an_escape_that_is_not_two_hex_digits_leaves_the_target_raw() {
        assert_eq!(
            find_asset_refs("![x](assets/bad%+Aname.png)"),
            vec!["assets/bad%+Aname.png".to_string()]
        );
        assert_eq!(
            find_asset_refs("![x](assets/trailing.png%4)"),
            vec!["assets/trailing.png%4".to_string()]
        );
    }

    #[test]
    fn a_colon_in_a_segment_is_refused() {
        assert_eq!(
            validate_asset_path("assets/C:/Users/x.png"),
            Err(AssetPathError::BadCharacter)
        );
        assert_eq!(
            validate_asset_path("assets/a:b.png"),
            Err(AssetPathError::BadCharacter)
        );
    }

    #[test]
    fn a_hash_in_a_path_is_refused() {
        assert_eq!(
            validate_asset_path("assets/a#b.png"),
            Err(AssetPathError::BadCharacter)
        );
    }

    /// A `%` is refused because two layers decode one on the way back: the MCP
    /// surface percent-decodes an identifier before it reaches this validator,
    /// and the markdown renderer percent-encodes a link target on its way into
    /// HTML. Both spellings below would otherwise name the same file, and no
    /// surface would be wrong to pick either.
    #[test]
    fn a_percent_in_a_path_is_refused() {
        assert_eq!(
            validate_asset_path("assets/100%.png"),
            Err(AssetPathError::BadCharacter)
        );
        assert_eq!(
            validate_asset_path("assets/100%25.png"),
            Err(AssetPathError::BadCharacter)
        );
        assert_eq!(
            validate_asset_path("assets/%2e%2e/x.png"),
            Err(AssetPathError::BadCharacter)
        );
    }

    /// A space and a parenthesis are refused because a markdown link target
    /// cannot carry them reliably, so a file named that way risks being
    /// unreferenceable - and the specification's invariant is that an
    /// attachment no engram can reference must not exist.
    ///
    /// The scanner assertions below are the evidence rather than decoration:
    /// they show what the reference to such a file actually resolves to, which
    /// in both cases is a different path that does not exist. The parenthesis
    /// class is refused whole rather than by half - [`find_asset_refs`] does
    /// track balanced pairs, so `shot(1).png` happens to survive - because a
    /// rule a person can hold ("no parentheses") beats one that depends on
    /// whether the other one is there.
    #[test]
    fn a_space_or_a_parenthesis_in_a_path_is_refused() {
        assert_eq!(
            validate_asset_path("assets/Q3 report.pdf"),
            Err(AssetPathError::BadCharacter)
        );
        assert_eq!(
            validate_asset_path("assets/shot(1).png"),
            Err(AssetPathError::BadCharacter)
        );
        assert_eq!(
            validate_asset_path("assets/deck).pdf"),
            Err(AssetPathError::BadCharacter)
        );

        // A space ends the target, so a reference to `assets/Q3 report.pdf`
        // resolves as `assets/Q3`; an unbalanced `)` closes the link, so a
        // reference to `assets/deck).pdf` resolves as `assets/deck`. Neither
        // names the file, and neither would validate.
        assert_eq!(
            find_asset_refs("[q](assets/Q3 report.pdf)"),
            vec!["assets/Q3".to_string()]
        );
        assert_eq!(
            find_asset_refs("[d](assets/deck).pdf)"),
            vec!["assets/deck".to_string()]
        );
        assert!(validate_asset_path("assets/Q3").is_err());
        assert!(validate_asset_path("assets/deck").is_err());
    }

    #[test]
    fn a_body_with_no_references_yields_nothing() {
        assert_eq!(
            find_asset_refs("plain prose, no links"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn link_targets_are_every_target_outside_fences_decoded_once() {
        let body = "![a](assets/a.png#right) [b](../peer.md \"Title\") [c](./assets/a.png)\n```\n[d](x.md)\n```\n[e](#top) [f](caf%C3%A9.md)\n";
        assert_eq!(
            link_targets(body),
            ["assets/a.png", "../peer.md", "café.md"]
        );
        assert_eq!(
            find_asset_refs(body),
            ["assets/a.png"],
            "the engram scan is a filter over it"
        );
    }
}

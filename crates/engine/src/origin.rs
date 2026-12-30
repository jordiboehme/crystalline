//! Pure helpers for GitHub-origin collaboration, factored out of
//! [`crate::engine::Engine`] so its `origin_add`, `origin_update`,
//! `origin_status`, `origin_share`, `origin_share_preview`, `origin_withdraw`
//! and `origin_resolve` methods stay orchestration-only: everything here is a
//! free function over plain data, with no access to `Engine`'s private state,
//! mirroring how [`crate::settings`] operates on
//! [`crystalline_core::config::GlobalConfig`] rather than reaching into the
//! engine itself.
//!
//! Nothing here talks to GitHub or the token store; that is
//! `crystalline_remote::ops` and `crystalline_remote::token`'s job. This
//! module only shapes the inputs (a default domain name, a default folder, a
//! token-store host key, a validated conflict resolution) and the outputs
//! (aggregate JSON) around those calls.
//!
//! Three things here read the working tree. A share plan says who last wrote
//! each changed file (`last_author`), which is a line of the file's own
//! frontmatter and nowhere else; it is a read of files the plan already names,
//! and every failure of it is an absent author rather than a failed plan.
//! [`unshared_work`] walks a team domain's tree against its base snapshot to
//! answer "what does this domain owe its origin, and since when" offline, which
//! the sweep, the owned-changes enrichment and the Stop hook all ask.
//! `local_change_detail` walks the same tree to answer the other half of that
//! question, "which files, and what happened to each", for the caller that asks
//! a status for detail rather than a count. None of the three touches the
//! network.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crystalline_core::time::{self, Day, Stamp};
use crystalline_remote::RemoteError;
use crystalline_remote::changes::{LocalChange, LocalChanges};
use crystalline_remote::digests::Digests;
use crystalline_remote::ops::{self, OriginStatusReport, ProposeOutcome, PullReport};
use crystalline_remote::state::{DirectRefusal, OriginState, ProposalStatus};
use serde_json::{Value, json};

use crate::engine::{DraftConflict, EngineError};
use crate::poller::DomainPollOutcome;

/// The domain name `origin_add` uses when the caller does not supply one: the
/// repository's own name segment (the part after the last `/`), run through
/// the same slug rules a permalink uses, falling back to `domain`, and
/// suffixed when the result is not a valid domain name (a repository called
/// `CON` becomes `con-2`).
pub(crate) fn default_domain_name(repo: &str) -> String {
    crystalline_core::config::registration::default_repo_domain_name(repo)
}

/// The domain folder a domain-creating call uses when the caller does not
/// supply one: `<root>/<domain>`, where `root` is the configured domains root
/// (`GlobalConfig::domains_root`, `~/.crystalline` by default). Kept a
/// free function over the already-resolved root so both `origin_add`, the
/// local-domain path and the standalone CLI's `domain add` (which has no
/// engine to call into) share one placement rule. Public (re-exported from
/// the crate root) for that last caller.
pub fn default_domain_folder(root: &Path, domain: &str) -> PathBuf {
    root.join(domain)
}

/// Parses an origin spec of the form `owner/repo[/subpath...]` into
/// `(owner/repo, subpath)`: the first segment is the owner, the second the
/// repository name and everything after the second `/` (if any) is the
/// subpath within the repository the team domain roots at. The error text is
/// deliberately subject-free ("must look like ...") so a caller can prefix its
/// own framing: `--origin` for the CLI flag, the offending variable name for
/// the environment overlay.
pub fn parse_origin_spec(spec: &str) -> Result<(String, Option<String>), String> {
    let mut parts = spec.splitn(3, '/');
    let owner = parts.next().filter(|s| !s.is_empty());
    let repo = parts.next().filter(|s| !s.is_empty());
    let (owner, repo) = match (owner, repo) {
        (Some(o), Some(r)) => (o, r),
        _ => {
            return Err(format!(
                "must look like owner/repo or owner/repo/subpath, got '{spec}'"
            ));
        }
    };
    let subpath = parts.next().filter(|s| !s.is_empty()).map(str::to_string);
    Ok((format!("{owner}/{repo}"), subpath))
}

/// Derives the token-store host key from `github.api_url`: `None` (the
/// GitHub.com account) when the api url is absent or is the default
/// `https://api.github.com`, or the bare Enterprise Server host otherwise.
///
/// Mirrors exactly the derivation `crystalline connect github --host <HOST>`
/// uses to decide where to save a token (`https://HOST/api/v3` as the api
/// url, then this same stripping), so a token saved for a given host is found
/// again by an engine operation reading `github.api_url` back from config.
pub(crate) fn token_host(api_url: Option<&str>) -> Option<String> {
    let auth_base = crystalline_remote::github::auth::auth_base(api_url);
    let bare = auth_base
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    if bare == "github.com" {
        None
    } else {
        Some(bare.to_string())
    }
}

/// Shapes one domain's [`PullReport`] into `origin_update`'s per-domain
/// aggregate entry: `{ domain, up_to_date, applied, merged, conflicts,
/// proposals, skipped_large, re_baselined }`. `proposals` is the caller's
/// already-joined view of `report.proposals` (see
/// [`proposal_transitions_json`]), each entry carrying the proposal's url and
/// title alongside its number and new status, rather than the bare
/// `(number, status)` pair `PullReport` itself carries.
pub(crate) fn pull_report_json(domain: &str, report: &PullReport, proposals: Vec<Value>) -> Value {
    json!({
        "domain": domain,
        "up_to_date": report.up_to_date,
        "applied": report.applied,
        "merged": report.merged,
        "conflicts": report.conflicts,
        "proposals": proposals,
        "skipped_large": report.skipped_large,
        "re_baselined": report.re_baselined,
    })
}

/// Joins `origin_update`'s proposal transitions (each a bare `(number,
/// status)` pair from [`PullReport::proposals`]) against `state`'s own
/// records to attach the url and title a human needs to actually open the
/// proposal: a still-open or declined transition is found in
/// `state.proposals`, a just-merged one has already moved to
/// `state.history` by the time `ops::pull` returns and saves. `state` is
/// `None` when the post-pull state could not be reloaded at all; a
/// transition with no match anywhere (should not happen, but is not fatal)
/// degrades to number and status only, with `url` and `title` left `null`,
/// never an error.
pub(crate) fn proposal_transitions_json(
    transitions: &[(u64, ProposalStatus)],
    state: Option<&OriginState>,
) -> Vec<Value> {
    transitions
        .iter()
        .map(|(number, status)| {
            let found = state.and_then(|s| {
                s.proposals
                    .iter()
                    .chain(s.history.iter())
                    .find(|p| p.number == *number)
            });
            json!({
                "number": number,
                "status": status,
                "url": found.map(|p| p.url.clone()),
                "title": found.map(|p| p.title.clone()),
            })
        })
        .collect()
}

/// The recorded refusal a status shows its caller: the one recorded for
/// `viewer`, the login the caller's shares go out on, and only while the
/// domain shares directly. A refusal is a fact about one person, so another
/// login's never shows; `None` for `viewer` is a caller whose login could not
/// be resolved, who is shown none. On a `sharing: proposal` domain a refusal
/// means nothing for anyone, and the next share there clears it.
pub(crate) fn viewer_refusal<'r>(
    report: &'r OriginStatusReport,
    viewer: Option<Option<&str>>,
    sharing: crystalline_core::Sharing,
) -> Option<&'r DirectRefusal> {
    if sharing != crystalline_core::Sharing::Direct {
        return None;
    }
    let login = viewer?;
    report
        .direct_refused
        .iter()
        .find(|refusal| refusal.login.as_deref() == login)
}

/// Shapes one domain's [`OriginStatusReport`] into `origin_status`'s
/// per-domain entry: `{ domain, repo, branch, base_commit, behind,
/// local_changes, skipped_large, open_proposals, declined_proposals,
/// merged_unconsumed, conflicts, last_checked, probe_error, stack_number,
/// stack_wedged, repair_pending, stack_link_pending, direct_shares }`. `probe_error` carries the live
/// probe's own error message, verbatim, when the probe failed for a
/// transport reason (offline, rate limited, an expired connection) and the
/// report was produced by retrying with no probe at all; `null` when the
/// probe succeeded or was never attempted (no connection).
///
/// Each open proposal travels as its full record (review feedback included)
/// decorated with `amended_upstream`: true when the live branch head no
/// longer matches the recorded one, so the caller can say a reviewer moved
/// the branch without a second round trip. It is false for every proposal
/// when the live list was not consulted at all (offline, or a failed list).
///
/// `merged_unconsumed` names, by number, the proposals a probe found merged
/// upstream that this domain has not pulled in yet. They stand in neither
/// list - a merged record is no longer open and was never declined - and the
/// key is emitted always, an empty list rather than an absent one, so a reader
/// never has to tell "nothing merged" from "this build does not report it".
///
/// The four stack keys name where the domain's chain stands: `stack_number`
/// (the chain's number on the forge, `null` when nothing is stacked),
/// `stack_wedged` (Declined layers still carrying open layers above them, an
/// empty list when the chain is sound), and the two debts a caller can act on
/// by sharing or checking status again, `repair_pending` and
/// `stack_link_pending`. All four are always present, quiet rather than
/// absent off the stacked path, so one reader handles either path.
///
/// `direct_shares` names the commits this machine put straight on the branch,
/// newest first, without their file lists: a domain that shares directly has
/// no proposal record to read its own history off, and the file list belongs
/// to the commit rather than to a status glance.
///
/// `direct_refused` names `refusal`, the caller's own recorded refusal of a
/// direct commit (see [`viewer_refusal`]), with the line to show, and is
/// `null` when there is none.
///
/// `kept_branches` names share branches Crystalline keeps upstream (merged,
/// declined or withdrawn shares), each with why it was retired, what kept it
/// and the sentence to show; always present, empty when nothing is kept.
///
/// `detail` is the one key here that is opt-in: `local_changes` stays the bare
/// count it has always been, and only a caller that asked for the file list
/// pays for it (see [`local_change_detail`] for its shape). `None` leaves the
/// key out altogether, so a payload nobody asked detail of is exactly the
/// payload it was before.
pub(crate) fn status_report_json(
    domain: &str,
    report: &OriginStatusReport,
    probe_error: Option<String>,
    detail: Option<Value>,
    refusal: Option<&DirectRefusal>,
) -> Value {
    let open: Vec<Value> = report
        .open_proposals
        .iter()
        .map(|p| {
            let mut v = serde_json::to_value(p).expect("a proposal serializes");
            v["amended_upstream"] = json!(report.amended_upstream.contains(&p.number));
            v
        })
        .collect();
    let mut value = json!({
        "domain": domain,
        "repo": report.repo,
        "branch": report.branch,
        "base_commit": report.base_commit,
        "behind": report.behind,
        "local_changes": report.local_changes,
        "skipped_large": report.skipped_large,
        "open_proposals": open,
        "declined_proposals": report.declined_proposals,
        "merged_unconsumed": report.merged_unconsumed,
        "conflicts": report.conflicts,
        "last_checked": report.last_checked.map(time::serde::stamp_json),
        "probe_error": probe_error,
        "stack_number": report.stack_number,
        "stack_wedged": report.stack_wedged,
        "repair_pending": report.repair_pending,
        "stack_link_pending": report.stack_link_pending,
        "kept_branches": kept_branches_json(report),
        "direct_shares": report.direct_shares.iter().map(|share| json!({
            "sha": share.sha,
            "url": share.url,
            "title": share.title,
            "shared_at": time::serde::stamp_json(share.shared_at),
            "author_login": share.author_login,
        })).collect::<Vec<Value>>(),
        "direct_refused": refusal.map(|refusal| json!({
            "branch": refusal.branch,
            "message": refusal.message,
            "refused_at": time::serde::stamp_json(refusal.refused_at),
            "line": crystalline_remote::error::direct_refused_line(&refusal.branch),
        })),
    });
    if let Some(detail) = detail
        && let Some(object) = value.as_object_mut()
    {
        object.insert("detail".to_string(), detail);
    }
    value
}

/// One team domain's unshared work named rather than counted: the same delta
/// `local_changes` counts, grouped by what happened to each file.
///
/// `{ added: [...], modified: [...], deleted: [...], generated_indexes: n }`,
/// every path domain-relative and forward-slash normalized. The three arrays
/// carry substantive work only and their lengths sum to the report's
/// `local_changes`; a refreshed folder listing is counted in
/// `generated_indexes` and named in no array, the one quiet line every surface
/// draws for the files that ride along with a share.
///
/// The sum holds because it and the count use the same base,
/// [`crystalline_remote::ops::unshared_base`] - the chain tip on the stacked
/// path, the trunk everywhere else. Detecting against the trunk here would
/// name files an open layer already carries beside a count that leaves them
/// out.
///
/// `changes` are the ones the status itself counted: both come from one walk,
/// so an engram written meanwhile cannot make a report name three files beside
/// a count of two. The answer is a beat stale rather than wrong, which is the
/// same thing every other offline read here promises.
///
/// Deletions are why this exists. A caller holding only a count goes to the
/// filesystem to find out what actually changed, and a deleted file is not on
/// the filesystem, so a timestamp scan is blind to exactly the change kind a
/// bare number hides - and a scan whose result happens to match the count
/// reads as confirmation, which turns a guess into a confident wrong answer.
///
/// `None` when the domain has no recorded origin state and when the working
/// tree cannot be walked, the same silence [`unshared_work`] keeps for the
/// same reasons. The caller then omits the key rather than emitting three
/// empty arrays: "nothing is unshared" and "this could not be told" must never
/// render the same. That is the opposite of the rule `merged_unconsumed`
/// follows, and deliberately so - an empty merged list is a fact somebody
/// measured, while an empty list here would be a walk that never happened.
///
/// The cost is one walk of the domain root with a hash per file. A status does
/// not call this: it shapes the walk its own count came from, through
/// [`changes_block_json`].
///
/// `reflection` is the domain's Reflection mode in effect, the one the
/// status count beside it and the change list use, so all three agree while
/// a switch is pending.
#[cfg(test)]
pub(crate) fn local_change_detail(
    domain_root: &Path,
    state_dir: &Path,
    reflection: crystalline_core::ReflectionMode,
) -> Option<Value> {
    let state = OriginState::load(state_dir).ok().flatten()?;
    let detected = crystalline_remote::changes::detect_local_changes_against(
        domain_root,
        &crystalline_remote::ops::unshared_base(&state),
        state_dir,
        reflection,
    )
    .ok()?;
    Some(changes_block_json(&detected))
}

/// The `{ added, modified, deleted, generated_indexes }` block of one walk.
pub(crate) fn changes_block_json(detected: &LocalChanges) -> Value {
    let mut added: Vec<&str> = Vec::new();
    let mut modified: Vec<&str> = Vec::new();
    let mut deleted: Vec<&str> = Vec::new();
    let mut generated_indexes = 0usize;
    for change in &detected.changes {
        if change.is_generated_index() {
            generated_indexes += 1;
            continue;
        }
        match change {
            LocalChange::Added { path, .. } => added.push(path),
            LocalChange::Modified { path, .. } => modified.push(path),
            LocalChange::Deleted { path } => deleted.push(path),
        }
    }
    json!({
        "added": added,
        "modified": modified,
        "deleted": deleted,
        "generated_indexes": generated_indexes,
    })
}

/// A text side above this many bytes is answered as `null` with
/// `too_large: true` where a cap applies (the REST detail route), so a
/// browser never receives a megabyte of prose to diff; the CLI and the MCP
/// status detail pass no cap.
pub const MAX_DIFF_TEXT_BYTES: usize = 1024 * 1024;

/// Whether the local-change comparison is ever made for `path`: never for a
/// generated listing or the activity log, whatever the MANIFEST says about
/// sharing listings, and never for a dotfile, which detection skips too.
pub(crate) fn takes_part_in_local_change(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    !crystalline_core::is_index_path(path) && name != "log.md" && !name.starts_with('.')
}

/// The `{ permalink, title }` of an engram file, parsed from whichever side
/// holds it, or `Null` when the path is not an engram or does not parse.
fn engram_of(path: &str, bytes: Option<&[u8]>) -> Value {
    // Nothing under `assets/` is an engram, markdown included (a skill's
    // markdown file).
    if !path.ends_with(".md") || crystalline_core::is_under_assets(path) {
        return Value::Null;
    }
    let Some(text) = bytes.and_then(|b| std::str::from_utf8(b).ok()) else {
        return Value::Null;
    };
    match crystalline_core::parse_engram(text) {
        Ok(engram) => json!({
            "permalink": engram
                .frontmatter
                .permalink
                .clone()
                .unwrap_or_else(|| path.trim_end_matches(".md").to_string()),
            "title": engram.frontmatter.title,
        }),
        Err(_) => Value::Null,
    }
}

/// One row of the change list: the path, its kind, the digest of the current
/// side (`null` for a deletion), both sizes (`null` where a side is absent),
/// whether either present side is not UTF-8, and the engram the file holds.
pub(crate) fn change_entry_json(
    path: &str,
    kind: &str,
    base: Option<&[u8]>,
    current: Option<&[u8]>,
) -> Value {
    let binary = [base, current]
        .into_iter()
        .flatten()
        .any(|bytes| std::str::from_utf8(bytes).is_err());
    let engram = match kind {
        "deleted" => engram_of(path, base),
        _ => engram_of(path, current),
    };
    json!({
        "path": path,
        "kind": kind,
        "sha": current.map(crate::engine::sha256_hex),
        "size_before": base.map(<[u8]>::len),
        "size_after": current.map(<[u8]>::len),
        "binary": binary,
        "engram": engram,
    })
}

/// [`change_entry_json`] plus both texts. A binary change carries `null`
/// texts and its sizes; a text side above `cap` is `null` with `too_large`
/// set, so a caller knows the side exists and was withheld rather than
/// absent.
pub(crate) fn change_detail_json(
    path: &str,
    kind: &str,
    base: Option<&[u8]>,
    current: Option<&[u8]>,
    cap: Option<usize>,
) -> Value {
    let mut value = change_entry_json(path, kind, base, current);
    let binary = value["binary"] == json!(true);
    let too_large =
        cap.is_some_and(|cap| [base, current].into_iter().flatten().any(|b| b.len() > cap));
    let text = |side: Option<&[u8]>| -> Value {
        if binary || too_large {
            return Value::Null;
        }
        side.and_then(|b| std::str::from_utf8(b).ok())
            .map(|s| Value::String(s.to_string()))
            .unwrap_or(Value::Null)
    };
    value["base"] = text(base);
    value["current"] = text(current);
    value["too_large"] = json!(too_large);
    value
}

/// Whether `err` is the kind of error a live probe raises when the network
/// or the GitHub connection itself is the problem, rather than the domain's
/// own local state: [`RemoteError::Offline`], [`RemoteError::RateLimited`]
/// and [`RemoteError::AuthExpired`]. These are exactly the outcomes
/// `Provider::branch_head` can raise that have nothing to do with the
/// repository or domain being probed, so `origin_status` retries the same
/// domain with no provider at all rather than failing it outright, matching
/// the binding constraint that `origin_status` never hard-fails offline.
pub(crate) fn is_probe_transport_error(err: &RemoteError) -> bool {
    matches!(
        err,
        RemoteError::Offline { .. }
            | RemoteError::RateLimited { .. }
            | RemoteError::AuthExpired { .. }
    )
}

/// Shapes one domain's offline [`OriginStatusReport`] together with the
/// poller's own schedule and last result into `status_report`'s `origins`
/// block entry: `{ domain, repo, branch, last_checked, last_result,
/// next_due, open_proposals, declined_proposals, merged_unconsumed, conflicts,
/// local_changes, local_changes_at, stack_number, stack_wedged, repair_pending,
/// stack_link_pending }`. The
/// four stack keys carry the same meaning they do in [`status_report_json`],
/// and are one of the two places the glance keeps whole lists rather than
/// counts: a wedged layer is named by number because that number is what a
/// caller withdraws or shares against. `merged_unconsumed` is the other, for
/// the same reason - the number is what explains a refused withdrawal and what
/// the next pull consumes. `next_due` and `last_result` are `null` for
/// a domain the poller has not scheduled or completed a tick for yet: a
/// freshly enabled or freshly added domain, or any domain when no daemon runs
/// the poller at all.
///
/// `counted` is what the last `origin_status`, change list, discard or
/// automation check of the domain counted and when its walk began:
/// `local_changes` and `local_changes_at`, both `null` before the first one.
/// The report's own `local_changes` is not read, because the report comes from
/// the saved state and nothing was walked for it.
///
/// Unlike [`status_report_json`] (which embeds the full open and declined
/// proposal records for `origin_status`'s detailed view), this counts them:
/// the status overview stays a glance rather than a second copy of
/// `origin_status`.
///
/// `kept_branches` names share branches Crystalline keeps upstream (merged,
/// declined or withdrawn shares), each with why it was retired, what kept it
/// and the sentence to show; always present, empty when nothing is kept.
pub(crate) fn origin_poll_status_json(
    domain: &str,
    report: &OriginStatusReport,
    counted: Option<(usize, Stamp)>,
    next_due: Option<Stamp>,
    last_result: Option<&(DomainPollOutcome, Stamp)>,
) -> Value {
    json!({
        "domain": domain,
        "repo": report.repo,
        "branch": report.branch,
        "last_checked": report.last_checked.map(time::serde::stamp_json),
        "last_result": last_result.map(|(outcome, at)| poll_result_json(outcome, *at)),
        "next_due": next_due.map(time::serde::stamp_json),
        "open_proposals": report.open_proposals.len(),
        "declined_proposals": report.declined_proposals.len(),
        "merged_unconsumed": report.merged_unconsumed,
        "conflicts": report.conflicts.len(),
        "local_changes": counted.map(|(changes, _)| changes),
        "local_changes_at": counted.map(|(_, at)| time::serde::stamp_json(at)),
        "stack_number": report.stack_number,
        "stack_wedged": report.stack_wedged,
        "repair_pending": report.repair_pending,
        "stack_link_pending": report.stack_link_pending,
        "kept_branches": kept_branches_json(report),
    })
}

/// The kept share branches as every surface shows them: the entry, why its
/// share was retired, what kept it, the forge's reason (null when there is
/// none) and the one sentence
/// [`QueuedBranch::kept_message`](crystalline_remote::state::QueuedBranch::kept_message)
/// words. An empty list when nothing is kept.
fn kept_branches_json(report: &OriginStatusReport) -> Vec<Value> {
    report
        .kept_branches
        .iter()
        .map(|entry| {
            json!({
                "branch": entry.branch,
                "number": entry.number,
                "onto": entry.onto,
                "why": entry.why,
                "kind": entry.kept_kind(),
                "blocked_by": entry.kept.as_ref().and_then(|k| k.blocked_by),
                "reason": entry
                    .kept
                    .as_ref()
                    .map(|k| k.reason.clone())
                    .filter(|reason| !reason.is_empty()),
                "message": entry.kept_message(),
            })
        })
        .collect()
}

/// [`poll_outcome_json`] with `at`, when the pull finished: the shape the
/// `status` origins block and the sync card give a domain's last result.
pub(crate) fn poll_result_json(outcome: &DomainPollOutcome, at: Stamp) -> Value {
    let mut json = poll_outcome_json(outcome);
    json["at"] = time::serde::stamp_json(at);
    json
}

/// Shapes one [`DomainPollOutcome`] for `origin_poll_status_json`: `{
/// outcome: "up_to_date" }`, `{ outcome: "applied", applied, conflicts }` or
/// `{ outcome: "error", error }`. [`poll_result_json`] adds when it finished.
pub(crate) fn poll_outcome_json(outcome: &DomainPollOutcome) -> Value {
    match outcome {
        DomainPollOutcome::UpToDate => json!({ "outcome": "up_to_date" }),
        DomainPollOutcome::Applied { applied, conflicts } => json!({
            "outcome": "applied",
            "applied": applied,
            "conflicts": conflicts,
        }),
        DomainPollOutcome::Error(message) => json!({
            "outcome": "error",
            "error": message,
        }),
    }
}

/// Shapes [`ops::propose`]'s outcome into `origin_share`'s JSON: `{ outcome:
/// "proposed", url, number, branch, added, updated, deleted, skipped_large,
/// summary, stack_number, stack_position }` when a pull request was opened
/// (a new layer on a chain included), `{ outcome: "updated", proposal }` when
/// an open proposal was amended in place, `{ outcome: "nothing_to_share",
/// skipped_large }` when the team already has everything the domain knows, or
/// `{ outcome: "proposal_diverged", proposal, guidance }` when a reviewer
/// moved the proposal branch and nothing was written.
///
/// `stack_number` names the chain this proposal belongs to on the forge and
/// `stack_position` is `[layer, open layers]` with a 1-based layer, so a
/// caller can say "layer 2 of 2 on stack #42" without a second call. Both are
/// `null` off the stacked path - an unstacked forge, a lone proposal - rather
/// than absent, so one shape reads either way.
///
/// The two are not null together on the stacked path: `stack_position` is
/// always set there, while `stack_number` is `null` when the call that links
/// the chain on the forge failed - every layer exists, they are simply not
/// grouped yet, and `stack_link_pending` in the status surfaces carries that
/// debt until a share or a probing status settles it. So a renderer keys off
/// `stack_position` to decide whether it is looking at a layer at all, and
/// names the stack number only when it has one.
///
/// The further outcome a caller may see, `conflicts_pending`, is not shaped
/// here: `Engine::origin_share` builds it directly from the reloaded conflict
/// list when `ops::propose` itself refuses, since
/// `RemoteError::ConflictsPending` alone carries only a count. A reviewing
/// domain's own refusal is [`draft_conflicts_pending_json`].
pub(crate) fn propose_outcome_json(outcome: &ProposeOutcome) -> Value {
    match outcome {
        ProposeOutcome::Proposed(report) => json!({
            "outcome": "proposed",
            "url": report.url,
            "number": report.number,
            "branch": report.branch,
            "added": report.added,
            "updated": report.updated,
            "deleted": report.deleted,
            "skipped_large": report.skipped_large,
            "summary": report.summary,
            "stack_number": report.stack_number,
            "stack_position": report.stack_position,
        }),
        ProposeOutcome::Updated(report) => json!({
            "outcome": "updated",
            "proposal": {
                "url": report.url,
                "number": report.number,
                "branch": report.branch,
                "added": report.added,
                "updated": report.updated,
                "deleted": report.deleted,
                "skipped_large": report.skipped_large,
                "summary": report.summary,
                "stack_number": report.stack_number,
                "stack_position": report.stack_position,
            },
        }),
        ProposeOutcome::NothingToShare { skipped_large } => json!({
            "outcome": "nothing_to_share",
            "skipped_large": skipped_large,
        }),
        ProposeOutcome::ProposalDiverged {
            number,
            url,
            branch,
        } => json!({
            "outcome": "proposal_diverged",
            "proposal": { "number": number, "url": url, "branch": branch },
            "guidance": DIVERGED_GUIDANCE,
        }),
        ProposeOutcome::FellBack {
            report,
            refused_branch,
        } => {
            let mut receipt = propose_outcome_json(&ProposeOutcome::Proposed(report.clone()));
            receipt["fell_back"] = json!(true);
            receipt["note"] = json!(crystalline_remote::error::fell_back_line(refused_branch));
            receipt
        }
        ProposeOutcome::Committed(report) => {
            let mut receipt = json!({
                "outcome": "committed",
                "sha": report.sha,
                "url": report.url,
                "branch": report.branch,
                "added": report.added,
                "updated": report.updated,
                "deleted": report.deleted,
                "skipped_large": report.skipped_large,
                "summary": report.summary,
            });
            if report.refusal_cleared {
                receipt["note"] = json!(crystalline_remote::error::direct_works_again_line(
                    &report.branch
                ));
            }
            receipt
        }
        ProposeOutcome::ProposalOpen {
            number,
            url,
            title,
            own,
        } => json!({
            "outcome": "proposal_open",
            "proposal": { "number": number, "url": url, "title": title },
            "own": own,
            "guidance": if *own {
                format!(
                    "merge or withdraw proposal #{number} first; a domain that shares directly commits onto the branch the proposal is waiting to land on"
                )
            } else {
                format!(
                    "proposal #{number} is another person's and is still open; share again once it is merged or closed"
                )
            },
        }),
        ProposeOutcome::BranchProtected {
            branch,
            message,
            offers_proposal,
        } => {
            let guidance = if *offers_proposal {
                crystalline_remote::error::branch_protected_guidance(branch, message)
            } else {
                crystalline_remote::error::branch_protected_blocked_guidance(branch, message)
            };
            let mut receipt = json!({
                "outcome": "branch_protected",
                "branch": branch,
                "message": message,
                "guidance": guidance,
            });
            // Only where a proposal share would be taken: while only another
            // login's proposal is open here it answers proposal_open, so no
            // button is offered for it.
            if *offers_proposal {
                receipt["fallback"] = json!("proposal");
            }
            receipt
        }
        ProposeOutcome::BranchMoved { branch } => json!({
            "outcome": "branch_moved",
            "branch": branch,
            "guidance": crystalline_remote::error::branch_moved_guidance(branch),
        }),
    }
}

/// Who last wrote the file at `root/rel`, as its own frontmatter records it:
/// the OKF `generated.by` actor, or `None`.
///
/// Read tolerantly, and every branch of that word is a real case rather than
/// defensive habit. A deleted file has nothing left on disk to ask. A file
/// somebody edited in an editor bypasses the engine entirely and simply
/// carries whatever provenance it had, often none. A non-engram - an asset,
/// a `.crystalline.yaml` - has no frontmatter at all, and neither has a file
/// whose frontmatter is mid-edit and does not parse. None of those is a
/// problem with the share, so none of them is allowed to be a problem with
/// the plan: they are files nobody is named for, and the surfaces that read
/// this treat an unnamed file as one that stays unticked.
///
/// This is last-writer provenance, never authorship: it says which actor
/// wrote the revision on disk, not who the knowledge belongs to.
///
/// `rel` must be the path as it is spelled on this machine's disk, not the
/// path the change is reported at. The two differ for a change whose spelling
/// differs from the base snapshot's only in case, and on a case-sensitive
/// filesystem the reported spelling opens nothing at all. Callers resolve it
/// through [`crystalline_remote::changes::LocalChanges::disk_path`] or
/// [`UnsharedWork::disk_path`] first.
fn last_author(root: &Path, rel: &str) -> Option<String> {
    let source = std::fs::read_to_string(root.join(rel)).ok()?;
    let engram = crystalline_core::parse_engram(&source).ok()?;
    engram.frontmatter.generated.map(|g| g.by)
}

/// What a team domain owes its origin, read from the working tree alone.
///
/// Substantive changes only: a regenerated folder listing rides along with a
/// share and is never a reason for one, so it is filtered out here rather than
/// by every reader (the same rule [`crystalline_remote::changes::LocalChanges::substantive_count`]
/// applies to the count `status` reports).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnsharedWork {
    /// The changed paths, relative to the domain root and forward-slash
    /// normalized. Deletions are in here too: a file removed locally is work
    /// the team has not seen either.
    pub paths: Vec<String>,
    /// When the oldest of those changes was last written, from the file's own
    /// mtime. `None` when nothing changed, when every change is a deletion (a
    /// path with no file left to stat) or when the tree could not be stat'ed
    /// at all - all three read as "no age to assert".
    pub oldest_change: Option<Stamp>,
    /// Where the paths above actually are on this machine, for the few whose
    /// spelling on disk differs from the one they are reported at. Carried
    /// straight from
    /// [`crystalline_remote::changes::LocalChanges::disk_paths`]; read it
    /// through [`UnsharedWork::disk_path`] rather than directly.
    pub disk_paths: BTreeMap<String, String>,
}

impl UnsharedWork {
    /// The substantive half of what one walk of the tree at `domain_root`
    /// found.
    pub(crate) fn of(domain_root: &Path, detected: LocalChanges) -> UnsharedWork {
        let paths: Vec<String> = detected
            .changes
            .iter()
            .filter(|change| !change.is_generated_index())
            .map(|change| change.path().to_string())
            .collect();
        // Stat'ed at the spelling on disk, not the one the change is reported at:
        // the two differ for a case-only rename, and on a case-sensitive
        // filesystem the reported one stats nothing, which would silently drop
        // that file's mtime out of the oldest-change answer.
        let oldest_change = paths
            .iter()
            .filter_map(|path| {
                std::fs::metadata(domain_root.join(detected.disk_path(path)))
                    .ok()?
                    .modified()
                    .ok()
            })
            .min()
            .and_then(Stamp::from_system_time);
        UnsharedWork {
            paths,
            oldest_change,
            disk_paths: detected.disk_paths,
        }
    }

    /// How many substantive changes are waiting.
    pub fn count(&self) -> usize {
        self.paths.len()
    }

    /// Where to actually open `reported` on this machine, the same rule
    /// [`crystalline_remote::changes::LocalChanges::disk_path`] states:
    /// identity for nearly every path, and the on-disk spelling for one that
    /// differs from its base entry only in case.
    pub fn disk_path<'a>(&'a self, reported: &'a str) -> &'a str {
        self.disk_paths
            .get(reported)
            .map(String::as_str)
            .unwrap_or(reported)
    }

    /// [`UnsharedWork::oldest_change`] as a plain date, which is what the
    /// consolidation sweep compares against its `today`.
    pub fn oldest_change_date(&self) -> Option<Day> {
        self.oldest_change.map(|at| at.day_utc())
    }

    /// How many of the changes `actor` last wrote, by the changed file's own
    /// `generated.by` line.
    ///
    /// Tolerant in exactly the way [`last_author`] is, and for the same
    /// reasons: a deleted file, a file with no provenance and a file whose
    /// frontmatter does not parse are all "nobody named", which is not this
    /// actor. Last-writer provenance, never authorship.
    pub fn owned_by(&self, root: &Path, actor: &str) -> u64 {
        self.paths
            .iter()
            .filter(|path| last_author(root, self.disk_path(path)).as_deref() == Some(actor))
            .count() as u64
    }
}

/// One team domain's unshared substantive work, detected offline: the local
/// delta against [`crystalline_remote::ops::unshared_base`], exactly as
/// `origin status` computes it, with no probe and no forge call of any kind.
///
/// That base rather than the trunk snapshot, and for the reason the status
/// has: on a stacked chain the work an open layer already carries is not
/// unshared, so a nudge computed against the trunk would tell somebody to
/// share what they have already shared, and the owned-changes count built on
/// this could exceed the `local_changes` beside it.
///
/// `None` when the domain has no recorded origin state, when the state cannot
/// be read and when the working tree cannot be walked. All three mean the same
/// thing to every caller here - nothing is KNOWN to be unshared - and none of
/// them is worth failing a status enrichment, a sweep or a Stop hook over.
///
/// The cost is one walk of the domain root with a hash per file, the same walk
/// `origin status` performs. A status does not pay it twice: it takes its own
/// list from the walk behind its count, and walks again only while a
/// Reflection switch is pending and the two readings would differ.
///
/// For a process of its own, such as the CLI's hook: every file is read. The
/// engine goes through `unshared_work_by`.
pub fn unshared_work(domain_root: &Path, state_dir: &Path) -> Option<UnsharedWork> {
    unshared_work_by(domain_root, state_dir, Digests::Exact)
}

/// [`unshared_work`], with the caller saying whether it reports or decides
/// (see [`Digests`]).
pub(crate) fn unshared_work_by(
    domain_root: &Path,
    state_dir: &Path,
    digests: Digests,
) -> Option<UnsharedWork> {
    let state = OriginState::load(state_dir).ok().flatten()?;
    let detected = crystalline_remote::changes::detect_local_changes_by(
        domain_root,
        &crystalline_remote::ops::unshared_base(&state),
        state_dir,
        crystalline_core::ReflectionMode::declared(crystalline_core::reflection_at(domain_root)),
        digests,
    )
    .ok()?;
    Some(UnsharedWork::of(domain_root, detected))
}

/// Shapes [`ops::propose_preview`]'s plan for `origin_share_preview` and the
/// REST changes route: always `effective_title` and `changes` (one
/// `{ path, kind, sha, last_author }` entry per detected local change), plus the
/// fields the planned action itself carries - `number` and `url` for an update,
/// `top_number` and `top_title` for a `stack` (a new layer on an open chain),
/// `number`, `url`, `title` and `layers_above` for an `amend`, all three of `number`,
/// `url` and `branch` for a diverged proposal, `count` for pending conflicts,
/// `branch` for a `commit` (a domain that shares directly), `number`, `url`
/// and `title` for a `proposal_open` (the refusal such a domain answers while
/// a proposal of its own is still open) and nothing extra for a create or a
/// no-op. `sharing` carries the domain's policy beside the action, so a
/// surface can say what a share would do before it reads which action it is.
///
/// `root` is the domain's working tree, which is where `last_author` comes
/// from: the plan already names every changed file, so saying who last wrote
/// each one costs one read per path and is what lets a browser preselect the
/// person's own work out of a mixed delta (see [`last_author`]).
///
/// `None` is a domain that reviews changes before they land, and it means the
/// plan is served with no provenance at all. Preselection is a guess at which
/// files in a mixed delta are the caller's own, and a reviewing domain's plan is
/// built from the caller's own drafts to begin with: every path in it is theirs,
/// so there is nothing left to guess and nothing to read a file for.
pub(crate) fn share_plan_json(plan: &ops::SharePlan, root: Option<&Path>) -> Value {
    let changes: Vec<Value> = plan
        .changes
        .changes
        .iter()
        .map(|c| {
            let kind = match c {
                LocalChange::Added { .. } => "added",
                LocalChange::Modified { .. } => "modified",
                LocalChange::Deleted { .. } => "deleted",
            };
            json!({
                "path": c.path(),
                "kind": kind,
                // The digest of the current side, which is what a discard from
                // this plan sends back as the version it looked at. A deletion
                // has no current side and so no digest.
                "sha": match c {
                    LocalChange::Deleted { .. } => Value::Null,
                    LocalChange::Added { sha256, .. } | LocalChange::Modified { sha256, .. } => {
                        json!(sha256)
                    }
                },
                // Named at the reported path and read at the one on disk. A
                // case-only rename is reported at the base snapshot's
                // spelling, which is the name the repository knows and the
                // name that travels upstream; on a case-sensitive filesystem
                // it is not the name that opens the file.
                "last_author": root
                    .and_then(|root| last_author(root, plan.changes.disk_path(c.path()))),
            })
        })
        .collect();
    let mut v = json!({
        "effective_title": plan.effective_title,
        "changes": changes,
        "sharing": plan.sharing.as_str(),
    });
    if let Some(note) = &plan.note {
        v["note"] = json!(note);
    }
    match &plan.action {
        ops::PlannedAction::Create => v["action"] = json!("create"),
        ops::PlannedAction::Update { number, url } => {
            v["action"] = json!("update");
            v["number"] = json!(number);
            v["url"] = json!(url);
        }
        ops::PlannedAction::StackOnTop {
            top_number,
            top_title,
        } => {
            v["action"] = json!("stack");
            v["top_number"] = json!(top_number);
            v["top_title"] = json!(top_title);
        }
        ops::PlannedAction::Amend {
            number,
            url,
            title,
            layers_above,
        } => {
            v["action"] = json!("amend");
            v["number"] = json!(number);
            v["url"] = json!(url);
            v["title"] = json!(title);
            v["layers_above"] = json!(layers_above);
        }
        ops::PlannedAction::NothingToShare => v["action"] = json!("nothing_to_share"),
        ops::PlannedAction::ConflictsPending { count } => {
            v["action"] = json!("conflicts_pending");
            v["count"] = json!(count);
        }
        ops::PlannedAction::ProposalDiverged {
            number,
            url,
            branch,
        } => {
            v["action"] = json!("proposal_diverged");
            v["number"] = json!(number);
            v["url"] = json!(url);
            v["branch"] = json!(branch);
        }
        ops::PlannedAction::Commit { branch } => {
            v["action"] = json!("commit");
            v["branch"] = json!(branch);
        }
        ops::PlannedAction::ProposalOpen {
            number,
            url,
            title,
            own,
        } => {
            v["action"] = json!("proposal_open");
            v["number"] = json!(number);
            v["url"] = json!(url);
            v["title"] = json!(title);
            v["own"] = json!(own);
        }
    }
    v
}

/// A share of a reviewing domain that waits for somebody else's open proposal:
/// `{ outcome: "proposal_open", proposal, own: false, guidance }`, the shape a
/// direct domain's share answers with when another person's proposal is open,
/// with `guidance` the sentence to show as given.
pub(crate) fn another_members_proposal_json(
    open: &crystalline_remote::state::Proposal,
    guidance: &str,
) -> Value {
    json!({
        "outcome": "proposal_open",
        "proposal": { "number": open.number, "url": open.url, "title": open.title },
        "own": false,
        "guidance": guidance,
    })
}

/// A share refused because drafts it would carry do not fit the team's text:
/// `{ outcome: "conflicts_pending", count, conflicts }`, the shape the
/// non-review refusal has, with each conflict as [`draft_conflicts_json`] gives
/// it.
pub(crate) fn draft_conflicts_pending_json(conflicts: &[DraftConflict]) -> Value {
    json!({
        "outcome": "conflicts_pending",
        "count": conflicts.len(),
        "conflicts": draft_conflicts_json(conflicts),
    })
}

/// Draft conflicts as a share or a preview names them: each as the conflict
/// list has it, with `draft: true`, as the status detail marks one, so a reader
/// tells it from a conflict of a domain that takes changes directly.
pub(crate) fn draft_conflicts_json(conflicts: &[DraftConflict]) -> Value {
    Value::Array(
        conflicts
            .iter()
            .map(|conflict| {
                let mut entry = json!(conflict);
                entry["draft"] = json!(true);
                entry
            })
            .collect(),
    )
}

/// Shapes [`ops::withdraw`]'s report into `origin_withdraw`'s JSON: the
/// proposal number, whether a live pull request was closed on the forge, the
/// fixed `"withdrawn"` status the record now carries, and the five
/// working-tree lists a revert produces (all empty without one).
/// `skipped_reverts` holds paths a revert left alone because their
/// pre-share content is nowhere to be had, distinct from `skipped_diverged`,
/// where the local file simply moved on. `skipped_reflection` holds paths in
/// the Reflection's folder, which a revert never writes into once the
/// Reflection is in effect.
///
/// `repaired` says the chain around the withdrawn layer was rebuilt, and
/// `restacked` names the NEW stack number that rebuild allocated - `null`
/// when no stack was recreated, which is both "no repair happened" and "the
/// survivors no longer make a chain", so a caller reads it together with
/// `repaired` rather than alone.
pub(crate) fn withdraw_report_json(report: &ops::WithdrawReport) -> Value {
    json!({
        "number": report.number,
        "closed": report.closed,
        "status": "withdrawn",
        "restored": report.restored,
        "deleted": report.deleted,
        "skipped_diverged": report.skipped_diverged,
        "skipped_reverts": report.skipped_reverts,
        "skipped_reflection": report.skipped_reflection,
        "repaired": report.repaired,
        "restacked": report.restacked,
    })
}

/// What a caller relays when a reviewer amended the proposal branch.
pub(crate) const DIVERGED_GUIDANCE: &str = "A reviewer pushed commits onto this proposal's branch. Let the review finish and merge on GitHub, or withdraw the proposal and share again.";

/// Builds the [`ops::Resolution`] `origin_resolve` acts on from its `keep`
/// and `content` arguments, which must be exactly one of: `keep` is
/// `"mine"` or `"theirs"` with `content` absent, or `content` is present
/// with `keep` absent. Any other combination - both absent, both present or
/// an unrecognized `keep` value - is `EngineError::Invalid`, naming exactly
/// what is wrong.
pub(crate) fn resolution_from<'a>(
    keep: Option<&str>,
    content: Option<&'a [u8]>,
) -> Result<ops::Resolution<'a>, EngineError> {
    match (keep, content) {
        (Some("mine"), None) => Ok(ops::Resolution::Mine),
        (Some("theirs"), None) => Ok(ops::Resolution::Theirs),
        (None, Some(bytes)) => Ok(ops::Resolution::Merged(bytes)),
        (Some(other), None) => Err(EngineError::Invalid(format!(
            "origin_resolve keep must be mine or theirs, got '{other}'"
        ))),
        (None, None) => Err(EngineError::Invalid(
            "origin_resolve requires keep (mine or theirs) or content".to_string(),
        )),
        (Some(_), Some(_)) => Err(EngineError::Invalid(
            "origin_resolve accepts only one of keep or content, not both".to_string(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crystalline_core::Sharing;

    /// A file under `assets/` is never an engram, even when it is markdown
    /// that parses (a skill's `references/guide.md`).
    #[test]
    fn a_markdown_file_under_assets_is_no_engram_in_a_change_list() {
        assert_eq!(
            engram_of("assets/skills/n/a.md", Some(b"---\ntitle: x\n---\n")),
            Value::Null
        );
        assert_eq!(
            engram_of("notes/a.md", Some(b"---\ntitle: x\n---\n"))["title"],
            "x"
        );
    }

    /// An engram written by `actor`, or one with no provenance block at all
    /// when `actor` is `None`.
    fn engram_source(title: &str, actor: Option<&str>) -> String {
        let generated = match actor {
            Some(actor) => {
                format!("generated: {{ by: {actor}, at: 2026-08-29T09:00:00+00:00 }}\n")
            }
            None => String::new(),
        };
        format!(
            "---\ntype: engram\ntitle: {title}\npermalink: {}\ntags:\n  - t\nstatus: stable\nrecorded_at: 2026-01-01\n{generated}---\n\nBody.\n",
            title.to_lowercase()
        )
    }

    /// A MANIFEST declaring `generated_indexes: {declared}`, or declaring
    /// nothing when `declared` is `None`.
    fn manifest_source(declared: Option<&str>) -> String {
        let line = match declared {
            Some(value) => format!("generated_indexes: {value}\n"),
            None => String::new(),
        };
        format!(
            "---\ntype: manifest\ntitle: KB\npermalink: manifest\nstatus: stable\n{line}---\n\n## Scope\n\n- s\n\n## When to Use\n\n- w\n"
        )
    }

    /// A domain root and an origin state directory whose base snapshot holds
    /// nothing but the domain's own MANIFEST, so every other file written into
    /// the root reads as unshared work and the MANIFEST itself reads as no
    /// change at all. The MANIFEST is there because the generated-index policy
    /// is read from it: a domain without one keeps its listings local, which is
    /// the default these tests are measured against.
    fn tracked_domain() -> (tempfile::TempDir, PathBuf, PathBuf) {
        tracked_domain_declaring(None)
    }

    /// [`tracked_domain`] whose MANIFEST declares `generated_indexes: shared`.
    fn tracked_domain_sharing_indexes() -> (tempfile::TempDir, PathBuf, PathBuf) {
        tracked_domain_declaring(Some("shared"))
    }

    fn tracked_domain_declaring(declared: Option<&str>) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("domain");
        let state_dir = dir.path().join("state");
        std::fs::create_dir_all(&root).unwrap();
        let manifest = manifest_source(declared);
        std::fs::write(root.join("MANIFEST.md"), &manifest).unwrap();
        let mut state = OriginState::new("acme/kb".to_string(), "main".to_string());
        state.files.insert(
            "MANIFEST.md".to_string(),
            crystalline_remote::state::BaseStamp {
                sha256: {
                    use sha2::{Digest, Sha256};
                    let mut hasher = Sha256::new();
                    hasher.update(manifest.as_bytes());
                    crystalline_index::hex_lower(&hasher.finalize())
                },
                size: manifest.len() as u64,
            },
        );
        state.save(&state_dir).unwrap();
        (dir, root, state_dir)
    }

    #[test]
    fn unshared_work_counts_real_work_and_leaves_the_listings_out() {
        let (_dir, root, state_dir) = tracked_domain_sharing_indexes();
        std::fs::write(root.join("alpha.md"), engram_source("Alpha", None)).unwrap();
        std::fs::create_dir_all(root.join("runbooks")).unwrap();
        std::fs::write(root.join("index.md"), "# listing\n").unwrap();
        std::fs::write(root.join("runbooks/index.md"), "# listing\n").unwrap();

        let work = unshared_work(&root, &state_dir).expect("the domain has origin state");
        assert_eq!(work.paths, vec!["alpha.md".to_string()]);
        assert_eq!(work.count(), 1);
        assert!(work.oldest_change.is_some(), "a written file has an mtime");
    }

    /// A change whose spelling on disk differs from the base snapshot's only
    /// in case is still read where the file really is: its provenance is
    /// named and its mtime counts towards the oldest change.
    ///
    /// The reported path is the base snapshot's, because that is the name the
    /// repository knows and the name that travels upstream. On a
    /// case-insensitive filesystem it happens to open the file as well, so
    /// this test cannot fail there; on a case-sensitive one it opens nothing,
    /// and before the reads were routed through `disk_path` the file came
    /// back unattributed and un-aged.
    #[test]
    fn unshared_work_reads_a_case_folded_change_where_the_file_really_is() {
        use crystalline_remote::state::BaseStamp;
        let (_dir, root, state_dir) = tracked_domain();
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::write(
            root.join("notes/alpha.md"),
            engram_source("Alpha", Some("human:ada")),
        )
        .unwrap();
        let mut state = OriginState::load(&state_dir).unwrap().unwrap();
        state.files.insert(
            "notes/Alpha.md".to_string(),
            BaseStamp {
                sha256: "0".repeat(64),
                size: 1,
            },
        );
        state.save(&state_dir).unwrap();

        let work = unshared_work(&root, &state_dir).expect("the domain has origin state");
        assert_eq!(
            work.paths,
            vec!["notes/Alpha.md".to_string()],
            "reported at the spelling the repository knows"
        );
        assert_eq!(
            work.disk_path("notes/Alpha.md"),
            "notes/alpha.md",
            "and resolved to the spelling this machine holds"
        );
        assert_eq!(
            work.owned_by(&root, "human:ada"),
            1,
            "the file names its writer and the read reaches it"
        );
        assert!(
            work.oldest_change.is_some(),
            "a file that is really there has an mtime"
        );
    }

    /// The share plan's `last_author` reads the same way: a case-folded
    /// change is named at the base spelling and read at the one on disk, so
    /// the browser's preselection offers the person their own work rather
    /// than leaving exactly that file unticked.
    #[test]
    fn a_plan_names_the_actor_of_a_case_folded_change() {
        use crystalline_remote::changes::{LocalChange, LocalChanges};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::write(
            root.join("notes/alpha.md"),
            engram_source("Alpha", Some("human:ada")),
        )
        .unwrap();
        let plan = ops::SharePlan {
            note: None,
            action: ops::PlannedAction::Create,
            changes: LocalChanges {
                changes: vec![LocalChange::Modified {
                    path: "notes/Alpha.md".to_string(),
                    sha256: "aa".to_string(),
                }],
                skipped_large: vec![],
                disk_paths: [("notes/Alpha.md".to_string(), "notes/alpha.md".to_string())]
                    .into_iter()
                    .collect(),
            },
            effective_title: "Share".to_string(),
            sharing: crystalline_core::Sharing::Proposal,
        };
        let v = share_plan_json(&plan, Some(root));
        assert_eq!(v["changes"][0]["path"], "notes/Alpha.md");
        assert_eq!(v["changes"][0]["last_author"], json!("human:ada"));
    }

    /// A listing, the activity log and a dotfile never take part in the
    /// comparison, at the root or under a folder; an ordinary engram does.
    #[test]
    fn takes_part_in_local_change_skips_listings_logs_and_dotfiles() {
        assert!(takes_part_in_local_change("notes/a.md"));
        for path in [
            "index.md",
            "notes/index.md",
            "log.md",
            "notes/log.md",
            ".hidden.md",
        ] {
            assert!(!takes_part_in_local_change(path), "{path} takes no part");
        }
    }

    /// One row carries the digest of the current side, both sizes and the
    /// engram whichever side holds it, and a file that is not text says so
    /// instead of pretending to be an engram.
    #[test]
    fn a_change_entry_reads_sizes_digest_and_the_engram_from_the_present_side() {
        let base = engram_source("Plan", None);
        let current = engram_source("Replan", None);
        let modified = change_entry_json(
            "plan.md",
            "modified",
            Some(base.as_bytes()),
            Some(current.as_bytes()),
        );
        assert_eq!(
            modified["sha"],
            json!(crate::engine::sha256_hex(current.as_bytes()))
        );
        assert_eq!(modified["size_before"], json!(base.len()));
        assert_eq!(modified["size_after"], json!(current.len()));
        assert_eq!(modified["binary"], json!(false));
        assert_eq!(
            modified["engram"]["title"],
            json!("Replan"),
            "the side a reader is about to see: {modified}"
        );

        let deleted = change_entry_json("plan.md", "deleted", Some(base.as_bytes()), None);
        assert_eq!(
            deleted["sha"],
            Value::Null,
            "a deletion has no current side"
        );
        assert_eq!(deleted["size_after"], Value::Null);
        assert_eq!(
            deleted["engram"]["title"],
            json!("Plan"),
            "the only side left is the base's: {deleted}"
        );

        let png = change_entry_json("assets/logo.png", "added", None, Some(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(png["binary"], json!(true));
        assert_eq!(png["engram"], Value::Null);
        assert_eq!(png["size_before"], Value::Null);
    }

    /// A cap withholds both texts and says so; without one both are answered;
    /// a side that is not text is withheld for being binary rather than big.
    #[test]
    fn a_change_detail_withholds_text_above_the_cap_and_for_binary() {
        let capped =
            change_detail_json("a.md", "modified", Some(b"12345"), Some(b"123456"), Some(5));
        assert_eq!(capped["too_large"], json!(true), "{capped}");
        assert_eq!(capped["base"], Value::Null);
        assert_eq!(capped["current"], Value::Null);

        let whole = change_detail_json("a.md", "modified", Some(b"12345"), Some(b"123456"), None);
        assert_eq!(whole["too_large"], json!(false));
        assert_eq!(whole["base"], json!("12345"));
        assert_eq!(whole["current"], json!("123456"));

        let png = change_detail_json(
            "assets/logo.png",
            "added",
            None,
            Some(b"\x89PNG\r\n\x1a\n"),
            None,
        );
        assert_eq!(png["too_large"], json!(false), "big is not why: {png}");
        assert_eq!(png["current"], Value::Null);
        assert_eq!(png["size_after"], json!(8));
    }

    /// The whole point of the detail block, over the delta that misled a
    /// reader: one added file, one modified file, one deleted file and two
    /// refreshed folder listings.
    ///
    /// Each path lands in its own bucket, the listings are counted and named
    /// nowhere, and the three arrays sum to exactly the `local_changes` the
    /// bare count reports - so a reader can trust that naming the work and
    /// counting it are the same measurement. The deletion is the assertion
    /// that earns the test: it is on nobody's filesystem, so it is the one
    /// change kind a caller cannot find any other way.
    #[test]
    fn local_change_detail_names_each_change_in_its_own_bucket() {
        let (_dir, root, state_dir) = tracked_domain_sharing_indexes();
        std::fs::create_dir_all(root.join("runbooks")).unwrap();
        std::fs::write(root.join("added.md"), engram_source("Added", None)).unwrap();
        std::fs::write(root.join("modified.md"), engram_source("Modified", None)).unwrap();
        std::fs::write(root.join("index.md"), "# listing\n").unwrap();
        std::fs::write(root.join("runbooks/index.md"), "# listing\n").unwrap();

        // The base snapshot knows a different `modified.md` and a `gone.md`
        // that is no longer on disk at all.
        let mut state = OriginState::load(&state_dir).unwrap().unwrap();
        for path in ["modified.md", "gone.md"] {
            state.files.insert(
                path.to_string(),
                crystalline_remote::state::BaseStamp {
                    sha256: "aa".repeat(32),
                    size: 1,
                },
            );
        }
        state.save(&state_dir).unwrap();

        let detail = local_change_detail(&root, &state_dir, crystalline_core::ReflectionMode::Off)
            .expect("the domain has origin state");
        assert_eq!(detail["added"], json!(["added.md"]));
        assert_eq!(detail["modified"], json!(["modified.md"]));
        assert_eq!(
            detail["deleted"],
            json!(["gone.md"]),
            "a deleted file is on no filesystem, so this is the only place it can be seen"
        );
        assert_eq!(detail["generated_indexes"], json!(2));

        let named = ["added", "modified", "deleted"]
            .iter()
            .map(|key| detail[*key].as_array().unwrap().len())
            .sum::<usize>();
        let counted = unshared_work(&root, &state_dir).unwrap().count();
        assert_eq!(
            named, counted,
            "naming the work and counting it are one measurement: {detail}"
        );
        assert_eq!(named, 3);
    }

    /// Both walks here count against the chain tip, not the trunk, so a file
    /// an open layer already carries reaches neither the count the share
    /// nudge reads nor the detail the CLI's `--files` list draws. Counting
    /// against the trunk here would tell somebody to share what they have
    /// already shared, and name the file while the badge beside it left the
    /// file out.
    #[test]
    fn a_stacked_layers_own_files_reach_neither_the_count_nor_the_detail() {
        let (_dir, root, state_dir) = tracked_domain();
        let proposed = engram_source("Proposed", None);
        std::fs::write(root.join("proposed.md"), &proposed).unwrap();
        std::fs::write(root.join("fresh.md"), engram_source("Fresh", None)).unwrap();

        // An open layer on a chain this machine knows as a stack, recording
        // exactly the file on disk. No forge is involved: the tip is assembled
        // from the record.
        let mut state = OriginState::load(&state_dir).unwrap().unwrap();
        state.stacks_available = Some(true);
        state.proposals.push(crystalline_remote::state::Proposal {
            number: 7,
            url: "https://example.invalid/7".to_string(),
            branch: "share-7".to_string(),
            title: "Share 1 new engram".to_string(),
            created_at: crystalline_core::time::now(),
            status: crystalline_remote::state::ProposalStatus::Open,
            files: vec![crystalline_remote::state::ProposedFile {
                path: "proposed.md".to_string(),
                change: crystalline_remote::state::ProposedChange::Added,
                sha256: Some({
                    use sha2::{Digest, Sha256};
                    let mut hasher = Sha256::new();
                    hasher.update(proposed.as_bytes());
                    crystalline_index::hex_lower(&hasher.finalize())
                }),
                blob_sha: None,
                size: Some(proposed.len() as u64),
            }],
            head_commit: None,
            pending_head_commit: None,
            base_commit: None,
            review_state: None,
            feedback: Vec::new(),
            updated_at: None,
            author_login: None,
        });
        state.save(&state_dir).unwrap();

        let work = unshared_work(&root, &state_dir).expect("the domain has origin state");
        assert_eq!(
            work.paths,
            vec!["fresh.md".to_string()],
            "the layer's own file is proposed, not unshared"
        );

        let detail = local_change_detail(&root, &state_dir, crystalline_core::ReflectionMode::Off)
            .expect("the domain has origin state");
        assert_eq!(detail["added"], json!(["fresh.md"]));
        assert_eq!(detail["modified"], json!([]));
        assert_eq!(detail["deleted"], json!([]));

        let named = ["added", "modified", "deleted"]
            .iter()
            .map(|key| detail[*key].as_array().unwrap().len())
            .sum::<usize>();
        assert_eq!(
            named,
            work.count(),
            "naming the work and counting it are one measurement: {detail}"
        );
    }

    /// A domain that declares nothing keeps its listings at home, and "at
    /// home" reaches every surface at once: they are not work, they are not
    /// named, and they are not even counted as riding along, because with the
    /// switch at `local` there is no change there to count.
    #[test]
    fn a_domain_that_keeps_its_listings_local_never_counts_them_at_all() {
        let (_dir, root, state_dir) = tracked_domain();
        std::fs::create_dir_all(root.join("runbooks")).unwrap();
        std::fs::write(root.join("alpha.md"), engram_source("Alpha", None)).unwrap();
        std::fs::write(root.join("index.md"), "# listing\n").unwrap();
        std::fs::write(root.join("runbooks/index.md"), "# listing\n").unwrap();

        let work = unshared_work(&root, &state_dir).expect("the domain has origin state");
        assert_eq!(work.paths, vec!["alpha.md".to_string()]);

        let detail = local_change_detail(&root, &state_dir, crystalline_core::ReflectionMode::Off)
            .expect("the domain has origin state");
        assert_eq!(detail["added"], json!(["alpha.md"]));
        assert_eq!(detail["generated_indexes"], json!(0));
    }

    /// A domain whose tree matches its origin says so in three empty arrays,
    /// which is a measurement. A domain that could not be measured at all says
    /// nothing, so the caller can leave the key out rather than claim there is
    /// nothing to share.
    #[test]
    fn local_change_detail_tells_an_empty_delta_from_an_unmeasurable_one() {
        let (dir, root, state_dir) = tracked_domain();
        let detail = local_change_detail(&root, &state_dir, crystalline_core::ReflectionMode::Off)
            .expect("a tracked domain measures");
        assert_eq!(detail["added"], json!([]));
        assert_eq!(detail["modified"], json!([]));
        assert_eq!(detail["deleted"], json!([]));
        assert_eq!(detail["generated_indexes"], json!(0));

        assert_eq!(
            local_change_detail(
                &root,
                &dir.path().join("no-state"),
                crystalline_core::ReflectionMode::Off,
            ),
            None,
            "a domain with no origin state is not a domain with nothing unshared"
        );
    }

    #[test]
    fn unshared_work_is_absent_for_a_domain_with_no_origin_state() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("domain");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("alpha.md"), engram_source("Alpha", None)).unwrap();

        assert_eq!(unshared_work(&root, &dir.path().join("state")), None);
    }

    /// The owned count is the same tolerant read the share plan makes: only a
    /// file whose own frontmatter names the actor counts, and every other
    /// shape is somebody else's or nobody's.
    #[test]
    fn owned_by_counts_only_what_this_actor_last_wrote() {
        let (_dir, root, state_dir) = tracked_domain();
        std::fs::write(
            root.join("mine.md"),
            engram_source("Mine", Some("human:ada")),
        )
        .unwrap();
        std::fs::write(
            root.join("also-mine.md"),
            engram_source("AlsoMine", Some("human:ada")),
        )
        .unwrap();
        std::fs::write(
            root.join("theirs.md"),
            engram_source("Theirs", Some("human:bob")),
        )
        .unwrap();
        std::fs::write(root.join("nobodys.md"), engram_source("Nobodys", None)).unwrap();
        std::fs::write(root.join("broken.md"), "---\nnot: [valid\n").unwrap();

        let work = unshared_work(&root, &state_dir).unwrap();
        assert_eq!(work.count(), 5);
        assert_eq!(work.owned_by(&root, "human:ada"), 2);
        assert_eq!(work.owned_by(&root, "human:bob"), 1);
        assert_eq!(
            work.owned_by(&root, "human:nobody"),
            0,
            "an account that wrote nothing owns nothing"
        );
    }

    #[test]
    fn owned_by_never_claims_a_deleted_file() {
        let (_dir, root, state_dir) = tracked_domain();
        std::fs::write(
            root.join("gone.md"),
            engram_source("Gone", Some("human:ada")),
        )
        .unwrap();
        let mut state = OriginState::load(&state_dir).unwrap().unwrap();
        state.files.insert(
            "gone.md".to_string(),
            crystalline_remote::state::BaseStamp {
                sha256: "aa".repeat(32),
                size: 1,
            },
        );
        state.save(&state_dir).unwrap();
        std::fs::remove_file(root.join("gone.md")).unwrap();

        let work = unshared_work(&root, &state_dir).unwrap();
        assert_eq!(work.paths, vec!["gone.md".to_string()]);
        assert_eq!(
            work.owned_by(&root, "human:ada"),
            0,
            "a file that is gone has no frontmatter left to name anybody"
        );
        assert_eq!(
            work.oldest_change, None,
            "a deletion carries no mtime to age the delta by"
        );
    }

    #[test]
    fn parse_origin_spec_reads_owner_and_repo() {
        let (repo, subpath) = parse_origin_spec("acme/brand-knowledge").unwrap();
        assert_eq!(repo, "acme/brand-knowledge");
        assert_eq!(subpath, None);
    }

    #[test]
    fn parse_origin_spec_reads_a_subpath() {
        let (repo, subpath) = parse_origin_spec("acme/monorepo/teams/brand").unwrap();
        assert_eq!(repo, "acme/monorepo");
        assert_eq!(subpath.as_deref(), Some("teams/brand"));
    }

    #[test]
    fn parse_origin_spec_rejects_a_bare_owner() {
        let err = parse_origin_spec("acme").unwrap_err();
        assert!(err.contains("must look like"), "{err}");
        assert!(err.contains("acme"), "{err}");
    }

    #[test]
    fn parse_origin_spec_rejects_an_empty_repo_segment() {
        assert!(parse_origin_spec("acme/").is_err());
        assert!(parse_origin_spec("/repo").is_err());
        assert!(parse_origin_spec("").is_err());
    }

    #[test]
    fn default_domain_name_slugifies_the_repo_s_last_segment() {
        assert_eq!(
            default_domain_name("acme/brand-knowledge"),
            "brand-knowledge"
        );
        assert_eq!(default_domain_name("acme/Team Notes"), "team-notes");
    }

    #[test]
    fn default_domain_name_falls_back_to_domain_when_the_segment_slugifies_to_nothing() {
        assert_eq!(default_domain_name("acme/---"), "domain");
        assert_eq!(default_domain_name(""), "domain");
    }

    #[test]
    fn default_domain_name_never_derives_a_windows_device_name() {
        assert_eq!(default_domain_name("acme/CON"), "con-2");
        assert!(
            crystalline_core::config::registration::validate_domain_name(&default_domain_name(
                &format!("acme/{}", "x".repeat(200))
            ))
            .is_ok()
        );
    }

    #[test]
    fn default_domain_folder_joins_the_domain_under_the_root() {
        use crystalline_core::config::GlobalConfig;
        let root = GlobalConfig::default().domains_root();
        let folder = default_domain_folder(&root, "brand-knowledge");
        // Normalise separators so the suffix check holds on Windows, where the
        // join appends a backslash (`.crystalline\brand-knowledge`).
        let s = folder.display().to_string().replace('\\', "/");
        assert!(s.ends_with("/.crystalline/brand-knowledge"), "{s}");
        assert!(!s.starts_with('~'), "{s}");
    }

    #[test]
    fn token_host_is_none_for_the_default_github_com_api_url() {
        assert_eq!(token_host(None), None);
        assert_eq!(token_host(Some("https://api.github.com")), None);
        assert_eq!(token_host(Some("https://api.github.com/")), None);
    }

    #[test]
    fn token_host_is_the_bare_host_for_a_ghes_api_url() {
        assert_eq!(
            token_host(Some("https://github.acme.example/api/v3")),
            Some("github.acme.example".to_string())
        );
    }

    #[test]
    fn pull_report_json_carries_the_domain_and_every_field() {
        let report = PullReport {
            up_to_date: false,
            applied: vec!["notes/a.md".to_string()],
            merged: vec![],
            conflicts: vec![],
            proposals: vec![],
            skipped_large: vec![],
            re_baselined: false,
        };
        let v = pull_report_json("eng", &report, Vec::new());
        assert_eq!(v["domain"], "eng");
        assert_eq!(v["up_to_date"], false);
        assert_eq!(v["applied"][0], "notes/a.md");
        assert_eq!(v["re_baselined"], false);
    }

    #[test]
    fn pull_report_json_carries_the_joined_proposal_transitions() {
        let report = PullReport {
            up_to_date: false,
            applied: vec![],
            merged: vec![],
            conflicts: vec![],
            proposals: vec![(7, ProposalStatus::Merged)],
            skipped_large: vec![],
            re_baselined: false,
        };
        let proposals = vec![json!({
            "number": 7,
            "status": ProposalStatus::Merged,
            "url": "https://github.com/acme/brand-knowledge/pull/7",
            "title": "Share Q3 notes",
        })];
        let v = pull_report_json("eng", &report, proposals);
        assert_eq!(v["proposals"][0]["number"], 7);
        assert_eq!(
            v["proposals"][0]["url"],
            "https://github.com/acme/brand-knowledge/pull/7"
        );
        assert_eq!(v["proposals"][0]["title"], "Share Q3 notes");
    }

    /// A `Proposal` fixture with just enough shape for the join tests: a
    /// number, url and title, nothing about its files.
    fn proposal_fixture(
        number: u64,
        url: &str,
        title: &str,
    ) -> crystalline_remote::state::Proposal {
        crystalline_remote::state::Proposal {
            number,
            url: url.to_string(),
            branch: format!("share/{number}"),
            title: title.to_string(),
            created_at: crystalline_core::time::now(),
            status: ProposalStatus::Open,
            files: vec![],
            head_commit: None,
            pending_head_commit: None,
            base_commit: None,
            review_state: None,
            feedback: Vec::new(),
            updated_at: None,
            author_login: None,
        }
    }

    #[test]
    fn proposal_transitions_json_finds_an_open_or_declined_transition_in_state_proposals() {
        let mut state = OriginState::new("acme/brand-knowledge", "main");
        state.proposals.push(proposal_fixture(
            3,
            "https://github.com/acme/brand-knowledge/pull/3",
            "Share glossary edits",
        ));
        let transitions = vec![(3, ProposalStatus::Declined)];

        let v = proposal_transitions_json(&transitions, Some(&state));
        assert_eq!(v.len(), 1);
        assert_eq!(v[0]["number"], 3);
        assert_eq!(
            v[0]["url"],
            "https://github.com/acme/brand-knowledge/pull/3"
        );
        assert_eq!(v[0]["title"], "Share glossary edits");
    }

    #[test]
    fn proposal_transitions_json_finds_a_just_merged_transition_in_state_history() {
        // A merged proposal has already left `proposals` for `history` by the
        // time `ops::pull` returns and saves.
        let mut state = OriginState::new("acme/brand-knowledge", "main");
        let mut merged = proposal_fixture(
            9,
            "https://github.com/acme/brand-knowledge/pull/9",
            "Share onboarding rewrite",
        );
        merged.status = ProposalStatus::Merged;
        state.push_history(merged);
        let transitions = vec![(9, ProposalStatus::Merged)];

        let v = proposal_transitions_json(&transitions, Some(&state));
        assert_eq!(v[0]["number"], 9);
        assert_eq!(
            v[0]["url"],
            "https://github.com/acme/brand-knowledge/pull/9"
        );
        assert_eq!(v[0]["title"], "Share onboarding rewrite");
    }

    #[test]
    fn proposal_transitions_json_degrades_to_number_and_status_when_state_is_absent() {
        let transitions = vec![(11, ProposalStatus::Merged)];
        let v = proposal_transitions_json(&transitions, None);
        assert_eq!(v[0]["number"], 11);
        assert!(v[0]["url"].is_null());
        assert!(v[0]["title"].is_null());
    }

    #[test]
    fn proposal_transitions_json_degrades_to_number_and_status_when_no_match_is_found() {
        let state = OriginState::new("acme/brand-knowledge", "main");
        let transitions = vec![(42, ProposalStatus::Declined)];
        let v = proposal_transitions_json(&transitions, Some(&state));
        assert_eq!(v[0]["number"], 42);
        assert!(v[0]["url"].is_null());
        assert!(v[0]["title"].is_null());
    }

    #[test]
    fn status_report_json_carries_the_domain_and_every_field() {
        let report = OriginStatusReport {
            repo: "acme/brand-knowledge".to_string(),
            branch: "main".to_string(),
            base_commit: "abc123".to_string(),
            behind: Some(true),
            local_changes: 2,
            skipped_large: vec![],
            open_proposals: vec![],
            declined_proposals: vec![],
            merged_unconsumed: vec![],
            conflicts: vec![],
            last_checked: None,
            amended_upstream: vec![],
            stack_number: None,
            stack_wedged: vec![],
            repair_pending: false,
            kept_branches: Vec::new(),
            stack_link_pending: false,
            direct_refused: Vec::new(),
            direct_shares: vec![crystalline_remote::state::DirectShare {
                sha: "c0ffee".to_string(),
                url: Some("https://forge.test/acme/brand-knowledge/commit/c0ffee".to_string()),
                title: "Refine the brand voice".to_string(),
                shared_at: crystalline_core::time::now(),
                author_login: Some("instance-gh".to_string()),
                files: vec![crystalline_remote::state::ProposedFile {
                    path: "notes/new.md".to_string(),
                    change: crystalline_remote::state::ProposedChange::Added,
                    sha256: None,
                    blob_sha: None,
                    size: None,
                }],
            }],
        };
        let v = status_report_json("eng", &report, None, None, None);
        assert_eq!(v["domain"], "eng");
        assert_eq!(v["repo"], "acme/brand-knowledge");
        assert_eq!(v["behind"], true);
        assert_eq!(v["local_changes"], 2);
        assert!(v["probe_error"].is_null());
        // Emitted always, empty rather than absent, so a reader never has to
        // tell "nothing merged" from "this build does not report it".
        assert_eq!(v["merged_unconsumed"], json!([]));
        // The commits this machine put straight on the branch, named rather
        // than listed out: a status glance says what landed, not which files
        // each commit carried.
        assert_eq!(v["direct_shares"][0]["sha"], "c0ffee", "{v}");
        assert_eq!(v["direct_shares"][0]["author_login"], "instance-gh", "{v}");
        assert!(v["direct_shares"][0].get("files").is_none(), "{v}");
        assert!(v["direct_refused"].is_null(), "{v}");
    }

    #[test]
    fn the_status_names_a_recorded_refusal_with_its_line() {
        let report = OriginStatusReport {
            repo: "acme/kb".to_string(),
            branch: "main".to_string(),
            base_commit: "abc123".to_string(),
            behind: Some(false),
            local_changes: 1,
            skipped_large: vec![],
            open_proposals: vec![],
            declined_proposals: vec![],
            merged_unconsumed: vec![],
            conflicts: vec![],
            last_checked: None,
            amended_upstream: vec![],
            stack_number: None,
            stack_wedged: vec![],
            repair_pending: false,
            kept_branches: Vec::new(),
            stack_link_pending: false,
            direct_shares: vec![],
            direct_refused: vec![refused_for(Some("alice")), refused_for(None)],
        };
        let refusal = viewer_refusal(&report, Some(Some("alice")), Sharing::Direct);
        assert_eq!(refusal, Some(&report.direct_refused[0]));
        let v = status_report_json("kb", &report, None, None, refusal);
        assert_eq!(v["direct_refused"]["branch"], "main", "{v}");
        assert_eq!(
            v["direct_refused"]["line"],
            "Direct commits to main are refused for you, so your shares go as proposals."
        );
        let v = status_report_json("kb", &report, None, None, None);
        assert!(v["direct_refused"].is_null(), "{v}");
    }

    fn refused_for(login: Option<&str>) -> crystalline_remote::state::DirectRefusal {
        crystalline_remote::state::DirectRefusal {
            login: login.map(str::to_string),
            branch: "main".to_string(),
            message: "Changes must be made through a pull request.".to_string(),
            refused_at: crystalline_core::time::now(),
        }
    }

    /// Each caller sees the refusal of their own login and nobody else's; a
    /// caller with no resolvable login sees none, and a proposal domain shows
    /// none to anyone.
    #[test]
    fn a_status_shows_only_the_callers_own_refusal_and_only_on_a_direct_domain() {
        let mut report = poll_status_fixture();
        report.direct_refused = vec![refused_for(Some("alice")), refused_for(None)];
        assert_eq!(
            viewer_refusal(&report, Some(Some("alice")), Sharing::Direct),
            Some(&report.direct_refused[0])
        );
        assert_eq!(
            viewer_refusal(&report, Some(None), Sharing::Direct),
            Some(&report.direct_refused[1])
        );
        assert_eq!(
            viewer_refusal(&report, Some(Some("bob")), Sharing::Direct),
            None
        );
        assert_eq!(viewer_refusal(&report, None, Sharing::Direct), None);
        assert_eq!(
            viewer_refusal(&report, Some(Some("alice")), Sharing::Proposal),
            None
        );
    }

    /// The merged-but-unpulled numbers ride both status shapes, because both
    /// are read by a caller deciding what to do next: one explains a refused
    /// withdrawal, the other says a pull is owed.
    #[test]
    fn both_status_shapers_name_the_merged_proposals_no_pull_has_consumed() {
        let mut report = poll_status_fixture();
        report.merged_unconsumed = vec![4, 9];
        assert_eq!(
            status_report_json("eng", &report, None, None, None)["merged_unconsumed"],
            json!([4, 9])
        );
        assert_eq!(
            origin_poll_status_json("eng", &report, None, None, None)["merged_unconsumed"],
            json!([4, 9])
        );
    }

    #[test]
    fn status_report_json_names_the_stack_and_its_debts() {
        let report = OriginStatusReport {
            repo: "acme/brand-knowledge".to_string(),
            branch: "main".to_string(),
            base_commit: "abc123".to_string(),
            behind: Some(false),
            local_changes: 0,
            skipped_large: vec![],
            open_proposals: vec![],
            declined_proposals: vec![],
            merged_unconsumed: vec![],
            conflicts: vec![],
            last_checked: None,
            amended_upstream: vec![],
            stack_number: Some(42),
            stack_wedged: vec![7],
            repair_pending: true,
            kept_branches: Vec::new(),
            stack_link_pending: true,
            direct_refused: Vec::new(),
            direct_shares: Vec::new(),
        };
        let v = status_report_json("eng", &report, None, None, None);
        assert_eq!(v["stack_number"], 42);
        assert_eq!(v["stack_wedged"], json!([7]));
        assert_eq!(v["repair_pending"], true);
        assert_eq!(v["stack_link_pending"], true);
    }

    #[test]
    fn status_report_json_keeps_the_stack_fields_present_when_nothing_is_stacked() {
        let report = OriginStatusReport {
            repo: "acme/brand-knowledge".to_string(),
            branch: "main".to_string(),
            base_commit: "abc123".to_string(),
            behind: Some(false),
            local_changes: 0,
            skipped_large: vec![],
            open_proposals: vec![],
            declined_proposals: vec![],
            merged_unconsumed: vec![],
            conflicts: vec![],
            last_checked: None,
            amended_upstream: vec![],
            stack_number: None,
            stack_wedged: vec![],
            repair_pending: false,
            kept_branches: Vec::new(),
            stack_link_pending: false,
            direct_refused: Vec::new(),
            direct_shares: Vec::new(),
        };
        let v = status_report_json("eng", &report, None, None, None);
        assert!(v["stack_number"].is_null(), "{v}");
        assert_eq!(v["stack_wedged"], json!([]));
        assert_eq!(v["repair_pending"], false);
        assert_eq!(v["stack_link_pending"], false);
    }

    #[test]
    fn status_report_json_carries_a_probe_error_verbatim() {
        let report = OriginStatusReport {
            repo: "acme/brand-knowledge".to_string(),
            branch: "main".to_string(),
            base_commit: "abc123".to_string(),
            behind: None,
            local_changes: 0,
            skipped_large: vec![],
            open_proposals: vec![],
            declined_proposals: vec![],
            merged_unconsumed: vec![],
            conflicts: vec![],
            last_checked: None,
            amended_upstream: vec![],
            stack_number: None,
            stack_wedged: vec![],
            repair_pending: false,
            kept_branches: Vec::new(),
            stack_link_pending: false,
            direct_refused: Vec::new(),
            direct_shares: Vec::new(),
        };
        let message = RemoteError::offline("api.github.com", "connection refused").to_string();
        let v = status_report_json("eng", &report, Some(message.clone()), None, None);
        assert_eq!(v["probe_error"], message);
    }

    fn poll_status_fixture() -> OriginStatusReport {
        OriginStatusReport {
            repo: "acme/brand-knowledge".to_string(),
            branch: "main".to_string(),
            base_commit: "abc123".to_string(),
            behind: None,
            local_changes: 0,
            skipped_large: vec![],
            open_proposals: vec![proposal_fixture(
                1,
                "https://github.com/acme/brand-knowledge/pull/1",
                "Share glossary edits",
            )],
            declined_proposals: vec![],
            merged_unconsumed: vec![],
            conflicts: vec![],
            last_checked: None,
            amended_upstream: vec![],
            stack_number: None,
            stack_wedged: vec![],
            repair_pending: false,
            kept_branches: Vec::new(),
            stack_link_pending: false,
            direct_refused: Vec::new(),
            direct_shares: Vec::new(),
        }
    }

    #[test]
    fn origin_poll_status_json_carries_the_domain_and_every_field() {
        let report = poll_status_fixture();
        let next_due = time::now();
        let outcome = (
            DomainPollOutcome::Applied {
                applied: 2,
                conflicts: 0,
            },
            next_due,
        );
        let counted_at = time::parse_rfc3339("2026-01-02T03:04:05Z").unwrap().stamp();
        let v = origin_poll_status_json(
            "eng",
            &report,
            Some((3, counted_at)),
            Some(next_due),
            Some(&outcome),
        );
        assert_eq!(v["domain"], "eng");
        assert_eq!(v["repo"], "acme/brand-knowledge");
        assert_eq!(v["branch"], "main");
        assert_eq!(v["open_proposals"], 1);
        assert_eq!(v["declined_proposals"], 0);
        assert_eq!(v["conflicts"], 0);
        assert_eq!(v["local_changes"], 3);
        assert_eq!(v["local_changes_at"], time::serde::stamp_json(counted_at));
        assert_eq!(v["next_due"], time::serde::stamp_json(next_due));
        assert_eq!(v["last_result"]["outcome"], "applied");
        assert_eq!(v["last_result"]["applied"], 2);
        assert_eq!(v["last_result"]["at"], time::serde::stamp_json(next_due));
    }

    #[test]
    fn origin_poll_status_json_names_the_stack_and_its_debts() {
        let mut report = poll_status_fixture();
        report.stack_number = Some(42);
        report.stack_wedged = vec![7, 9];
        report.repair_pending = true;
        report.stack_link_pending = true;
        let v = origin_poll_status_json("eng", &report, None, None, None);
        assert_eq!(v["stack_number"], 42);
        assert_eq!(v["stack_wedged"], json!([7, 9]));
        assert_eq!(v["repair_pending"], true);
        assert_eq!(v["stack_link_pending"], true);

        // Present and quiet rather than absent when nothing is stacked: the
        // overview reads the same shape whichever path the domain is on.
        let plain = origin_poll_status_json("eng", &poll_status_fixture(), None, None, None);
        assert!(plain["stack_number"].is_null(), "{plain}");
        assert_eq!(plain["stack_wedged"], json!([]));
        assert_eq!(plain["repair_pending"], false);
        assert_eq!(plain["stack_link_pending"], false);
    }

    #[test]
    fn a_kept_branch_travels_with_its_message_in_both_shapes() {
        use crystalline_remote::state::{BranchKept, KeptKind, QueuedBranch, RetireWhy};
        let mut report = poll_status_fixture();
        report.kept_branches = vec![QueuedBranch {
            number: 3,
            branch: "crystalline/share-1".to_string(),
            onto: "main".to_string(),
            why: RetireWhy::Merged,
            kept: Some(BranchKept {
                blocked_by: Some(7),
                reason: "GitHub returned an unexpected answer (status 422): nope".to_string(),
                kind: KeptKind::Base,
            }),
        }];
        let expected = json!([{
            "branch": "crystalline/share-1",
            "number": 3,
            "onto": "main",
            "why": "merged",
            "kind": "base",
            "blocked_by": 7,
            "reason": "GitHub returned an unexpected answer (status 422): nope",
            "message": "Branch crystalline/share-1 is kept: pull request #7 is based on it and could not be moved to main. The next sync tries again.",
        }]);
        assert_eq!(
            status_report_json("eng", &report, None, None, None)["kept_branches"],
            expected
        );
        assert_eq!(
            origin_poll_status_json("eng", &report, None, None, None)["kept_branches"],
            expected
        );

        // Present and empty rather than absent when nothing is kept.
        let plain = poll_status_fixture();
        assert_eq!(
            status_report_json("eng", &plain, None, None, None)["kept_branches"],
            json!([])
        );
        assert_eq!(
            origin_poll_status_json("eng", &plain, None, None, None)["kept_branches"],
            json!([])
        );
    }

    #[test]
    fn origin_poll_status_json_is_null_for_next_due_and_last_result_when_absent() {
        // The report's own count is not read: it says 7 and no walk has counted.
        let mut report = poll_status_fixture();
        report.local_changes = 7;
        let v = origin_poll_status_json("eng", &report, None, None, None);
        for key in [
            "next_due",
            "last_result",
            "local_changes",
            "local_changes_at",
        ] {
            assert_eq!(v.get(key), Some(&Value::Null), "{key}: {v}");
        }
    }

    #[test]
    fn poll_outcome_json_shapes_every_variant() {
        assert_eq!(
            poll_outcome_json(&DomainPollOutcome::UpToDate)["outcome"],
            "up_to_date"
        );
        let applied = poll_outcome_json(&DomainPollOutcome::Applied {
            applied: 4,
            conflicts: 1,
        });
        assert_eq!(applied["outcome"], "applied");
        assert_eq!(applied["applied"], 4);
        assert_eq!(applied["conflicts"], 1);
        let error = poll_outcome_json(&DomainPollOutcome::Error("offline".to_string()));
        assert_eq!(error["outcome"], "error");
        assert_eq!(error["error"], "offline");
    }

    #[test]
    fn is_probe_transport_error_is_true_for_offline_rate_limited_and_auth_expired() {
        assert!(is_probe_transport_error(&RemoteError::offline(
            "api.github.com",
            "connection refused"
        )));
        assert!(is_probe_transport_error(&RemoteError::RateLimited {
            reset: None,
            answer: None,
        }));
        assert!(is_probe_transport_error(&RemoteError::auth_expired()));
    }

    #[test]
    fn is_probe_transport_error_is_false_for_a_domain_or_state_error() {
        assert!(!is_probe_transport_error(&RemoteError::RepoNotFound {
            repo: "acme/brand-knowledge".to_string(),
            answer: None,
        }));
        assert!(!is_probe_transport_error(&RemoteError::State(
            "corrupt".to_string()
        )));
    }

    #[test]
    fn propose_outcome_json_shapes_a_proposed_outcome() {
        let outcome = ProposeOutcome::Proposed(ops::ProposeReport {
            url: "https://github.com/acme/brand-knowledge/pull/3".to_string(),
            number: 3,
            branch: "crystalline/share-brand-240101120000".to_string(),
            added: vec!["notes/new.md".to_string()],
            updated: vec![],
            deleted: vec![],
            skipped_large: vec![],
            summary: "Shares 1 new engram.".to_string(),
            stack_number: None,
            stack_position: None,
        });
        let v = propose_outcome_json(&outcome);
        assert_eq!(v["outcome"], "proposed");
        assert_eq!(v["number"], 3);
        assert_eq!(v["added"][0], "notes/new.md");
        assert_eq!(v["summary"], "Shares 1 new engram.");
    }

    #[test]
    fn propose_outcome_json_shapes_an_updated_outcome_under_a_proposal_key() {
        let outcome = ProposeOutcome::Updated(ops::ProposeReport {
            url: "https://github.com/acme/brand-knowledge/pull/3".to_string(),
            number: 3,
            branch: "crystalline/share-brand-240101120000".to_string(),
            added: vec![],
            updated: vec!["notes/a.md".to_string()],
            deleted: vec![],
            skipped_large: vec![],
            summary: "Refines 1 engram.".to_string(),
            stack_number: None,
            stack_position: None,
        });
        let v = propose_outcome_json(&outcome);
        assert_eq!(v["outcome"], "updated");
        assert_eq!(v["proposal"]["number"], 3);
        assert_eq!(v["proposal"]["updated"][0], "notes/a.md");
        assert_eq!(v["proposal"]["summary"], "Refines 1 engram.");
    }

    #[test]
    fn propose_outcome_json_carries_the_stack_number_and_position() {
        let outcome = ProposeOutcome::Proposed(ops::ProposeReport {
            url: "https://github.com/acme/brand-knowledge/pull/8".to_string(),
            number: 8,
            branch: "crystalline/share-brand-240101120000".to_string(),
            added: vec![],
            updated: vec![],
            deleted: vec![],
            skipped_large: vec![],
            summary: "Shares 1 new engram.".to_string(),
            stack_number: Some(42),
            stack_position: Some((2, 2)),
        });
        let v = propose_outcome_json(&outcome);
        assert_eq!(v["stack_number"], 42);
        assert_eq!(v["stack_position"], json!([2, 2]));
    }

    #[test]
    fn propose_outcome_json_carries_the_stack_fields_on_an_amended_layer_too() {
        let outcome = ProposeOutcome::Updated(ops::ProposeReport {
            url: "https://github.com/acme/brand-knowledge/pull/8".to_string(),
            number: 8,
            branch: "crystalline/share-brand-240101120000".to_string(),
            added: vec![],
            updated: vec!["notes/a.md".to_string()],
            deleted: vec![],
            skipped_large: vec![],
            summary: "Refines 1 engram.".to_string(),
            stack_number: Some(42),
            stack_position: Some((1, 3)),
        });
        let v = propose_outcome_json(&outcome);
        assert_eq!(v["proposal"]["stack_number"], 42);
        assert_eq!(v["proposal"]["stack_position"], json!([1, 3]));
    }

    #[test]
    fn propose_outcome_json_leaves_the_stack_fields_null_off_the_stacked_path() {
        let outcome = ProposeOutcome::Proposed(ops::ProposeReport {
            url: "https://github.com/acme/brand-knowledge/pull/3".to_string(),
            number: 3,
            branch: "crystalline/share-brand-240101120000".to_string(),
            added: vec![],
            updated: vec![],
            deleted: vec![],
            skipped_large: vec![],
            summary: "Shares 1 new engram.".to_string(),
            stack_number: None,
            stack_position: None,
        });
        let v = propose_outcome_json(&outcome);
        assert!(v["stack_number"].is_null(), "{v}");
        assert!(v["stack_position"].is_null(), "{v}");
    }

    #[test]
    fn propose_outcome_json_shapes_a_proposal_diverged_outcome_with_guidance() {
        let outcome = ProposeOutcome::ProposalDiverged {
            number: 3,
            url: "https://github.com/acme/brand-knowledge/pull/3".to_string(),
            branch: "crystalline/share-brand-240101120000".to_string(),
        };
        let v = propose_outcome_json(&outcome);
        assert_eq!(v["outcome"], "proposal_diverged");
        assert_eq!(v["proposal"]["number"], 3);
        assert_eq!(
            v["proposal"]["branch"],
            "crystalline/share-brand-240101120000"
        );
        assert_eq!(v["guidance"], DIVERGED_GUIDANCE);
    }

    #[test]
    fn share_plan_json_names_the_action_and_every_change() {
        use crystalline_remote::changes::{LocalChange, LocalChanges};
        let plan = ops::SharePlan {
            note: None,
            action: ops::PlannedAction::Update {
                number: 4,
                url: "https://github.com/acme/brand-knowledge/pull/4".to_string(),
            },
            changes: LocalChanges {
                changes: vec![
                    LocalChange::Added {
                        path: "notes/new.md".to_string(),
                        sha256: "aa".to_string(),
                    },
                    LocalChange::Deleted {
                        path: "notes/old.md".to_string(),
                    },
                    LocalChange::Modified {
                        path: "notes/kept.md".to_string(),
                        sha256: "bb".to_string(),
                    },
                ],
                skipped_large: vec![],
                ..Default::default()
            },
            effective_title: "Share updates from brand".to_string(),
            sharing: crystalline_core::Sharing::Proposal,
        };
        let v = share_plan_json(&plan, Some(Path::new("/nowhere")));
        assert_eq!(v["action"], "update");
        assert_eq!(v["number"], 4);
        assert_eq!(v["url"], "https://github.com/acme/brand-knowledge/pull/4");
        assert_eq!(v["effective_title"], "Share updates from brand");
        // Each change carries the digest of its own current side, which is what
        // a discard from this plan sends back as the version it looked at; a
        // deletion has no current side and so none.
        assert_eq!(
            v["changes"][0],
            json!({"path": "notes/new.md", "kind": "added", "sha": "aa", "last_author": null})
        );
        assert_eq!(
            v["changes"][1],
            json!({"path": "notes/old.md", "kind": "deleted", "sha": null, "last_author": null})
        );
        assert_eq!(
            v["changes"][2],
            json!({"path": "notes/kept.md", "kind": "modified", "sha": "bb", "last_author": null})
        );
    }

    /// Every shape the working tree can hand a plan, and the one rule they
    /// answer to: an engram that records who wrote it says so, and everything
    /// else is simply unattributed.
    ///
    /// The three "everything else" cases are the ones the browser's
    /// preselection depends on being quiet: a file with no `generated` block
    /// (somebody edited it in an editor), a file that does not parse (they are
    /// still editing it) and a file that is gone (they deleted it). A plan
    /// that failed on any of them would take the whole share dialog down with
    /// it.
    #[test]
    fn a_plan_names_the_actor_that_wrote_each_change_where_there_is_one() {
        use crystalline_remote::changes::{LocalChange, LocalChanges};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join("written.md"),
            "---\ntype: engram\ntitle: Written\npermalink: written\ntags:\n  - t\nstatus: stable\nrecorded_at: 2026-01-01\ngenerated: { by: human:ada, at: 2026-08-29T09:00:00+00:00 }\n---\n\nBody.\n",
        )
        .unwrap();
        std::fs::write(
            root.join("hand-written.md"),
            "---\ntype: engram\ntitle: Hand\npermalink: hand\ntags:\n  - t\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\nBody.\n",
        )
        .unwrap();
        std::fs::write(root.join("broken.md"), "---\nnot: [valid\n").unwrap();

        let changed = |path: &str| LocalChange::Modified {
            path: path.to_string(),
            sha256: "aa".to_string(),
        };
        let plan = ops::SharePlan {
            note: None,
            action: ops::PlannedAction::Create,
            changes: LocalChanges {
                changes: vec![
                    changed("written.md"),
                    changed("hand-written.md"),
                    changed("broken.md"),
                    LocalChange::Deleted {
                        path: "gone.md".to_string(),
                    },
                ],
                skipped_large: vec![],
                ..Default::default()
            },
            effective_title: "Share".to_string(),
            sharing: crystalline_core::Sharing::Proposal,
        };
        let v = share_plan_json(&plan, Some(root));
        let authors: Vec<&Value> = v["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| &c["last_author"])
            .collect();
        assert_eq!(authors[0], &json!("human:ada"));
        for (at, why) in [
            (1, "an engram with no provenance"),
            (2, "frontmatter mid-edit"),
            (3, "a file that is gone"),
        ] {
            assert_eq!(authors[at], &Value::Null, "{why} is unattributed: {v}");
        }
    }

    /// [`share_plan_json`] over a working tree that holds nothing, for the
    /// plans whose change lists are empty anyway: no path is read, so no
    /// fixture is needed to shape one.
    fn plan_json(plan: &ops::SharePlan) -> Value {
        share_plan_json(plan, Some(Path::new("/nowhere")))
    }

    #[test]
    fn share_plan_json_shapes_the_remaining_actions() {
        use crystalline_remote::changes::LocalChanges;
        let plan = |action| ops::SharePlan {
            note: None,
            action,
            changes: LocalChanges::default(),
            effective_title: String::new(),
            sharing: crystalline_core::Sharing::Proposal,
        };
        assert_eq!(
            plan_json(&plan(ops::PlannedAction::Create))["action"],
            "create"
        );
        assert_eq!(
            plan_json(&plan(ops::PlannedAction::NothingToShare))["action"],
            "nothing_to_share"
        );
        let conflicts = plan_json(&plan(ops::PlannedAction::ConflictsPending { count: 2 }));
        assert_eq!(conflicts["action"], "conflicts_pending");
        assert_eq!(conflicts["count"], 2);
        let diverged = plan_json(&plan(ops::PlannedAction::ProposalDiverged {
            number: 9,
            url: "https://github.test/pull/9".to_string(),
            branch: "crystalline/share-brand".to_string(),
        }));
        assert_eq!(diverged["action"], "proposal_diverged");
        assert_eq!(diverged["number"], 9);
        assert_eq!(diverged["branch"], "crystalline/share-brand");
    }

    #[test]
    fn a_draft_conflicts_refusal_marks_each_conflict_as_a_draft() {
        let conflict = DraftConflict {
            id: "d0000000".to_string(),
            path: "plan.md".to_string(),
            kind: crate::draft_merge::DraftConflictKind::EditEdit,
            moved_from: None,
            file: false,
            other: None,
            page_kind: None,
        };
        let refused = draft_conflicts_pending_json(&[conflict]);
        assert_eq!(refused["outcome"], "conflicts_pending");
        assert_eq!(refused["count"], 1);
        assert_eq!(refused["conflicts"][0]["id"], "d0000000");
        assert_eq!(refused["conflicts"][0]["kind"], "EditEdit");
        assert_eq!(refused["conflicts"][0]["draft"], true);
    }

    #[test]
    fn a_fallback_is_the_proposal_receipt_with_its_line() {
        let report = ops::ProposeReport {
            url: "https://github.com/acme/kb/pull/9".to_string(),
            number: 9,
            branch: "crystalline/share-kb-1".to_string(),
            added: vec!["notes/a.md".to_string()],
            updated: vec![],
            deleted: vec![],
            skipped_large: vec![],
            summary: "Share 1 new engram".to_string(),
            stack_number: None,
            stack_position: None,
        };
        let v = propose_outcome_json(&ProposeOutcome::FellBack {
            report,
            refused_branch: "main".to_string(),
        });
        assert_eq!(v["outcome"], "proposed");
        assert_eq!(v["number"], 9);
        assert_eq!(v["fell_back"], true);
        assert_eq!(
            v["note"],
            "The branch main does not accept direct commits from you, so this share opened a proposal."
        );
    }

    #[test]
    fn a_commit_that_cleared_a_refusal_says_direct_commits_work_again() {
        let v = propose_outcome_json(&ProposeOutcome::Committed(ops::CommitReport {
            sha: "9f2c".to_string(),
            url: None,
            branch: "main".to_string(),
            added: vec!["notes/b.md".to_string()],
            updated: vec![],
            deleted: vec![],
            skipped_large: vec![],
            summary: "Shares 1 new engram.".to_string(),
            refusal_cleared: true,
        }));
        assert_eq!(v["outcome"], "committed");
        assert_eq!(v["note"], "Direct commits to main work for you now.");
    }

    /// A direct share's four answers: what landed, and the three refusals
    /// that are shaped as outcomes rather than errors because each one names
    /// what to do next.
    #[test]
    fn propose_outcome_json_shapes_a_committed_outcome_and_the_three_direct_refusals() {
        let v = propose_outcome_json(&ProposeOutcome::Committed(ops::CommitReport {
            sha: "9f2c".to_string(),
            url: Some("https://github.com/acme/kb/commit/9f2c".to_string()),
            branch: "main".to_string(),
            added: vec!["notes/b.md".to_string()],
            updated: vec![],
            deleted: vec![],
            skipped_large: vec![],
            summary: "Shares 1 new engram.".to_string(),
            refusal_cleared: false,
        }));
        assert_eq!(v["outcome"], "committed");
        assert_eq!(v["sha"], "9f2c");
        assert_eq!(v["url"], "https://github.com/acme/kb/commit/9f2c");
        assert_eq!(v["branch"], "main");
        assert_eq!(v["added"], json!(["notes/b.md"]));
        assert!(v.get("number").is_none(), "a commit has no proposal number");
        assert!(v.get("note").is_none(), "no refusal was cleared");

        let open = propose_outcome_json(&ProposeOutcome::ProposalOpen {
            number: 4,
            url: "https://github.test/pull/4".to_string(),
            title: "Refine".to_string(),
            own: true,
        });
        assert_eq!(open["outcome"], "proposal_open");
        assert_eq!(open["proposal"]["number"], 4);
        assert!(
            open["guidance"]
                .as_str()
                .unwrap()
                .contains("merge or withdraw proposal #4 first")
        );
        assert_eq!(open["own"], true);
        let foreign = propose_outcome_json(&ProposeOutcome::ProposalOpen {
            number: 5,
            url: "https://github.test/pull/5".to_string(),
            title: "Theirs".to_string(),
            own: false,
        });
        assert_eq!(foreign["outcome"], "proposal_open");
        assert_eq!(foreign["own"], false);
        assert_eq!(
            foreign["guidance"],
            "proposal #5 is another person's and is still open; share again once it is merged or closed"
        );

        let protected = propose_outcome_json(&ProposeOutcome::BranchProtected {
            branch: "main".to_string(),
            message: "Changes must be made through a pull request.".to_string(),
            offers_proposal: true,
        });
        assert_eq!(protected["outcome"], "branch_protected");
        assert_eq!(
            protected["message"],
            "Changes must be made through a pull request."
        );
        assert!(
            protected["guidance"]
                .as_str()
                .unwrap()
                .contains("share_changes with as_proposal: true")
        );
        assert_eq!(protected["fallback"], "proposal");
        // While only another login's proposal is open, no proposal is offered.
        let blocked = propose_outcome_json(&ProposeOutcome::BranchProtected {
            branch: "main".to_string(),
            message: "Changes must be made through a pull request.".to_string(),
            offers_proposal: false,
        });
        assert_eq!(blocked["outcome"], "branch_protected");
        assert!(blocked.get("fallback").is_none(), "{blocked}");
        assert_eq!(
            blocked["guidance"],
            "The branch main does not accept direct commits from you (Changes must be made through a pull request.). Another person's proposal is open on this domain, so share again once it is merged or closed."
        );

        let moved = propose_outcome_json(&ProposeOutcome::BranchMoved {
            branch: "main".to_string(),
        });
        assert_eq!(moved["outcome"], "branch_moved");
        assert!(moved["guidance"].as_str().unwrap().contains("share again"));
    }

    /// The two actions only a direct domain plans, and the policy every plan
    /// carries beside its action.
    #[test]
    fn share_plan_json_names_the_commit_and_proposal_open_actions_and_the_policy() {
        use crystalline_remote::changes::LocalChanges;
        let plan = |action| ops::SharePlan {
            note: None,
            action,
            changes: LocalChanges::default(),
            effective_title: String::new(),
            sharing: crystalline_core::Sharing::Direct,
        };
        let commit = plan_json(&plan(ops::PlannedAction::Commit {
            branch: "main".to_string(),
        }));
        assert_eq!(commit["action"], "commit");
        assert_eq!(commit["branch"], "main");
        assert_eq!(commit["sharing"], "direct");
        let open = plan_json(&plan(ops::PlannedAction::ProposalOpen {
            number: 4,
            url: "https://github.test/pull/4".to_string(),
            title: "Refine".to_string(),
            own: true,
        }));
        assert_eq!(open["action"], "proposal_open");
        assert_eq!(open["number"], 4);
        assert_eq!(open["title"], "Refine");
        assert_eq!(open["own"], true);
        let proposal = plan_json(&ops::SharePlan {
            sharing: crystalline_core::Sharing::Proposal,
            ..plan(ops::PlannedAction::Create)
        });
        assert_eq!(proposal["sharing"], "proposal");
    }

    #[test]
    fn share_plan_json_names_the_stack_and_amend_actions() {
        use crystalline_remote::changes::LocalChanges;
        let plan = |action| ops::SharePlan {
            note: None,
            action,
            changes: LocalChanges::default(),
            effective_title: String::new(),
            sharing: crystalline_core::Sharing::Proposal,
        };
        let stack = plan_json(&plan(ops::PlannedAction::StackOnTop {
            top_number: 6,
            top_title: "Share glossary edits".to_string(),
        }));
        assert_eq!(stack["action"], "stack");
        assert_eq!(stack["top_number"], 6);
        assert_eq!(stack["top_title"], "Share glossary edits");
        let amend = plan_json(&plan(ops::PlannedAction::Amend {
            number: 9,
            url: "https://github.test/pull/9".to_string(),
            title: "Refine the glossary".to_string(),
            layers_above: 1,
        }));
        assert_eq!(amend["action"], "amend");
        assert_eq!(amend["number"], 9);
        assert_eq!(amend["url"], "https://github.test/pull/9");
        assert_eq!(
            amend["title"], "Refine the glossary",
            "the amended layer names itself, so the confirm question can too"
        );
        assert_eq!(amend["layers_above"], 1);
    }

    #[test]
    fn withdraw_report_json_carries_the_repair_and_the_unrevertable_paths() {
        let report = ops::WithdrawReport {
            number: 7,
            closed: true,
            skipped_reverts: vec!["notes/d.md".to_string()],
            repaired: true,
            restacked: Some(43),
            ..Default::default()
        };
        let v = withdraw_report_json(&report);
        assert_eq!(v["repaired"], true);
        assert_eq!(v["restacked"], 43);
        assert_eq!(v["skipped_reverts"], json!(["notes/d.md"]));

        // A withdrawal off the stacked path says so rather than staying
        // silent: false, null and an empty list, never absent keys.
        let plain = withdraw_report_json(&ops::WithdrawReport {
            number: 7,
            ..Default::default()
        });
        assert_eq!(plain["repaired"], false);
        assert!(plain["restacked"].is_null(), "{plain}");
        assert_eq!(plain["skipped_reverts"], json!([]));
    }

    #[test]
    fn withdraw_report_json_carries_the_number_and_the_file_lists() {
        let report = ops::WithdrawReport {
            number: 7,
            closed: true,
            restored: vec!["notes/a.md".to_string()],
            deleted: vec!["notes/b.md".to_string()],
            skipped_diverged: vec!["notes/c.md".to_string()],
            skipped_reflection: vec!["reflections/d.md".to_string()],
            ..Default::default()
        };
        let v = withdraw_report_json(&report);
        assert_eq!(v["number"], 7);
        assert_eq!(v["closed"], true);
        assert_eq!(v["status"], "withdrawn");
        assert_eq!(v["restored"][0], "notes/a.md");
        assert_eq!(v["deleted"][0], "notes/b.md");
        assert_eq!(v["skipped_diverged"][0], "notes/c.md");
        assert_eq!(v["skipped_reflection"][0], "reflections/d.md");
    }

    #[test]
    fn status_report_json_decorates_open_proposals_with_amended_upstream() {
        let report = OriginStatusReport {
            repo: "acme/brand-knowledge".to_string(),
            branch: "main".to_string(),
            base_commit: "abc123".to_string(),
            behind: Some(false),
            local_changes: 0,
            skipped_large: vec![],
            open_proposals: vec![
                proposal_fixture(1, "https://github.test/pull/1", "One"),
                proposal_fixture(2, "https://github.test/pull/2", "Two"),
            ],
            declined_proposals: vec![],
            merged_unconsumed: vec![],
            conflicts: vec![],
            last_checked: None,
            amended_upstream: vec![2],
            stack_number: None,
            stack_wedged: vec![],
            repair_pending: false,
            kept_branches: Vec::new(),
            stack_link_pending: false,
            direct_refused: Vec::new(),
            direct_shares: Vec::new(),
        };
        let v = status_report_json("eng", &report, None, None, None);
        assert_eq!(v["open_proposals"][0]["number"], 1);
        assert_eq!(v["open_proposals"][0]["amended_upstream"], false);
        assert_eq!(v["open_proposals"][1]["number"], 2);
        assert_eq!(v["open_proposals"][1]["amended_upstream"], true);
        // The full record travels, feedback included: this is the channel a
        // REST client reads review comments from.
        assert!(v["open_proposals"][0]["feedback"].is_array(), "{v}");
    }

    /// Who shared each layer rides both proposal lists, and rides them the way
    /// every other optional record field does: present as `null` when nothing
    /// is recorded, so a reader tells "nobody named" from "this build does not
    /// report it" without a version check.
    #[test]
    fn status_report_json_names_who_shared_each_proposal() {
        let mut alice = proposal_fixture(1, "https://github.test/pull/1", "One");
        alice.author_login = Some("alice".to_string());
        let bob = proposal_fixture(2, "https://github.test/pull/2", "Two");
        let mut declined = proposal_fixture(3, "https://github.test/pull/3", "Three");
        declined.status = ProposalStatus::Declined;
        declined.author_login = Some("carol".to_string());

        let report = OriginStatusReport {
            repo: "acme/brand-knowledge".to_string(),
            branch: "main".to_string(),
            base_commit: "abc123".to_string(),
            behind: Some(false),
            local_changes: 0,
            skipped_large: vec![],
            open_proposals: vec![alice, bob],
            declined_proposals: vec![declined],
            merged_unconsumed: vec![],
            conflicts: vec![],
            last_checked: None,
            amended_upstream: vec![],
            stack_number: None,
            stack_wedged: vec![],
            repair_pending: false,
            kept_branches: Vec::new(),
            stack_link_pending: false,
            direct_refused: Vec::new(),
            direct_shares: Vec::new(),
        };
        let v = status_report_json("eng", &report, None, None, None);
        assert_eq!(v["open_proposals"][0]["author_login"], "alice");
        assert!(
            v["open_proposals"][1]["author_login"].is_null(),
            "a proposal with no recorded author says so rather than going quiet: {v}"
        );
        assert_eq!(v["declined_proposals"][0]["author_login"], "carol");
    }

    #[test]
    fn propose_outcome_json_shapes_a_nothing_to_share_outcome() {
        let outcome = ProposeOutcome::NothingToShare {
            skipped_large: vec![("notes/huge.md".to_string(), 999)],
        };
        let v = propose_outcome_json(&outcome);
        assert_eq!(v["outcome"], "nothing_to_share");
        assert_eq!(v["skipped_large"][0][0], "notes/huge.md");
    }

    #[test]
    fn resolution_from_maps_mine_and_theirs() {
        assert!(matches!(
            resolution_from(Some("mine"), None).unwrap(),
            ops::Resolution::Mine
        ));
        assert!(matches!(
            resolution_from(Some("theirs"), None).unwrap(),
            ops::Resolution::Theirs
        ));
    }

    #[test]
    fn resolution_from_maps_content_to_merged() {
        let content = b"merged bytes";
        match resolution_from(None, Some(content)).unwrap() {
            ops::Resolution::Merged(bytes) => assert_eq!(bytes, content),
            other => panic!("expected Merged, got {other:?}"),
        }
    }

    #[test]
    fn resolution_from_rejects_neither_keep_nor_content() {
        let err = resolution_from(None, None).unwrap_err();
        assert!(matches!(err, EngineError::Invalid(_)), "{err}");
    }

    #[test]
    fn resolution_from_rejects_both_keep_and_content() {
        let err = resolution_from(Some("mine"), Some(b"x")).unwrap_err();
        assert!(matches!(err, EngineError::Invalid(_)), "{err}");
    }

    #[test]
    fn resolution_from_rejects_an_unrecognized_keep_value() {
        let err = resolution_from(Some("nope"), None).unwrap_err();
        match err {
            EngineError::Invalid(msg) => assert!(msg.contains("nope"), "{msg}"),
            other => panic!("expected Invalid, got {other:?}"),
        }
    }
}

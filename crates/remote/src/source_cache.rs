//! The two answers a machine keeps on disk per source, and nothing else of
//! the server's knowledge: the routing model with its domain list
//! (`routing.json`) and the maintenance status the Stop hook reads
//! (`hook_status.json`), in the source's host folder, each with the etag it
//! came with, the account it was answered for and the last failure to
//! refresh it. A cache written for another account is never read: the
//! answers are scoped to who asked. Beside them, the server's page address
//! template (`web.json`), which is the same for every account.

use std::path::Path;
use std::time::Duration;

use crystalline_core::time::{self, Stamp};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::RemoteError;
use crate::mounts::RemoteDomain;
use crate::server_client::{
    Connection, CtlAnswer, RemoteFailure, SLOW_WORDS, TOKEN_REFUSED_WORDS, TOO_OLD_WORDS,
    UNREACHABLE_WORDS,
};

/// The cached routing model.
pub const ROUTING_FILE: &str = "routing.json";
/// The cached maintenance status.
pub const HOOK_STATUS_FILE: &str = "hook_status.json";
/// The cached page address template of the server (`web_url_template`).
pub const WEB_FILE: &str = "web.json";
/// How old a cache may be before a reader with no daemon calls it stale.
pub const STALE_AFTER: Duration = Duration::from_secs(15 * 60);
/// How much longer than its budget a fetch waits before it stops waiting
/// itself: the request's own limit normally ends it first, and records why.
const GRACE: Duration = Duration::from_millis(500);

/// One cached answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cached {
    /// The account it was answered for.
    pub account: String,
    /// The etag it came with.
    pub etag: String,
    /// When the server last confirmed it.
    #[serde(with = "time::serde::stamp")]
    pub fetched_at: Stamp,
    /// The answer.
    pub data: Value,
    /// Why the last try to refresh it failed, `None` when it succeeded.
    #[serde(default)]
    pub last_failure: Option<String>,
}

/// What a fetch came back with.
#[derive(Debug)]
pub enum Fetched {
    /// The server answered (new data, or the cache confirmed).
    Fresh(Cached),
    /// The server did not answer; this is the last answer it gave.
    Stale {
        /// The cached answer.
        cached: Cached,
        /// Why the server did not answer.
        failure: RemoteFailure,
    },
    /// The server did not answer and nothing is cached.
    Missing(RemoteFailure),
}

/// The cached answer in `host_dir`, when it was answered for `account`.
pub fn read_cached(host_dir: &Path, file: &str, account: &str) -> Option<Cached> {
    let bytes = std::fs::read(host_dir.join(file)).ok()?;
    let cached: Cached = serde_json::from_slice(&bytes).ok()?;
    (cached.account == account).then_some(cached)
}

/// Write an answer, atomically.
pub fn write_cached(host_dir: &Path, file: &str, cached: &Cached) -> Result<(), RemoteError> {
    let bytes = serde_json::to_vec(cached).map_err(|e| RemoteError::State(e.to_string()))?;
    crystalline_core::config::save_bytes(&host_dir.join(file), &bytes)
        .map_err(|e| RemoteError::State(format!("could not save a cached answer: {e}")))
}

/// The server's page address template as its last `engram_facts` answer gave
/// it (`{domain}` and `{permalink}` to fill in), `None` until it answered
/// once or when the file cannot be read.
pub fn read_web_template(host_dir: &Path) -> Option<String> {
    let bytes = std::fs::read(host_dir.join(WEB_FILE)).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value["web_url_template"]
        .as_str()
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

/// Keep `template` as the server's page address template, atomically. Only
/// an answer writes it: a server that fails leaves the last one in place.
pub fn write_web_template(host_dir: &Path, template: &str) -> Result<(), RemoteError> {
    let bytes = serde_json::to_vec(&json!({ "web_url_template": template }))
        .map_err(|e| RemoteError::State(e.to_string()))?;
    crystalline_core::config::save_bytes(&host_dir.join(WEB_FILE), &bytes)
        .map_err(|e| RemoteError::State(format!("could not save the page address template: {e}")))
}

/// `cached` served stale with `failure` recorded in it, or nothing cached.
pub(crate) fn stale_or_missing(
    host_dir: &Path,
    file: &str,
    cached: Option<Cached>,
    failure: RemoteFailure,
) -> Fetched {
    match cached {
        Some(mut cached) => {
            cached.last_failure = Some(failure.to_string());
            let _ = write_cached(host_dir, file, &cached);
            Fetched::Stale { cached, failure }
        }
        None => Fetched::Missing(failure),
    }
}

/// Ask `cmd` with the cached etag, within `budget` overall, and keep what
/// comes back. A source inside its down window answers its failure at once,
/// and the cache is served stale.
pub async fn fetch_cached(
    connection: &Connection,
    cmd: &str,
    file: &str,
    budget: Duration,
) -> Fetched {
    let account = connection.source().account.clone();
    let host_dir = connection.host_dir().to_path_buf();
    let cached = read_cached(&host_dir, file, &account);
    let mut request = json!({ "v": 1, "cmd": cmd });
    if let Some(cached) = &cached {
        request["if_none_match"] = json!(cached.etag);
    }
    let answer = tokio::time::timeout(budget + GRACE, connection.ctl_within(request, budget))
        .await
        .unwrap_or_else(|_| {
            let failure = Err(RemoteFailure::TimedOut {
                source: connection.source().name.clone(),
                url: connection.source().url.clone(),
                after: budget,
            });
            connection.note(&failure);
            failure
        });
    match answer {
        Ok(CtlAnswer::NotModified { .. }) => match cached {
            Some(mut cached) => {
                cached.fetched_at = time::now();
                cached.last_failure = None;
                let _ = write_cached(&host_dir, file, &cached);
                Fetched::Fresh(cached)
            }
            None => Fetched::Missing(RemoteFailure::Refused(
                "the server answered not_modified to a request that held no etag".to_string(),
            )),
        },
        Ok(CtlAnswer::Data { data, etag }) => {
            let fresh = Cached {
                account,
                etag: etag.unwrap_or_default(),
                fetched_at: time::now(),
                data,
                last_failure: None,
            };
            let _ = write_cached(&host_dir, file, &fresh);
            Fetched::Fresh(fresh)
        }
        Err(failure) => stale_or_missing(&host_dir, file, cached, failure),
    }
}

/// The domains a cached or fresh routing model lists. This is where a
/// server's routing bullets enter this machine, so each is cleaned here
/// ([`crate::routing_bullets`]): whatever shows them (the stdio onboarding
/// block, the session-start hook) never prints a line the
/// server wrote on its own.
pub fn remote_domains(routing: &Value) -> Vec<RemoteDomain> {
    routing["domains"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| serde_json::from_value::<RemoteDomain>(row.clone()).ok())
                .map(|mut domain| {
                    domain.bullets = crate::text::routing_bullets(&domain.bullets);
                    domain.hint = domain
                        .hint
                        .map(|h| crate::text::one_line(&h, crate::text::ROUTING_BULLET_CHARS))
                        .filter(|h| !h.is_empty());
                    domain
                })
                .collect()
        })
        .unwrap_or_default()
}

/// What every saved source offered when it last answered: its cached routing
/// model's domains, keyed by source name. A source with no cache yet offers
/// nothing, so it mounts nothing until the poller has asked it.
pub fn cached_offers(
    sources: &crate::sources::SourcesFile,
    remote_dir: &Path,
) -> std::collections::BTreeMap<String, Vec<RemoteDomain>> {
    sources
        .sources
        .iter()
        .filter_map(|s| {
            let cached = read_cached(&s.host_dir(remote_dir), ROUTING_FILE, &s.account)?;
            Some((s.name.clone(), remote_domains(&cached.data)))
        })
        .collect()
}

/// The line for a source whose cached routing could not be confirmed in
/// time: the hook stopped waiting for the daemon before its refresh ended,
/// so the copy may be out of date even though its last refresh succeeded.
pub fn unchecked_line(source: &str, url: &str, fetched_at: Stamp) -> String {
    let when = fetched_at.ymd_hm_utc();
    format!(
        "Note: {source} ({url}) could not be checked in time, so its domains in this routing block are the copy from {when} and may be out of date."
    )
}

/// The one line a stale part of the routing block carries. `failure` is the
/// recorded reason (a [`RemoteFailure`]'s words), `None` for a copy that is
/// merely old. The line names the cause in a fixed sentence per kind (a
/// server that did not answer, a sign-in that ran out, a refused token from
/// the environment, a server too old for
/// the remote protocol, any other error) and never quotes the failure, so no
/// text a server sent reaches the routing block.
pub fn stale_line(source: &str, url: &str, fetched_at: Stamp, failure: Option<&str>) -> String {
    let when = fetched_at.ymd_hm_utc();
    match failure {
        Some(failure) if failure.contains("sign in again") => format!(
            "Note: the sign-in to {source} ({url}) has run out, so its domains in this routing block are the copy from {when} and may be out of date. Ask the user to run: crystalline connect {url}"
        ),
        Some(failure) if failure.contains(TOKEN_REFUSED_WORDS) => format!(
            "Note: {source} ({url}) {TOKEN_REFUSED_WORDS}, so its domains in this routing block are the copy from {when} and may be out of date. Ask the user for a new token."
        ),
        Some(failure) if failure.contains(UNREACHABLE_WORDS) => format!(
            "Note: {source} ({url}) cannot be reached right now, so its domains in this routing block are the copy from {when} and may be out of date."
        ),
        // A server that took the call and did not answer in time: no
        // error was answered, so none is named.
        Some(failure) if failure.contains(SLOW_WORDS) => format!(
            "Note: {source} ({url}) did not answer in time, so its domains in this routing block are the copy from {when} and may be out of date."
        ),
        Some(failure) if failure.contains(TOO_OLD_WORDS) => format!(
            "Note: {source} ({url}) runs a Crystalline older than 0.23, which does not speak the remote protocol, so its domains in this routing block are the copy from {when} and may be out of date."
        ),
        // Never the failure's own words: they can carry what the server sent,
        // and this line goes into the agent's routing block.
        Some(_) => format!(
            "Note: {source} ({url}) answered with an error instead of its routing, so its domains in this routing block are the copy from {when} and may be out of date."
        ),
        None => format!(
            "Note: {source} ({url}) has not been refreshed since {when}, so its domains in this routing block may be out of date."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fix round 2: a refresh that got no answer is never told as an error
    /// the server answered, whether the connect finished or not.
    #[test]
    fn a_silent_server_is_never_said_to_have_answered_with_an_error() {
        let at = time::parse_lenient_stamp("2027-01-15T08:00:00Z").unwrap();
        let url = "http://127.0.0.1:1";
        for (failure, said) in [
            (
                RemoteFailure::TimedOut {
                    source: "acme".into(),
                    url: url.into(),
                    after: std::time::Duration::from_millis(300),
                },
                "cannot be reached right now",
            ),
            (
                RemoteFailure::Slow {
                    source: "acme".into(),
                    url: url.into(),
                    after: std::time::Duration::from_millis(300),
                },
                "did not answer in time",
            ),
        ] {
            let line = stale_line("acme", url, at, Some(&failure.to_string()));
            assert!(line.contains(said), "{line}");
            assert!(!line.contains("answered with an error"), "{line}");
        }
    }

    /// The template round-trips, and a missing or broken file reads as none.
    #[test]
    fn the_web_template_round_trips_and_a_broken_file_reads_as_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_web_template(dir.path()), None);
        let template = "https://kb.example/d/{domain}/e/{permalink}";
        write_web_template(dir.path(), template).unwrap();
        assert_eq!(read_web_template(dir.path()).as_deref(), Some(template));
        std::fs::write(dir.path().join(WEB_FILE), "not json").unwrap();
        assert_eq!(read_web_template(dir.path()), None);
    }

    /// Cached answers written by 0.33.0, frozen: each loads
    /// for its account, and writing it again gives the same bytes.
    #[test]
    fn a_cached_answer_from_0_33_0_round_trips_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        for written in [
            r#"{"account":"ada","etag":"\"e1\"","fetched_at":"2027-01-15T08:00:00.120Z","data":{"domains":[{"name":"eng"}]},"last_failure":"timed out"}"#,
            r#"{"account":"ada","etag":"","fetched_at":"2027-01-15T08:00:00Z","data":null,"last_failure":null}"#,
        ] {
            std::fs::write(dir.path().join("domains.json"), written).unwrap();
            let cached = read_cached(dir.path(), "domains.json", "ada").expect("loads");
            assert!(read_cached(dir.path(), "domains.json", "bob").is_none());
            write_cached(dir.path(), "domains.json", &cached).unwrap();
            assert_eq!(
                std::fs::read_to_string(dir.path().join("domains.json")).unwrap(),
                written
            );
        }
        let cached = read_cached(dir.path(), "domains.json", "ada").unwrap();
        assert_eq!(
            cached.fetched_at,
            crystalline_core::time::Stamp::from_unix(1_800_000_000, 0).unwrap()
        );
    }
}

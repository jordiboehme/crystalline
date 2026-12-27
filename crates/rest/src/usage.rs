//! Which requests of the JSON API are something a person did, for the usage
//! metrics (0.42.0).
//!
//! An open tab reads by itself: a window that gets the focus, a change event
//! and a retry all send the request a click sends. So a read of a page and a
//! search count only when the web UI says that a person opened them
//! ([`OPENED_HEADER`]). The header is a count and no right: anybody who sends
//! it is believed, and it changes nothing about the answer.

use axum::extract::{MatchedPath, Request};
use crystalline_core::metrics::Action;
use http::Method;

use super::auth::Identity;

/// The request header the web UI sends with the first read of a page or a
/// search that a person opened. The value is `1`.
pub const OPENED_HEADER: &str = "X-Crystalline-Opened";

/// What a request counts as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counted {
    /// The action.
    pub action: Action,
    /// It counts only with [`OPENED_HEADER`].
    pub only_when_opened: bool,
}

/// What a request of `method` to `route` (as the router spells it, below
/// `/api/v1`) counts as. `None` for everything a screen loads by itself and
/// for settings, accounts and access. A test holds the whole list of the
/// API's operations against this table, so a new route needs a decision.
pub fn action_of(method: &Method, route: &str) -> Option<Counted> {
    let opened = |action| Counted {
        action,
        only_when_opened: true,
    };
    let always = |action| Counted {
        action,
        only_when_opened: false,
    };
    let Some(route) = route.strip_prefix("/domains/{domain}") else {
        return (method == Method::GET && route == "/search").then(|| opened(Action::Search));
    };
    Some(match (method.as_str(), route) {
        ("GET", "/reflection/search") => opened(Action::Search),
        ("GET", "/engrams/{*permalink}" | "/reflections/{*path}" | "/kept/{id}") => {
            opened(Action::Read)
        }
        ("GET", "/history/version" | "/archive") => always(Action::Read),
        (
            "PUT" | "DELETE",
            "/engrams/{*permalink}"
            | "/files/{*path}"
            | "/reflections/{*path}"
            | "/reflection/assets/{*path}",
        )
        | ("PUT", "/manifest")
        | ("POST" | "DELETE", "/evolve/ack")
        | (
            "POST",
            "/engrams"
            | "/retire"
            | "/move"
            | "/history/restore"
            | "/archive/import"
            | "/changes/discard"
            | "/sync/conflicts/{id}/resolve"
            | "/drafts/conflicts/{id}/resolve"
            | "/reflection/move"
            | "/reflection/move-asset"
            | "/reflection/retire"
            | "/reflection/restore"
            | "/reflection/mark-stale",
        ) => always(Action::Write),
        ("POST", "/reflection/threads" | "/reflection/threads/{id}/{action}") => {
            always(Action::Discuss)
        }
        (
            "POST",
            "/sync/share"
            | "/sync/proposals/{number}/withdraw"
            | "/draft-links"
            | "/reflection/disclose",
        ) => always(Action::Share),
        _ => return None,
    })
}

/// The account and the action a request counts as once it is answered.
/// `None` when nobody is signed in or the request is no action of a person.
pub(crate) fn of_request(identity: &Identity, req: &Request) -> Option<(String, Action)> {
    let account = &identity.user.as_ref()?.name;
    let route = req.extensions().get::<MatchedPath>()?;
    let counted = action_of(req.method(), route.as_str())?;
    let opened = || {
        let value = req.headers().get(OPENED_HEADER);
        value.is_some_and(|value| value == "1")
    };
    (!counted.only_when_opened || opened()).then(|| (account.clone(), counted.action))
}

//! The request a piece of work answers, by an id a person can report and an
//! operator can search the log for.
//!
//! Every HTTP request gets an id: the one an ingress or a load balancer set in
//! `x-request-id` when it has a usable shape ([`accepted`]), otherwise a new
//! one ([`mint`]). The serving surface keeps it with what it learns about the
//! request later (the matched route, the account) in one [`RequestFacts`] and
//! hands that on as a task-local value ([`within`]), so work deep in the
//! engine can name the request it serves. A share job, which outlives its
//! request, copies the id into its own span.
//!
//! A task local does not cross a spawn: work a request hands to a task of its
//! own takes [`current`] before the spawn and sets it again inside.

use std::future::Future;
use std::sync::{Arc, Mutex};

/// The header an id arrives in and is answered with.
pub const HEADER: &str = "x-request-id";

/// The longest incoming id that is kept, in characters.
pub const MAX_LEN: usize = 64;

/// What a server-side failure tells the caller: one fixed sentence with the
/// id, never the internal text (a path, SQL, a library's error).
pub fn sentence(id: &str) -> String {
    format!(
        "Something went wrong on the server. Report this request id to your administrator: {id}."
    )
}

/// Whether an incoming id is kept: 1 to [`MAX_LEN`] characters of
/// `[A-Za-z0-9._-]`. Anything else is replaced, so a log line never carries
/// what a client chose to put there beyond that.
pub fn accepted(incoming: &str) -> bool {
    !incoming.is_empty()
        && incoming.len() <= MAX_LEN
        && incoming
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// A new id: 16 random hex characters.
pub fn mint() -> String {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).expect("the OS CSPRNG is available");
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut id = String::with_capacity(16);
    for b in bytes {
        id.push(char::from(HEX[usize::from(b >> 4)]));
        id.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    id
}

/// One request, as the log names it. The id and the method are known when it
/// arrives; the route and the account once the router and the guard know
/// them. Each is recorded on the request's span as it becomes known, and kept
/// here too, because a span's fields cannot be read back.
#[derive(Debug)]
pub struct RequestFacts {
    id: String,
    method: String,
    span: tracing::Span,
    route: Mutex<Option<String>>,
    account: Mutex<Option<String>>,
}

impl RequestFacts {
    /// The facts of a request that just arrived, recorded on `span`, which
    /// declares `route` and `account` as empty fields.
    pub fn new(id: String, method: &str, span: tracing::Span) -> Arc<RequestFacts> {
        Arc::new(RequestFacts {
            id,
            method: method.to_string(),
            span,
            route: Mutex::new(None),
            account: Mutex::new(None),
        })
    }

    /// The request id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The HTTP method.
    pub fn method(&self) -> &str {
        &self.method
    }

    /// The request's span.
    pub fn span(&self) -> &tracing::Span {
        &self.span
    }

    /// Records the matched route template, never a path with its values.
    pub fn set_route(&self, route: &str) {
        self.span.record("route", route);
        *self.route.lock().unwrap() = Some(route.to_string());
    }

    /// The matched route template, once known.
    pub fn route(&self) -> Option<String> {
        self.route.lock().unwrap().clone()
    }

    /// Records the account the request is served as.
    pub fn set_account(&self, account: &str) {
        self.span.record("account", account);
        *self.account.lock().unwrap() = Some(account.to_string());
    }

    /// The account the request is served as, once known.
    pub fn account(&self) -> Option<String> {
        self.account.lock().unwrap().clone()
    }
}

tokio::task_local! {
    static FACTS: Arc<RequestFacts>;
}

/// Run `work` as part of the request `facts` names, or as it is when `facts`
/// is `None`.
pub async fn within<F: Future>(facts: Option<Arc<RequestFacts>>, work: F) -> F::Output {
    match facts {
        Some(facts) => FACTS.scope(facts, work).await,
        None => work.await,
    }
}

/// The request the current task serves, if it serves one.
pub fn current() -> Option<Arc<RequestFacts>> {
    FACTS.try_with(Arc::clone).ok()
}

/// The id of the request the current task serves, if it serves one.
pub fn current_id() -> Option<String> {
    current().map(|facts| facts.id.clone())
}

/// An error with every cause below it, the way `{:#}` prints an `anyhow`
/// chain: a cause whose text the line already holds is not repeated.
pub fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut out = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !out.contains(&text) {
            out.push_str(": ");
            out.push_str(&text);
        }
        source = cause.source();
    }
    out
}

/// The text a panic carried: its message when it was a string, otherwise a
/// word that says it carried none.
pub fn panic_payload(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic without a message".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_is_kept_only_in_its_shape() {
        assert!(accepted("abc-123_X.y"));
        assert!(accepted(&"a".repeat(MAX_LEN)));
        assert!(!accepted(""));
        assert!(!accepted(&"a".repeat(MAX_LEN + 1)));
        assert!(!accepted("a b"));
        assert!(!accepted("a/b"));
        assert!(!accepted("ä"));
    }

    #[test]
    fn a_minted_id_is_sixteen_hex_characters() {
        let id = mint();
        assert_eq!(id.len(), 16);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(accepted(&id));
        assert_ne!(id, mint());
    }

    #[test]
    fn a_chain_names_every_cause_once() {
        #[derive(Debug)]
        struct Outer(std::io::Error);
        impl std::fmt::Display for Outer {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("reading the store")
            }
        }
        impl std::error::Error for Outer {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        let e = Outer(std::io::Error::other("disk full"));
        assert_eq!(error_chain(&e), "reading the store: disk full");
    }

    #[tokio::test]
    async fn the_id_is_read_inside_its_scope_only() {
        assert_eq!(current_id(), None);
        let facts = RequestFacts::new("r1".into(), "GET", tracing::Span::none());
        let seen = within(Some(facts), async { current_id() }).await;
        assert_eq!(seen.as_deref(), Some("r1"));
    }
}

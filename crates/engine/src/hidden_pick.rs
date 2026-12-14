//! A call that picked this machine's own domain behind a name a connected
//! server's domain also has (Task 15).
//!
//! A local domain a mount hides stays out of every read and write while its
//! source is connected (decision D19). A person who says they mean the local
//! copy (`server: "local"`, or `crystalline domain remove --local`) is
//! answered by that copy: inside [`reaching`] the named domain counts as not
//! hidden, for this task only, so a removal or a `configure` reaches it.
//! Nothing on the server is touched: the call never routes.

use std::future::Future;

tokio::task_local! {
    static REACHED: String;
}

/// Run `work` with this machine's own `domain` reachable although a mount
/// hides it.
pub async fn reaching<F: Future>(domain: &str, work: F) -> F::Output {
    REACHED.scope(domain.to_string(), work).await
}

/// The local domain the current task picked, if any.
pub fn reached() -> Option<String> {
    REACHED.try_with(Clone::clone).ok()
}

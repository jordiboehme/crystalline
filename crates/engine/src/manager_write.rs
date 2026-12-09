//! A write a surface lets through only because its caller manages the
//! domain: the manager fallback over the capped write gate
//! ([`crate::engine::Engine::writes_manifest_as_manager`]).
//!
//! The gate decides on what the identifier names when it asks. The verb
//! resolves the identifier again, through its own view (a joined draft
//! included), and that second answer is the one it writes. So the surface
//! runs the verb inside [`admitted`], and the verb refuses unless what it
//! resolved is the domain's own `MANIFEST.md` (`refuse_unless_manifest`).
//! A title or a permalink changed between the two answers, or a draft that
//! answers the name differently, then refuses instead of writing another
//! engram.
//!
//! Carried as a task-local rather than a parameter, as
//! [`crate::read_limit`] is: the verbs are reached through several layers
//! of signatures that every other caller shares. The check runs in the
//! verb's own task, right after its resolve.

use std::future::Future;

use crate::engine::{EngineError, Result};

tokio::task_local! {
    static ADMITTED: ();
}

/// Run `work`, a write the manager fallback admitted, so the verb holds it
/// to the domain's own MANIFEST. With `admitted` false, `work` runs as it
/// is. No domain is named: each of these verbs writes into one domain, and
/// a name the verb spells another way (an alias it localizes) must not
/// switch the check off.
///
/// Not an `async fn`: `work` is boxed once, before the branch, so the
/// caller's future holds a pointer instead of the verb. As an `async fn`
/// this held `work` twice over (the argument, then the scoped future or the
/// plain await), twice the verb's size inside every caller's future, and in
/// a debug build its poll and the caller's poll frames together added about
/// 66 KB to the deepest stack of an MCP `edit_engram`, which the SQL
/// parser's recursion under it then ran past a 2 MiB worker stack.
pub fn admitted<F: Future>(admitted: bool, work: F) -> impl Future<Output = F::Output> {
    let work = Box::pin(work);
    async move {
        if admitted {
            ADMITTED.scope((), work).await
        } else {
            work.await
        }
    }
}

/// Whether the current write was admitted by the manager fallback.
pub(crate) fn is_admitted() -> bool {
    ADMITTED.try_with(|_| ()).is_ok()
}

/// The refusal a write admitted by the manager fallback earns when what the
/// verb resolved at `path` in `domain` is not the domain's own MANIFEST.
pub(crate) fn refuse_unless_manifest(domain: &str, path: &str) -> Result<()> {
    if is_admitted() && !crate::engine::is_manifest_path(path) {
        return Err(EngineError::Forbidden(format!(
            "as a manager of '{domain}' without editor access you may change only its \
             MANIFEST, and '{path}' is not it"
        )));
    }
    Ok(())
}

/// [`refuse_unless_manifest`] for a capture: it checks where the capture
/// lands, `landing`, and names no path. The landing can be a file only a
/// joined owner's draft holds, and the slug path the caller built from its
/// title is not where an overwrite lands, so neither is shown.
pub(crate) fn refuse_unless_capture_lands_on_manifest(domain: &str, landing: &str) -> Result<()> {
    if is_admitted() && !crate::engine::is_manifest_path(landing) {
        return Err(EngineError::Forbidden(format!(
            "as a manager of '{domain}' without editor access you may change only its \
             MANIFEST, and this capture would land on another engram"
        )));
    }
    Ok(())
}

/// The refusal a delete admitted by the manager fallback earns when the
/// MANIFEST it would remove, `text`, is a skill engram: the delete would
/// take the skill's files with it.
pub(crate) fn refuse_skill_manifest_delete(domain: &str, text: Option<&str>) -> Result<()> {
    if is_admitted() && text.is_some_and(crate::engine::is_skill_text) {
        return Err(EngineError::Forbidden(format!(
            "as a manager of '{domain}' without editor access you may not delete its \
             MANIFEST while it is a skill"
        )));
    }
    Ok(())
}

/// The refusal a MANIFEST edit admitted by the manager fallback earns when
/// it would also rewrite other engrams of `domain`.
pub(crate) fn refuse_other_engrams(domain: &str) -> Result<()> {
    if is_admitted() {
        return Err(EngineError::Forbidden(format!(
            "this change also rewrites other engrams of '{domain}', and that needs editor \
             access to them"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Outside [`admitted`] nothing is refused; inside it only the domain's
    /// own MANIFEST passes.
    #[tokio::test]
    async fn an_admitted_write_reaches_only_the_manifest() {
        assert!(refuse_unless_manifest("lab", "notes/plan.md").is_ok());
        assert!(refuse_other_engrams("lab").is_ok());
        admitted(true, async {
            assert!(refuse_unless_manifest("lab", "MANIFEST.md").is_ok());
            for path in ["notes/plan.md", "manifest.md", "sub/MANIFEST.md"] {
                assert_eq!(
                    refuse_unless_manifest("lab", path).unwrap_err().to_string(),
                    format!(
                        "as a manager of 'lab' without editor access you may change only its \
                         MANIFEST, and '{path}' is not it"
                    )
                );
            }
            assert_eq!(
                refuse_other_engrams("lab").unwrap_err().to_string(),
                "this change also rewrites other engrams of 'lab', and that needs editor \
                 access to them"
            );
        })
        .await;
        admitted(false, async {
            assert!(refuse_unless_manifest("lab", "notes/plan.md").is_ok());
        })
        .await;
    }
}

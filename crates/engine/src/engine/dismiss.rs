//! Dismissing an unreflected folder: an agent judged that the engrams of a
//! top-level folder need no page (the domain's pact gives them none on
//! purpose), so the reflect queue leaves out the folder's `unreflected` item
//! while its set of engrams stays the one dismissed. An engram added to the
//! folder, removed from it or cited by a page moves the item's version and
//! brings it back; an edit of an engram does not.
//!
//! Kept in the index only, beside the reconcile state: an optimization, not
//! knowledge, so a `reindex --wipe` loses it and the items come back once.
//! Written behind the host-lock fence ([`Engine::commit_reflection_rows`]).
//! No file changes, so nothing is backed up and a run's pull request names
//! nothing for it.

use crystalline_index::ReflectionDismissal;

use super::fence::{DiskUndo, OnRefusal, RowOp};
use super::*;
use crate::scope::{ReflectionCaller, ReflectionRight};

impl Engine {
    /// `write_reflection` action `dismiss`: leave the `unreflected` item of
    /// `folder` out of the queue while the folder holds the engrams it holds
    /// now. `version` is the item's version as the queue handed it out; a
    /// version that is not the item's current one is refused (the folder
    /// changed since it was read), and so is a folder with no unreflected
    /// item. A second dismiss of the same version answers `unchanged` and
    /// keeps the first record. Needs curate access and a caller who may see
    /// engrams. An unattended run may dismiss: it is no pact text.
    pub(crate) async fn dismiss_folder(
        &self,
        domain: &str,
        folder: Option<&str>,
        version: Option<&str>,
        caller: &ReflectionCaller,
    ) -> Result<Value> {
        if self.read_only {
            return Err(EngineError::ReadOnly);
        }
        let access = self
            .require_reflection_to_write(domain, caller, ReflectionRight::Curate)
            .await?;
        self.refuse_read_only_domain(domain, &crate::scope::Scope::Unrestricted)
            .await?;
        let folder = folder.ok_or_else(|| {
            EngineError::Invalid(
                "dismiss needs folder, the folder of the unreflected item (empty for the domain's root)"
                    .into(),
            )
        })?;
        let version = version.filter(|v| !v.is_empty()).ok_or_else(|| {
            EngineError::Invalid(
                "dismiss needs version, the unreflected item's version as the reflect queue gave it"
                    .into(),
            )
        })?;
        // A folder is engram information: a caller who may not see engrams
        // is never told whether one exists.
        if !access.engrams_visible {
            return Err(EngineError::Forbidden(format!(
                "you may not see the engrams of '{domain}', so you cannot dismiss its unreflected folders"
            )));
        }
        let threads = self.all_threads(&access).await?;
        let current = self
            .unreflected_version(domain, &access, &threads, caller, folder)
            .await?;
        let stored = self
            .reader()
            .reflection_dismissals(access.domain_id)
            .await?
            .into_iter()
            .find(|d| d.folder == folder);
        match current {
            Some(current) if current != version => {
                return Err(EngineError::Conflict(format!(
                    "the folder '{folder}' changed since its unreflected item was handed out (its version is {current} now), so nothing is dismissed; read the reflect queue again"
                )));
            }
            Some(_) => {}
            // Dismissed already with this version: the item is out of the
            // queue, and the first record stands.
            None => {
                return match stored {
                    Some(d) if d.version == version => Ok(json!({
                        "domain": domain,
                        "folder": d.folder,
                        "version": d.version,
                        "dismissed": true,
                        "by": d.by,
                        "at": d.at,
                        "unchanged": true,
                    })),
                    _ => Err(EngineError::NotFound(format!(
                        "no unreflected item for the folder '{folder}' in '{domain}'; read the reflect queue again"
                    ))),
                };
            }
        }
        let dismissal = ReflectionDismissal {
            folder: folder.to_string(),
            version: version.to_string(),
            by: caller.author.name.clone(),
            at: time::now().rfc3339(),
        };
        self.commit_reflection_rows(
            access.domain_id,
            &[RowOp::Dismiss(&dismissal)],
            OnRefusal::put_back(domain, DiskUndo::default()),
        )
        .await?;
        Ok(json!({
            "domain": domain,
            "folder": dismissal.folder,
            "version": dismissal.version,
            "dismissed": true,
            "by": dismissal.by,
            "at": dismissal.at,
        }))
    }

    /// `write_reflection` action `undismiss`: take back the dismissal of
    /// `folder`, so its `unreflected` item is in the queue again. Needs the
    /// same access as `dismiss`; a folder with no dismissal is not found.
    pub(crate) async fn undismiss_folder(
        &self,
        domain: &str,
        folder: Option<&str>,
        caller: &ReflectionCaller,
    ) -> Result<Value> {
        if self.read_only {
            return Err(EngineError::ReadOnly);
        }
        let access = self
            .require_reflection_to_write(domain, caller, ReflectionRight::Curate)
            .await?;
        self.refuse_read_only_domain(domain, &crate::scope::Scope::Unrestricted)
            .await?;
        let folder = folder.ok_or_else(|| {
            EngineError::Invalid(
                "undismiss needs folder, the dismissed folder (empty for the domain's root)".into(),
            )
        })?;
        if !access.engrams_visible {
            return Err(EngineError::Forbidden(format!(
                "you may not see the engrams of '{domain}', so you cannot take back a dismissed folder"
            )));
        }
        let held = self
            .reader()
            .reflection_dismissals(access.domain_id)
            .await?
            .into_iter()
            .any(|d| d.folder == folder);
        if !held {
            return Err(EngineError::NotFound(format!(
                "the folder '{folder}' of '{domain}' is not dismissed"
            )));
        }
        self.commit_reflection_rows(
            access.domain_id,
            &[RowOp::Undismiss(folder)],
            OnRefusal::put_back(domain, DiskUndo::default()),
        )
        .await?;
        Ok(json!({
            "domain": domain,
            "folder": folder,
            "dismissed": false,
        }))
    }
}

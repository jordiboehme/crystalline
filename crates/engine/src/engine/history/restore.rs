//! Bringing an old version back. It is an ordinary save of the old text by
//! the person who asks, so drafts, locks, the write list and the rooms are
//! the save's own business. What is asked here first is what the save does
//! not ask, or what a reader must know before the button is shown.

use super::version::{NO_RECORD_CUT, why_not_shown, without_record};
use super::*;
use crate::engine::reflection_restore::without_ids;
use crate::params::{SaveParams, WriteReflectionParams};

const SAME: &str = "the page has the text of this version already";
const RETIRED: &str = "the page is retired; set it to current before an old version is restored";
const NO_ENGRAM: &str = "this version is no engram, so it cannot be restored";

impl Engine {
    /// Save the text `page` had in `commit` as its text now. Refused as stale
    /// when the page is not at `expected_checksum` any more. An engram keeps
    /// today's permalink and names `caller` as its writer, as an edit does; a
    /// Reflection page keeps today's settings and the sources its sections
    /// have.
    #[allow(clippy::too_many_arguments)] // one address of a version, and who asks
    pub async fn restore_page_version(
        &self,
        domain: &str,
        page: HistoryPage<'_>,
        n: u32,
        commit: &str,
        expected_checksum: &str,
        caller: &ReflectionCaller,
    ) -> Result<Value> {
        let page = self.history_page(domain, page, caller).await?;
        let Some((page, track)) = self.history_track(page)? else {
            return Err(EngineError::NotFound(NO_VERSION.into()));
        };
        self.may_restore(&page, caller).await?;
        // The save compares again under its lock. Here it keeps a page that
        // moved on from being answered with "it has this text already".
        let found = page.checksum();
        if found != expected_checksum {
            return Err(EngineError::Conflict(stale_edit_message(
                expected_checksum,
                &found,
            )));
        }
        let version = self.find_version(&page, &track, n, commit).await?;
        let key = track.text_key(&version.row.sha);
        let stored = match self.history.text(&key) {
            Some(kept) => kept,
            None => self.read_version(&track, &key).await?,
        };
        let Text::Shown(stored) = stored else {
            return Err(EngineError::Refused(why_not_shown(&stored).into()));
        };
        let text = text(&page, &stored)?;
        match page.kind {
            Kind::Engram { permalink, .. } => {
                // The save leaves the stamp of the text it gets alone, and
                // this one names who wrote the old version.
                let actor = self.actor(Some(&format!("human:{}", caller.author.name)));
                let text = touch_generated(&text, &actor, None, time::now().to_offset_utc());
                let p = SaveParams {
                    domain: page.domain,
                    identifier: permalink,
                    content: text,
                    expected_checksum: expected_checksum.to_string(),
                };
                boxed(|| self.save_engram(&p, &caller.scope)).await
            }
            Kind::Reflection { inner, .. } => {
                // The save writes a page that is not there as a new one, and
                // this one can be gone since GitHub was asked.
                self.stored_reflection(&page.domain, &inner, caller).await?;
                let p = WriteReflectionParams {
                    domain: page.domain,
                    path: inner,
                    markdown: Some(text),
                    expected_checksum: Some(expected_checksum.to_string()),
                    ..Default::default()
                };
                boxed(|| self.write_reflection(&p, caller)).await
            }
        }
    }

    /// Whether `caller` may restore any version of `page`, asked without its
    /// history.
    pub(super) async fn may_restore(&self, page: &Page, caller: &ReflectionCaller) -> Result<()> {
        if self.read_only {
            return Err(EngineError::ReadOnly);
        }
        match &page.kind {
            Kind::Engram {
                path,
                status,
                granted,
                ..
            } => {
                if is_manifest_path(path) {
                    return Err(EngineError::Refused(
                        "the MANIFEST is not restored from its history, because it switches the domain's policies; change it in the domain settings".into(),
                    ));
                }
                if *granted {
                    return Err(EngineError::Refused(
                        "this is somebody else's draft; restore a version on your own view of the page".into(),
                    ));
                }
                // The engine's save leaves the role to its callers.
                match self.write_block(&caller.scope, &page.domain).await? {
                    None => {}
                    Some(
                        block @ (WriteBlock::DomainLocked | WriteBlock::RepositoryArchived { .. }),
                    ) => return Err(EngineError::DomainReadOnly(block.sentence(&page.domain))),
                    Some(block) => {
                        return Err(EngineError::Forbidden(block.sentence(&page.domain)));
                    }
                }
                if is_retired_status(status) {
                    return Err(EngineError::Refused(RETIRED.into()));
                }
            }
            Kind::Reflection {
                inner,
                access,
                text,
            } => {
                let need = if r::is_pact_file(inner) {
                    ReflectionRight::Curate
                } else {
                    ReflectionRight::Edit
                };
                if access.right < need {
                    return Err(EngineError::Forbidden(
                        "you may read this page and not change it, so you cannot restore a version"
                            .into(),
                    ));
                }
                self.refuse_read_only_flag(&page.domain, &caller.scope)
                    .await?;
                let record = r::read_provenance(text).page;
                if r::read_page_settings(text, inner, &record).0.retired() {
                    return Err(EngineError::Refused(RETIRED.into()));
                }
            }
        }
        Ok(())
    }
}

/// What a restore of `old` saves on `page`; refused when the page says that
/// already.
pub(super) fn text(page: &Page, old: &str) -> Result<String> {
    match &page.kind {
        Kind::Engram {
            path,
            permalink,
            content,
            ..
        } => {
            let engram = refuse_not_an_engram(old)
                .ok()
                .and_then(|()| parse_engram(old).ok())
                .ok_or_else(|| EngineError::Refused(NO_ENGRAM.into()))?;
            let address = engram
                .frontmatter
                .permalink
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| crystalline_core::address::path_permalink(path));
            let text = if address == *permalink {
                old.to_string()
            } else {
                set_frontmatter_field(old, "permalink", permalink)
            };
            // Who wrote it last and when is no difference worth a save. Set
            // first, so a stamp over several lines or an old `timestamp` is
            // one line too.
            let now = time::now().to_offset_utc();
            let said = |text: &str| {
                remove_frontmatter_field(&touch_generated(text, "", None, now), "generated")
            };
            if said(&text) == said(content) {
                return Err(EngineError::Refused(SAME.into()));
            }
            Ok(text)
        }
        Kind::Reflection { text: now, .. } => {
            // The old record and what the page said about itself then stay in
            // the past: the save writes who restored it, and when.
            let words = |text: &str| Some(r::without_page_keys(&without_record(text)?));
            let text = words(old).ok_or_else(|| EngineError::Refused(NO_RECORD_CUT.into()))?;
            if words(now).is_some_and(|now| without_ids(&now) == without_ids(&text)) {
                return Err(EngineError::Refused(SAME.into()));
            }
            Ok(text)
        }
    }
}

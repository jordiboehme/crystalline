//! One version of a page beside the one before it.

use crystalline_remote::changes::MAX_SHARED_FILE_BYTES;

use super::*;

const ABSENT: &str = "The page was not on GitHub in this version.";
const NOT_UTF8: &str = "This version is not UTF-8 text, so it cannot be shown.";
const TOO_LARGE: &str = "This version is too large to be shown.";
const BEFORE_NOT_SHOWN: &str =
    "The version before this one cannot be shown, so the changes are not marked.";

/// A version in the list, and the one before it.
pub(super) struct Found {
    pub row: Row,
    pub before: Option<Row>,
}

impl Engine {
    /// The text of `page` in `commit`, which page `n` of its list showed,
    /// beside the version before it.
    pub async fn page_version(
        &self,
        domain: &str,
        page: HistoryPage<'_>,
        n: u32,
        commit: &str,
        caller: &ReflectionCaller,
    ) -> Result<Value> {
        let page = self.history_page(domain, page, caller).await?;
        let Some((page, track)) = self.history_track(page)? else {
            return Err(EngineError::NotFound(NO_VERSION.into()));
        };
        let found = self.find_version(&page, &track, n, commit).await?;
        let (text, before) = self.version_texts(&track, &found).await?;
        let mut answer = json!({
            "commit": found.row.sha,
            "text": null,
            "before": null,
            "added": null,
            "removed": null,
            "writer": null,
            "restorable": false,
        });
        let stored = match text {
            Text::Shown(text) => text,
            hidden => {
                answer["note"] = json!(why_not_shown(&hidden));
                return Ok(answer);
            }
        };
        let shown = self.version_for(&page, &stored, caller).await?;
        let before = match before {
            Text::Shown(before) => Some(self.version_for(&page, &before, caller).await?),
            Text::Absent => None,
            Text::NotUtf8 | Text::TooLarge => {
                answer["note"] = json!(BEFORE_NOT_SHOWN);
                None
            }
        };
        if let Kind::Engram { .. } = page.kind {
            answer["writer"] = json!(
                parse_engram(&stored)
                    .ok()
                    .and_then(|engram| engram.frontmatter.generated)
                    .map(|generated| generated.by)
            );
        }
        answer["restorable"] = json!(
            self.may_restore(&page, caller).await.is_ok() && restore::text(&page, &stored).is_ok()
        );
        if answer.get("note").is_none() {
            // Off the runtime: two long texts take their time.
            let (added, removed, texts) = tokio::task::spawn_blocking(move || {
                let (added, removed) =
                    changes::line_counts(before.as_deref().unwrap_or_default(), &shown);
                (added, removed, (shown, before))
            })
            .await
            .map_err(|e| EngineError::Internal(e.to_string()))?;
            answer["added"] = json!(added);
            answer["removed"] = json!(removed);
            answer["text"] = json!(texts.0);
            answer["before"] = json!(texts.1);
        } else {
            answer["text"] = json!(shown);
        }
        Ok(answer)
    }

    /// `commit` in the list, where page `n` showed it. The branch may have
    /// moved since, which pushes it one page on, so that one is looked at
    /// too. Anything else is no version of this page and is not read.
    pub(super) async fn find_version(
        &self,
        page: &Page,
        track: &Track,
        n: u32,
        commit: &str,
    ) -> Result<Found> {
        let n = n.max(1);
        for n in [n, n.saturating_add(1)] {
            let list = self.history_rows(page, track, n).await?;
            if let Some(index) = list.rows.iter().position(|row| row.sha == commit) {
                let row = list.rows[index].clone();
                if n == 1 && index == 0 && !track.present {
                    break;
                }
                let before = match list.rows.get(index + 1) {
                    Some(before) => Some(before.clone()),
                    None if list.full => {
                        let next = self.history_rows(page, track, n.saturating_add(1)).await?;
                        next.rows.first().cloned()
                    }
                    None => None,
                };
                return Ok(Found { row, before });
            }
            if !list.full {
                break;
            }
        }
        Err(EngineError::NotFound(NO_VERSION.into()))
    }

    /// The text of the version found and of the one before it, with at most
    /// two reads.
    ///
    /// GitHub answers a file that is not in a commit like a repository it no
    /// longer shows us, so a missing file is remembered only when the other
    /// version was there in the same moment.
    async fn version_texts(&self, track: &Track, found: &Found) -> Result<(Text, Text)> {
        let key = track.text_key(&found.row.sha);
        let kept = self.history.text(&key);
        if kept == Some(Text::Absent) {
            return Ok((Text::Absent, Text::Absent));
        }
        let text = match &kept {
            Some(text) => text.clone(),
            None => self.read_version(track, &key).await?,
        };
        let Some(before) = &found.before else {
            return Ok((text, Text::Absent));
        };
        let before_key = track.text_key(&before.sha);
        let before_kept = self.history.text(&before_key);
        let before = match &before_kept {
            Some(before) => before.clone(),
            None => self.read_version(track, &before_key).await?,
        };
        // The one that is missing, and the one that proves it: read just
        // now, or read again when it came from memory.
        let proof = match (&text, &before) {
            (Text::Absent, Text::Absent) => None,
            (Text::Absent, _) => Some((key, before_key, before_kept.is_some())),
            (_, Text::Absent) if before_kept.is_none() => Some((before_key, key, kept.is_some())),
            _ => None,
        };
        if let Some((missing, there, from_memory)) = proof {
            let proven = !from_memory
                || matches!(self.read_version(track, &there).await, Ok(text) if text != Text::Absent);
            if proven {
                self.history.keep_text(missing, &Text::Absent);
            }
        }
        Ok((text, before))
    }

    /// One file of one commit from GitHub, kept unless it is missing.
    pub(super) async fn read_version(&self, track: &Track, key: &TextKey) -> Result<Text> {
        let provider = self.history_provider()?;
        let read = self
            .ask_github(provider.read_file(&track.origin, &key.commit, &track.path))
            .await?;
        let text = match read {
            None => return Ok(Text::Absent),
            Some(bytes) if bytes.len() as u64 > MAX_SHARED_FILE_BYTES => Text::TooLarge,
            Some(bytes) => match std::str::from_utf8(&bytes) {
                Ok(text) => Text::Shown(crystalline_core::to_lf(text).into()),
                Err(_) => Text::NotUtf8,
            },
        };
        self.history.keep_text(key.clone(), &text);
        Ok(text)
    }

    /// `text`, an old one of `page`, as `caller` may read it.
    async fn version_for(
        &self,
        page: &Page,
        text: &str,
        caller: &ReflectionCaller,
    ) -> Result<String> {
        match &page.kind {
            Kind::Engram { .. } => Ok(text.to_string()),
            Kind::Reflection { access, .. } => self.reflection_text_for(access, text, caller).await,
        }
    }
}

pub(super) fn why_not_shown(text: &Text) -> &'static str {
    match text {
        Text::NotUtf8 => NOT_UTF8,
        Text::TooLarge => TOO_LARGE,
        Text::Shown(_) | Text::Absent => ABSENT,
    }
}

//! One version of a page beside the one before it.

use crystalline_remote::changes::MAX_SHARED_FILE_BYTES;

use super::*;

const ABSENT: &str = "The page was not on GitHub in this version.";
const NOT_UTF8: &str = "This version is not UTF-8 text, so it cannot be shown.";
const TOO_LARGE: &str = "This version is too large to be shown.";
pub(super) const NO_RECORD_CUT: &str = "The words of this version cannot be told apart from its frontmatter, so the version cannot be shown.";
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
        let Some(shown) = page.shown(&stored) else {
            answer["note"] = json!(NO_RECORD_CUT);
            return Ok(answer);
        };
        // `None` for a text that is there and cannot be shown.
        let before = match before {
            Text::Shown(before) => page.shown(&before).map(Some),
            Text::Absent => Some(None),
            Text::NotUtf8 | Text::TooLarge => None,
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
        let Some(before) = before else {
            answer["note"] = json!(BEFORE_NOT_SHOWN);
            answer["text"] = json!(shown);
            return Ok(answer);
        };
        // Off the runtime: two long texts take their time.
        let (counts, shown, before) = tokio::task::spawn_blocking(move || {
            let counts = changes::line_counts(before.as_deref().unwrap_or_default(), &shown);
            (counts, shown, before)
        })
        .await
        .map_err(|e| EngineError::Internal(e.to_string()))?;
        answer["added"] = json!(counts.0);
        answer["removed"] = json!(counts.1);
        answer["text"] = json!(shown);
        answer["before"] = json!(before);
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
}

impl Page {
    /// `text`, an old one of this page, as everybody may read it. `None` when
    /// a Reflection page's record cannot be told from its words.
    fn shown(&self, text: &str) -> Option<String> {
        match &self.kind {
            Kind::Engram { .. } => Some(text.to_string()),
            Kind::Reflection { .. } => without_record(text),
        }
    }
}

/// A Reflection page's `text` without its record, the
/// [`r::PROVENANCE_KEY`] of its frontmatter: who changed what, when and from
/// which sources. The history shows it to nobody. The other keys stay.
///
/// `None` when the frontmatter does not read, or when something that is left
/// can still be a record, so that nothing of it gets out. That is stricter
/// than what the page itself does with such a text, because an old text can
/// come from anybody who can push to the branch and nobody can repair it.
pub(super) fn without_record(text: &str) -> Option<String> {
    use crystalline_core::frontmatter::{key_blocks, split_frontmatter};
    let Some(parts) = split_frontmatter(text) else {
        // An opening line that never closes, or one with a mark or an empty
        // line before it: no frontmatter to the parser, and one to a reader.
        let start = text.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        let opens = start
            .split(ends_line)
            .next()
            .is_some_and(|l| l.trim_end() == "---");
        return (!opens && !may_hold_record(text)).then(|| text.to_string());
    };
    let blocks = key_blocks(parts.yaml)?.blocks;
    let records: Vec<_> = blocks
        .iter()
        .filter(|block| block.key == r::PROVENANCE_KEY)
        .map(|block| &block.value)
        .collect();
    // A record that is no map lost its indent, and its lines are among the
    // other keys.
    if !records.iter().all(|record| record.is_mapping()) {
        return None;
    }
    if !records.is_empty() {
        // The first line below the closing line can be the rest of a record
        // that line was put into: an indented one always, a list item when
        // the record waits for one. A page may open with a list. A record
        // that waits can have got more than one such line.
        let waits = records.iter().any(|record| ends_without_value(record));
        let below = parts
            .body
            .split(ends_line)
            .find(|line| {
                !line.trim().is_empty()
                    && !is_conflict_marker(line)
                    && !(waits && line.trim_end() == "---")
            })
            .unwrap_or_default();
        let item = below.trim_end() == "-" || below.starts_with("- ") || below.starts_with("-\t");
        if below.starts_with(char::is_whitespace) || (item && waits) {
            return None;
        }
    }
    let rest = r::write_provenance(text, &r::Provenance::new()).ok()?;
    (!may_hold_record(&rest)).then_some(rest)
}

/// Whether `c` ends a line for somebody who looks at the text: the parser
/// knows only `\n`, and a text whose lines end otherwise is one line to it.
fn ends_line(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

/// Whether `line` is one a merge puts around the two sides of a conflict.
fn is_conflict_marker(line: &str) -> bool {
    ["<<<<<<<", "|||||||", "=======", ">>>>>>>"]
        .iter()
        .any(|marker| line.starts_with(marker))
}

/// Whether the last key in `value` has no value.
fn ends_without_value(value: &serde_yaml_ng::Value) -> bool {
    use serde_yaml_ng::Value;
    match value {
        Value::Null => true,
        Value::Mapping(map) => map.values().last().is_some_and(ends_without_value),
        Value::Sequence(items) => items.last().is_some_and(ends_without_value),
        _ => false,
    }
}

/// Whether `text` has a line outside fenced code that can be one of a
/// record: a second frontmatter a bad merge left, or one the parser does not
/// take for a frontmatter. It would rather refuse words that look like that
/// than show a login.
fn may_hold_record(text: &str) -> bool {
    use crystalline_core::FenceTracker;
    use crystalline_core::frontmatter::split_frontmatter;
    // Fences are a matter of the body.
    let (yaml, body) = match split_frontmatter(text) {
        Some(parts) => (parts.yaml, parts.body),
        None => ("", text),
    };
    if yaml.split(ends_line).any(is_record_line) {
        return true;
    }
    let mut fences = FenceTracker::new();
    // Found in a fence that is still open: without its end it is no fence.
    let mut unsure = false;
    // Only these two end a line for a fence.
    for line in body.split(['\n', '\r']) {
        let fenced = fences.in_fence(line);
        if line.split(ends_line).any(is_record_line) {
            if !fenced {
                return true;
            }
            unsure = true;
        }
        // An empty line never ends a fence, so it asks whether one is open.
        if !fences.clone().in_fence("") {
            unsure = false;
        }
    }
    unsure
}

/// The keys of a record that no page has for itself. A name is below one of
/// them, however the record was cut or moved.
const RECORD_KEYS: [&str; 6] = [
    r::PAGE_RECORD_KEY,
    r::REFRESH_REQUESTED_KEY,
    r::REFRESH_REQUESTED_BY_KEY,
    "changed_at",
    "changed_by",
    "answered_by",
];

/// Whether `line` is [`r::PROVENANCE_KEY`] as a key at its start, or one of
/// [`RECORD_KEYS`] at any depth, plain, quoted or in a flow map.
fn is_record_line(line: &str) -> bool {
    let is_key = |text: &str, key: &str| {
        text.strip_prefix(key).is_some_and(|rest| {
            rest.trim_start_matches(['"', '\'', ' ', '\t'])
                .starts_with(':')
        })
    };
    // Marks nobody sees, such as a zero-width space, are no start of a word.
    let unseen = |c: char| !c.is_ascii() && !c.is_alphanumeric();
    let line = line.trim_start_matches(unseen);
    let flow = line.trim_start().starts_with('{');
    if is_key(line.trim_start_matches(['"', '\'']), r::PROVENANCE_KEY) {
        return true;
    }
    // In a sentence a comma starts no key.
    let mut parts = line.split(|c| c == '{' || (c == ',' && line.contains('{')));
    parts.any(|part| {
        // `code` in a sentence stays a word.
        let key = part.trim_start_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '`');
        (flow && is_key(key, r::PROVENANCE_KEY)) || RECORD_KEYS.iter().any(|name| is_key(key, name))
    })
}

pub(super) fn why_not_shown(text: &Text) -> &'static str {
    match text {
        Text::NotUtf8 => NOT_UTF8,
        Text::TooLarge => TOO_LARGE,
        Text::Shown(_) | Text::Absent => ABSENT,
    }
}

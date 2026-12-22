//! What GitHub answered for the history of pages, kept in memory.
//!
//! A commit never changes, so nothing here goes out of date: a list is kept
//! under the commit it was read at, and a moved branch asks for a new one.
//! Nothing here knows a reader. The caller asks for the rights first, on
//! every call, and filters what comes out of here after.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::{Arc, Mutex};

const MAX_LISTS: usize = 500;
const MAX_TEXTS: usize = 200;

/// The longest text that is kept. A longer one is read again each time.
const MAX_TEXT_BYTES: usize = 1024 * 1024;

/// One commit of a page, cut to what the history shows. The whole message of
/// a backup names every page it changed, so it is never kept.
#[derive(Debug, Clone)]
pub(super) struct Row {
    pub sha: String,
    pub at: String,
    pub url: Option<String>,
    pub author_name: Option<String>,
    pub author_login: Option<String>,
    /// The first line of the message, for an engram whose messages are shown.
    pub message: Option<String>,
    /// The names a backup's message holds for this page.
    pub editors: Vec<String>,
}

/// One page of the list, newest first.
#[derive(Debug)]
pub(super) struct Rows {
    pub rows: Vec<Row>,
    /// Whether an older page may follow.
    pub full: bool,
}

/// Which list. The repository and the folder in it are part of it, because a
/// domain can be connected anew, and the folder decides what a [`Row`] holds.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct ListKey {
    pub domain: String,
    pub repo: String,
    pub subpath: Option<String>,
    pub path: String,
    pub reference: String,
    pub page: u32,
}

/// Which text.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct TextKey {
    pub repo: String,
    pub path: String,
    pub commit: String,
}

/// A page's file in one commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Text {
    /// Its text, with LF line ends.
    Shown(Arc<str>),
    /// The commit does not hold the file.
    Absent,
    NotUtf8,
    TooLarge,
}

/// A map that drops its oldest entry when it is full.
struct Bounded<K, V> {
    max: usize,
    held: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K: Clone + Eq + Hash, V: Clone> Bounded<K, V> {
    fn new(max: usize) -> Self {
        Bounded {
            max,
            held: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn put(&mut self, key: K, value: V) {
        if self.held.insert(key.clone(), value).is_some() {
            return;
        }
        self.order.push_back(key);
        while self.order.len() > self.max {
            if let Some(oldest) = self.order.pop_front() {
                self.held.remove(&oldest);
            }
        }
    }
}

/// The lists and texts read so far. The locks are never held across an await.
pub(crate) struct HistoryCache {
    lists: Mutex<Bounded<ListKey, Arc<Rows>>>,
    texts: Mutex<Bounded<TextKey, Text>>,
}

impl Default for HistoryCache {
    fn default() -> Self {
        HistoryCache {
            lists: Mutex::new(Bounded::new(MAX_LISTS)),
            texts: Mutex::new(Bounded::new(MAX_TEXTS)),
        }
    }
}

impl HistoryCache {
    pub(super) fn list(&self, key: &ListKey) -> Option<Arc<Rows>> {
        self.lists.lock().unwrap().held.get(key).cloned()
    }

    pub(super) fn keep_list(&self, key: ListKey, rows: Arc<Rows>) {
        self.lists.lock().unwrap().put(key, rows);
    }

    pub(super) fn text(&self, key: &TextKey) -> Option<Text> {
        self.texts.lock().unwrap().held.get(key).cloned()
    }

    pub(super) fn keep_text(&self, key: TextKey, text: &Text) {
        if matches!(text, Text::Shown(text) if text.len() > MAX_TEXT_BYTES) {
            return;
        }
        self.texts.lock().unwrap().put(key, text.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: usize) -> TextKey {
        TextKey {
            repo: "acme/kb".into(),
            path: "a.md".into(),
            commit: n.to_string(),
        }
    }

    #[test]
    fn the_oldest_text_leaves_first() {
        let cache = HistoryCache::default();
        for n in 0..=MAX_TEXTS {
            cache.keep_text(key(n), &Text::Absent);
            // Kept again, it is no new entry and pushes nothing out.
            cache.keep_text(key(n), &Text::Absent);
        }
        assert_eq!(cache.text(&key(0)), None);
        assert_eq!(cache.text(&key(1)), Some(Text::Absent));
        assert_eq!(cache.text(&key(MAX_TEXTS)), Some(Text::Absent));
        assert_eq!(cache.texts.lock().unwrap().held.len(), MAX_TEXTS);
    }

    #[test]
    fn the_oldest_list_leaves_first() {
        let cache = HistoryCache::default();
        let key = |n: usize| ListKey {
            domain: "eng".into(),
            repo: "acme/kb".into(),
            subpath: None,
            path: "a.md".into(),
            reference: n.to_string(),
            page: 1,
        };
        for n in 0..=MAX_LISTS {
            let rows = Rows {
                rows: Vec::new(),
                full: false,
            };
            cache.keep_list(key(n), Arc::new(rows));
        }
        assert!(cache.list(&key(0)).is_none());
        assert!(cache.list(&key(1)).is_some());
    }

    #[test]
    fn a_text_over_the_limit_is_not_kept() {
        let cache = HistoryCache::default();
        let kept = Text::Shown("a".repeat(MAX_TEXT_BYTES).into());
        let long = Text::Shown("a".repeat(MAX_TEXT_BYTES + 1).into());
        cache.keep_text(key(1), &kept);
        cache.keep_text(key(2), &long);
        assert_eq!(cache.text(&key(1)), Some(kept));
        assert_eq!(cache.text(&key(2)), None);
    }
}

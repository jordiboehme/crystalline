//! Who edited the pages of a Reflection since their last backup, kept until
//! a backup names them in its commit message.
//!
//! The notes are a file beside the domain's origin state and stay on this
//! server: they hold logins, and the commit message, which the whole
//! repository reads, holds only display names. A login is looked up when the
//! backup runs, and one that answers no name goes out as "Someone". So does an
//! agent whose name is the login of an account.
//!
//! The notes are a side matter. A write never fails for them and a backup
//! never waits for them: what cannot be read counts as no notes, and what
//! cannot be written is a debug line.

use crystalline_remote::backup_message::{self, SOMEONE};
use crystalline_remote::reflections_backup as backup;
use serde::{Deserialize, Serialize};

use super::*;
use crate::scope::{OWNER_IDENTITY_NAME, ReflectionCaller, Scope};

/// The file of the notes in the domain's origin state directory.
const FILE: &str = "reflections-editors.json";

const VERSION: u32 = 1;

/// How long a backup waits for the display names.
const NAMES_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The display names of accounts, for a text people outside this server read.
#[async_trait::async_trait]
pub trait DisplayNames: Send + Sync {
    /// The display name of each of `logins` that has one, by the login as it
    /// was given. A login that is no account (any more), or whose name cannot
    /// be read now, has no entry.
    async fn display(&self, logins: &[String]) -> HashMap<String, String>;
}

/// Who edited a page. The kind is kept, because only an account's name is
/// looked up: an agent shows under its own name, and one that has the name of
/// an account must not show as that person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub(crate) enum BackupEditor {
    /// An account, by its login.
    Account(String),
    /// An agent, by the name it goes by.
    Agent(String),
    /// Somebody with no name to look up: the machine owner, or an agent that
    /// is known only by the account it works for.
    Unnamed,
}

impl BackupEditor {
    /// The person with this login, as a room or a request authenticated them.
    pub(crate) fn person(login: &str) -> BackupEditor {
        if login == OWNER_IDENTITY_NAME {
            BackupEditor::Unnamed
        } else {
            BackupEditor::Account(login.to_string())
        }
    }

    pub(crate) fn of(caller: &ReflectionCaller) -> BackupEditor {
        let account = match &caller.scope {
            Scope::Agent { name, .. } => return BackupEditor::Agent(name.clone()),
            Scope::User { account, .. } => Some(account.as_str()),
            _ => None,
        };
        if caller.author.agent {
            return client_name(&caller.author.name, account)
                .map_or(BackupEditor::Unnamed, BackupEditor::Agent);
        }
        BackupEditor::person(account.unwrap_or(&caller.author.name))
    }
}

/// The client's own name in an MCP writer name, which reads "client for
/// login" when a person's agent writes. `None` when only the login is there.
fn client_name(author: &str, account: Option<&str>) -> Option<String> {
    let author = author.trim();
    if author.starts_with("for ") {
        return None;
    }
    let (client, named) = match author.split_once(" for ") {
        Some((client, _)) => (client.trim(), true),
        None => (author, false),
    };
    // Compared by letters and digits, because the writer name replaces some
    // characters of a login.
    let bare = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let shown = bare(client);
    let is_login = account.map(bare).is_some_and(|login| {
        // A writer name is cut to a length, so a login that stands alone can
        // miss its end.
        login == shown || (!named && login.starts_with(&shown))
    });
    (!shown.is_empty() && !is_login).then(|| client.to_string())
}

/// One editor of one page. `n` is new for each edit, so a backup takes away
/// exactly the notes it read and never one that came while it ran, also when
/// the same person edited the same page again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Note {
    who: BackupEditor,
    n: u64,
}

/// The notes of each page, by its path below the Reflection folder.
pub(crate) type Notes = BTreeMap<String, Vec<Note>>;

#[derive(Debug, Default, Serialize, Deserialize)]
struct Editors {
    v: u32,
    next: u64,
    pages: Notes,
}

impl Editors {
    fn note(&mut self, inner: &str, who: &[BackupEditor]) {
        let notes = self.pages.entry(inner.to_string()).or_default();
        for who in who {
            notes.retain(|note| note.who != *who);
            notes.push(Note {
                who: who.clone(),
                n: self.next,
            });
            self.next += 1;
        }
    }

    /// The notes of the page at `from` go to `to`. Whether there were any.
    fn move_page(&mut self, from: &str, to: &str) -> bool {
        let Some(moved) = self.pages.remove(from) else {
            return false;
        };
        let notes = self.pages.entry(to.to_string()).or_default();
        for note in moved {
            match notes.iter_mut().find(|there| there.who == note.who) {
                Some(there) => there.n = there.n.max(note.n),
                None => notes.push(note),
            }
        }
        true
    }

    /// Drop the notes `seen` holds after a backup of the pages in `carried`,
    /// but not those of the pages in `held`. Whether one was there.
    fn forget_backed_up(
        &mut self,
        seen: &Notes,
        held: &BTreeSet<String>,
        carried: &BTreeSet<String>,
    ) -> bool {
        // A held page is in the files too, but its text stays here.
        let went_out = |page: &str| carried.contains(page) && !held.contains(page);
        let mut gone = BTreeSet::new();
        for (inner, notes) in seen {
            for note in notes {
                let now = page_of(&self.pages, note.n);
                // The text went out, at the path that was read or at the one
                // the page has by now. Without a name for it in the commit
                // the note goes all the same: on the next commit it would put
                // the name on somebody else's change.
                let backed_up = went_out(inner) || now.is_some_and(|page| went_out(page));
                // Still noted at a path that was not in the files: deleted by
                // hand. One that is elsewhere by now was moving, and the next
                // backup carries it.
                let deleted = now == Some(inner) && !held.contains(inner);
                if backed_up || deleted {
                    gone.insert(note.n);
                }
            }
        }
        self.forget(&gone)
    }

    /// Drop the notes numbered in `gone`, wherever their page is by now.
    /// Whether one was there.
    fn forget(&mut self, gone: &BTreeSet<u64>) -> bool {
        let count = |pages: &Notes| pages.values().map(Vec::len).sum::<usize>();
        let before = count(&self.pages);
        for notes in self.pages.values_mut() {
            notes.retain(|note| !gone.contains(&note.n));
        }
        self.pages.retain(|_, notes| !notes.is_empty());
        count(&self.pages) != before
    }
}

/// The page the note numbered `n` is at.
fn page_of(notes: &Notes, n: u64) -> Option<&String> {
    notes
        .iter()
        .find(|(_, there)| there.iter().any(|note| note.n == n))
        .map(|(page, _)| page)
}

/// The notes a backup read, each at the page whose text the backup carries
/// (`carried`). `now` is a second read, made after the files were read: a page
/// that moved in between is in the files at its new path only. One that is in
/// them at neither path stays where it was read.
fn located(noted: Notes, now: &Notes, carried: &BTreeSet<String>) -> Notes {
    let mut at = Notes::new();
    for (inner, notes) in noted {
        for note in notes {
            let moved_to = page_of(now, note.n)
                .filter(|page| !carried.contains(&inner) && carried.contains(*page));
            at.entry(moved_to.unwrap_or(&inner).clone())
                .or_default()
                .push(note);
        }
    }
    at
}

fn load(dir: &Path) -> Editors {
    let read = match std::fs::read(dir.join(FILE)) {
        Ok(bytes) => serde_json::from_slice::<Editors>(&bytes).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Editors::default(),
        Err(e) => Err(e.to_string()),
    };
    match read {
        Ok(editors) if editors.v == VERSION => editors,
        Ok(editors) => {
            tracing::debug!(
                "the editors of the next backup have the unknown version {}",
                editors.v
            );
            Editors::default()
        }
        Err(e) => {
            tracing::debug!("the editors of the next backup cannot be read: {e}");
            Editors::default()
        }
    }
}

fn save(dir: &Path, editors: &mut Editors) -> std::io::Result<()> {
    editors.v = VERSION;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{FILE}.tmp"));
    std::fs::write(&tmp, serde_json::to_vec(editors)?)?;
    std::fs::rename(&tmp, dir.join(FILE)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Whether `name` only says what `login` is, in any letter case and with or
/// without the at sign of a mention. An account made without a display name
/// holds the login as it was typed ("JBoehme" for `jboehme`), so the case
/// proves nothing. The price: the chosen name "Anna" of the login `anna` is
/// "Someone" too. Every comparison of a name with its login is here, so that
/// this can change in one place.
pub(super) fn shows_login(name: &str, login: &str) -> bool {
    let plain = |text: &str| {
        backup_message::clean_name(text)
            .trim_start_matches('@')
            .to_lowercase()
    };
    plain(name) == plain(login)
}

/// What a name says when it is read as the login of an account here.
pub(super) enum NamedAccount {
    /// No account has that login.
    None,
    /// An account with this display name, which is neither the login nor an
    /// address.
    Shows(String),
    /// An account with no name to show, or one that could not be looked up.
    Nameless,
}

/// `name` for a text many people read: [`SOMEONE`] for one that shows an address.
pub(super) fn public_name(name: &str) -> String {
    let name = backup_message::clean_name(name);
    let address = name
        .split_whitespace()
        .any(|word| word.trim_matches('@').contains('@'));
    if address { SOMEONE.to_string() } else { name }
}

impl Engine {
    /// Who a login is to a reader of the backup branch. Installed once by the
    /// daemon, over its accounts; a second call changes nothing.
    pub fn set_display_names(&self, names: Arc<dyn DisplayNames>) {
        let _ = self.display_names.set(names);
    }

    /// The account whose login `name` is, in any letter case and with or
    /// without the at sign of a mention. When the accounts cannot be read, it
    /// might be one, so the answer is [`NamedAccount::Nameless`].
    pub(super) async fn account_named(&self, name: &str) -> NamedAccount {
        let login = backup_message::clean_name(name);
        let login = login.trim_start_matches('@');
        // No login holds a space, and most names of people do.
        if login.is_empty() || login.contains(char::is_whitespace) {
            return NamedAccount::None;
        }
        let Some(access) = self.domain_access.get() else {
            return NamedAccount::None;
        };
        match access.account_contact(login).await {
            Ok(None) => NamedAccount::None,
            Ok(Some(account)) if shows_login(&account.display, login) => NamedAccount::Nameless,
            Ok(Some(account)) => match public_name(&account.display) {
                name if name == SOMEONE => NamedAccount::Nameless,
                name => NamedAccount::Shows(name),
            },
            Err(e) => {
                tracing::warn!(error = %e, "whether a name is a login could not be checked; showing nobody");
                NamedAccount::Nameless
            }
        }
    }

    /// Note that `who` edited the page at `inner`, for its next backup. Called
    /// after the page is written, so a backup that reads the note also reads
    /// the text. A domain without an origin has no backup, and notes nobody.
    pub(crate) fn note_backup_editors(&self, domain: &str, inner: &str, who: &[BackupEditor]) {
        let connected = self
            .domain_entry(domain)
            .is_ok_and(|entry| entry.origin.is_some());
        if who.is_empty() || !connected {
            return;
        }
        self.change_backup_editors(domain, |editors| {
            editors.note(inner, who);
            true
        });
    }

    /// The page at `from` is at `to` now, and so are its notes.
    pub(crate) fn move_backup_editors(&self, domain: &str, from: &str, to: &str) {
        self.change_backup_editors(domain, |editors| editors.move_page(from, to));
    }

    /// The page at `inner` is deleted: a page created there later is another
    /// one.
    pub(crate) fn forget_backup_editors(&self, domain: &str, inner: &str) {
        self.change_backup_editors(domain, |editors| editors.pages.remove(inner).is_some());
    }

    /// The notes of `domain` as they are now.
    pub(crate) fn backup_editors(&self, domain: &str) -> Notes {
        let Ok(dir) = self.origin_state_dir(domain) else {
            return Notes::new();
        };
        let _one = self.lock_backup_editors();
        load(&dir).pages
    }

    /// `noted`, read before the files of a backup, with each note at the page
    /// whose text the backup carries ([`located`]). Called after the files are
    /// read.
    pub(crate) fn locate_backup_editors(
        &self,
        domain: &str,
        noted: Notes,
        carried: &BTreeSet<String>,
    ) -> Notes {
        if noted.keys().all(|inner| carried.contains(inner)) {
            return noted;
        }
        located(noted, &self.backup_editors(domain), carried)
    }

    /// A backup of the pages in `carried` is done: drop the notes it read
    /// (`seen`), and keep every later one and those of the pages in `held`.
    pub(crate) fn drop_backed_up_editors(
        &self,
        domain: &str,
        seen: &Notes,
        held: &BTreeSet<String>,
        carried: &BTreeSet<String>,
    ) {
        if !seen.is_empty() {
            self.change_backup_editors(domain, |editors| {
                editors.forget_backed_up(seen, held, carried)
            });
        }
    }

    /// Drop the notes `seen` holds and keep every later one.
    pub(crate) fn drop_backup_editors(&self, domain: &str, seen: &Notes) {
        let gone: BTreeSet<u64> = seen.values().flatten().map(|note| note.n).collect();
        if !gone.is_empty() {
            self.change_backup_editors(domain, |editors| editors.forget(&gone));
        }
    }

    /// `domain` was unregistered: its notes go with it.
    pub(crate) fn remove_backup_editors(&self, dir: &Path) {
        let _one = self.lock_backup_editors();
        let _ = std::fs::remove_file(dir.join(FILE));
    }

    /// One read, change and write of the notes, with no other in between.
    /// `change` says whether there is something to write.
    fn change_backup_editors(&self, domain: &str, change: impl FnOnce(&mut Editors) -> bool) {
        let Ok(dir) = self.origin_state_dir(domain) else {
            return;
        };
        let _one = self.lock_backup_editors();
        let mut editors = load(&dir);
        if change(&mut editors)
            && let Err(e) = save(&dir, &mut editors)
        {
            tracing::debug!(
                domain = %domain,
                "the editors of the next backup cannot be written: {e}"
            );
        }
    }

    fn lock_backup_editors(&self) -> std::sync::MutexGuard<'_, ()> {
        self.backup_editors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The message of a backup of `files`, naming who `noted` holds for each
    /// page the commit changes. A page in `held` stays off the branch, and its
    /// name with it. A page that is again what the last backup carried has no
    /// line: the commit does not touch it.
    pub(crate) async fn backup_message(
        &self,
        domain: &str,
        spec: &OriginSpec,
        state_dir: &Path,
        files: &BTreeMap<String, Vec<u8>>,
        held: &BTreeSet<String>,
        noted: &Notes,
    ) -> String {
        let edited: BTreeMap<&String, &Vec<Note>> = files
            .keys()
            .filter_map(|path| {
                let inner = backup::reflection_path(spec, path)?;
                if held.contains(inner) {
                    return None;
                }
                Some((path, noted.get(inner)?))
            })
            .collect();
        let changed = backup::changed_since_backup(
            state_dir,
            files.iter().filter(|(path, _)| edited.contains_key(path)),
        );
        let edited: Vec<(&String, &Vec<Note>)> = edited
            .into_iter()
            .filter(|(path, _)| changed.contains(*path))
            .collect();
        let logins: BTreeSet<String> = edited
            .iter()
            .flat_map(|(_, notes)| notes.iter())
            .filter_map(|note| match &note.who {
                BackupEditor::Account(login) => Some(login.clone()),
                _ => None,
            })
            .collect();
        let shown = self.shown_names(domain, logins).await;
        let agents: BTreeSet<&str> = edited
            .iter()
            .flat_map(|(_, notes)| notes.iter())
            .filter_map(|note| match &note.who {
                BackupEditor::Agent(name) => Some(name.as_str()),
                _ => None,
            })
            .collect();
        let agents = self.shown_agents(agents).await;
        let editors = edited
            .into_iter()
            .map(|(path, notes)| {
                let names = notes
                    .iter()
                    .map(|note| match &note.who {
                        BackupEditor::Account(login) => shown
                            .get(login)
                            .filter(|name| !shows_login(name, login))
                            .map(|name| public_name(name))
                            .unwrap_or_else(|| SOMEONE.to_string()),
                        BackupEditor::Agent(name) => agents
                            .get(name.as_str())
                            .cloned()
                            .unwrap_or_else(|| SOMEONE.to_string()),
                        BackupEditor::Unnamed => SOMEONE.to_string(),
                    })
                    .collect();
                (path.clone(), names)
            })
            .collect();
        backup_message::compose(&format!("Back up the Reflection of {domain}"), &editors)
    }

    /// How each agent in `names` is named: by its own name, and not at all
    /// when that is the login of an account. One whose check does not come in
    /// time has no entry, because the backup does not wait for it.
    async fn shown_agents<'a>(&self, names: BTreeSet<&'a str>) -> HashMap<&'a str, String> {
        let mut shown = HashMap::new();
        let _ = tokio::time::timeout(NAMES_WAIT, async {
            for name in names {
                if let NamedAccount::None = self.account_named(name).await {
                    shown.insert(name, public_name(name));
                }
            }
        })
        .await;
        shown
    }

    /// The display names of `logins`. Empty when nobody can be asked or no
    /// answer comes in time: the backup is the safety copy of the pages, so it
    /// goes out without the names instead of waiting for them.
    async fn shown_names(&self, domain: &str, logins: BTreeSet<String>) -> HashMap<String, String> {
        let Some(names) = self.display_names.get().filter(|_| !logins.is_empty()) else {
            return HashMap::new();
        };
        let logins: Vec<String> = logins.into_iter().collect();
        match tokio::time::timeout(NAMES_WAIT, names.display(&logins)).await {
            Ok(shown) => shown,
            Err(_) => {
                tracing::warn!(
                    domain = %domain,
                    "reflection backup: the display names of the editors did not come in time, so the backup of {domain} names them Someone"
                );
                HashMap::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(login: &str) -> BackupEditor {
        BackupEditor::Account(login.to_string())
    }

    fn numbers(notes: &Notes) -> BTreeSet<u64> {
        notes.values().flatten().map(|note| note.n).collect()
    }

    fn who(editors: &Editors, inner: &str) -> Vec<BackupEditor> {
        editors
            .pages
            .get(inner)
            .into_iter()
            .flatten()
            .map(|note| note.who.clone())
            .collect()
    }

    #[test]
    fn a_note_made_after_the_read_stays() {
        let mut editors = Editors::default();
        editors.note("a.md", &[account("anna"), account("bo")]);
        let seen = numbers(&editors.pages);
        editors.note("a.md", &[account("anna")]);
        editors.note("b.md", &[account("bo")]);
        assert!(editors.forget(&seen));
        assert_eq!(who(&editors, "a.md"), [account("anna")]);
        assert_eq!(who(&editors, "b.md"), [account("bo")]);
        assert!(!editors.forget(&seen));
    }

    #[test]
    fn a_moved_note_is_still_the_one_that_was_read() {
        let mut editors = Editors::default();
        editors.note("a.md", &[account("anna")]);
        let seen = numbers(&editors.pages);
        assert!(editors.move_page("a.md", "b.md"));
        assert!(!editors.move_page("a.md", "b.md"));
        editors.note("b.md", &[account("bo")]);
        assert_eq!(who(&editors, "b.md"), [account("anna"), account("bo")]);
        assert!(editors.forget(&seen));
        assert_eq!(who(&editors, "b.md"), [account("bo")]);
        assert!(!editors.pages.contains_key("a.md"));
    }

    fn pages(inner: &[&str]) -> BTreeSet<String> {
        inner.iter().map(|page| page.to_string()).collect()
    }

    /// The backup read the notes, the page moved, and the backup read the
    /// files: the text goes out at the new path, and so do its editors.
    #[test]
    fn a_page_that_moves_between_the_two_reads_keeps_its_editors() {
        let mut editors = Editors::default();
        editors.note("old.md", &[account("anna")]);
        let read = editors.pages.clone();
        editors.move_page("old.md", "new.md");
        editors.note("new.md", &[account("bo")]);
        let seen = located(read, &editors.pages, &pages(&["new.md"]));
        assert_eq!(seen.keys().collect::<Vec<_>>(), ["new.md"]);
        assert_eq!(seen["new.md"].len(), 1, "only what was read before");
        assert!(editors.forget_backed_up(&seen, &pages(&[]), &pages(&["new.md"])));
        assert_eq!(who(&editors, "new.md"), [account("bo")]);
    }

    /// The files had the new path before the notes did: the text went out
    /// with no name. Kept, the note would put anna on the next change, which
    /// is somebody else's.
    #[test]
    fn a_move_the_notes_learn_late_is_no_name_for_a_later_change() {
        let mut editors = Editors::default();
        editors.note("old.md", &[account("anna")]);
        let carried = pages(&["new.md"]);
        let seen = located(editors.pages.clone(), &editors.pages, &carried);
        editors.move_page("old.md", "new.md");
        editors.note("new.md", &[account("bo")]);
        assert!(editors.forget_backed_up(&seen, &pages(&[]), &carried));
        assert_eq!(who(&editors, "new.md"), [account("bo")]);
    }

    /// The same move of a page that is held back: its text did not go out.
    #[test]
    fn a_held_page_that_moved_keeps_its_editors() {
        let mut editors = Editors::default();
        editors.note("old.md", &[account("anna")]);
        let carried = pages(&["new.md"]);
        let seen = located(editors.pages.clone(), &editors.pages, &carried);
        editors.move_page("old.md", "new.md");
        assert!(!editors.forget_backed_up(&seen, &carried, &carried));
        assert_eq!(who(&editors, "new.md"), [account("anna")]);
    }

    /// The files are read folder by folder, so a move can put a page into a
    /// folder that was read already: neither path is in the files, and the
    /// next backup is the one that names its editors.
    #[test]
    fn a_page_the_file_read_missed_keeps_its_editors() {
        let mut editors = Editors::default();
        editors.note("b/old.md", &[account("anna")]);
        let read = editors.pages.clone();
        editors.move_page("b/old.md", "a/new.md");
        let carried = pages(&["other.md"]);
        let seen = located(read, &editors.pages, &carried);
        assert!(!editors.forget_backed_up(&seen, &pages(&[]), &carried));
        assert_eq!(who(&editors, "a/new.md"), [account("anna")]);
    }

    /// The files were read before the move: the old path went out.
    #[test]
    fn a_page_that_moves_after_both_reads_is_named_at_the_old_path() {
        let mut editors = Editors::default();
        editors.note("old.md", &[account("anna")]);
        let read = editors.pages.clone();
        editors.move_page("old.md", "new.md");
        let carried = pages(&["old.md"]);
        let seen = located(read, &editors.pages, &carried);
        assert_eq!(seen.keys().collect::<Vec<_>>(), ["old.md"]);
        assert!(editors.forget_backed_up(&seen, &pages(&[]), &carried));
        assert!(editors.pages.is_empty());
    }

    /// Deleted by hand: nothing else tells the notes, and a page made there
    /// later is another one. A held page keeps its notes.
    #[test]
    fn a_page_gone_from_the_disk_is_forgotten_and_a_held_one_is_not() {
        let mut editors = Editors::default();
        editors.note("gone.md", &[account("anna")]);
        editors.note("held.md", &[account("bo")]);
        let carried = pages(&["held.md"]);
        let seen = located(editors.pages.clone(), &editors.pages, &carried);
        assert!(editors.forget_backed_up(&seen, &pages(&["held.md"]), &carried));
        assert_eq!(editors.pages.keys().collect::<Vec<_>>(), ["held.md"]);
    }

    #[test]
    fn the_file_comes_back_as_written_and_a_broken_one_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("eng");
        assert!(load(&dir).pages.is_empty());
        let mut editors = Editors::default();
        let all = [
            account("anna"),
            BackupEditor::Agent("claude-code".into()),
            BackupEditor::Unnamed,
        ];
        editors.note("a.md", &all);
        save(&dir, &mut editors).unwrap();
        let read = load(&dir);
        assert_eq!(read.pages, editors.pages);
        assert_eq!(read.next, 3);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        for broken in ["", "{", "[]", r#"{"v":99,"next":0,"pages":{}}"#] {
            std::fs::write(dir.join(FILE), broken).unwrap();
            assert!(load(&dir).pages.is_empty(), "{broken}");
        }
    }

    #[test]
    fn an_agent_never_shows_the_login_it_works_for() {
        for (author, account, client) in [
            (
                "claude-code/2.0 for anna",
                Some("anna"),
                Some("claude-code/2.0"),
            ),
            ("claude-code for agent nightly", None, Some("claude-code")),
            ("claude-code", None, Some("claude-code")),
            ("claude-code", Some("anna"), Some("claude-code")),
            ("anna@corp.example", Some("anna@corp.example"), None),
            ("anna@corp.ex", Some("anna@corp.example"), None),
            ("Anna for anna", Some("anna"), None),
            ("for anna", Some("anna"), None),
            (" for anna", Some("anna"), None),
            ("", None, None),
            ("- for anna", Some("anna"), None),
        ] {
            assert_eq!(
                client_name(author, account).as_deref(),
                client,
                "{author:?}"
            );
        }
    }

    #[test]
    fn the_editor_is_the_account_the_agent_or_nobody() {
        let user = Scope::User {
            account: "anna".into(),
            admin: false,
        };
        let of = |caller| BackupEditor::of(&caller);
        assert_eq!(
            of(ReflectionCaller::person(user.clone(), "Shown")),
            account("anna")
        );
        assert_eq!(
            of(ReflectionCaller::agent(user, "cli for anna", false)),
            BackupEditor::Agent("cli".into())
        );
        assert_eq!(of(ReflectionCaller::owner()), BackupEditor::Unnamed);
    }

    #[test]
    fn a_name_with_an_address_is_someone() {
        assert_eq!(public_name("Anna <anna@corp.example>"), SOMEONE);
        assert_eq!(public_name("anna@corp"), SOMEONE);
        assert_eq!(public_name("@anna"), "@anna");
        assert_eq!(public_name("Anna A"), "Anna A");
    }
}

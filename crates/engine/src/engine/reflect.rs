//! `reflect`: the Reflection's work queue - feedback, update, review - recomputed
//! on every call and never stored, the shape of evolve's queue.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crystalline_core::conventional::parse_conventional;
use crystalline_core::reflection::{self as r, ReflectionState, Structure};
use crystalline_core::threads::{self as th, SectionRef, ThreadStatus, Waiting};
use crystalline_remote::fanout;

use super::reflection::{
    EngramFact, ReflectionAccess, reflection_abs, source_state, source_view, thread_view,
};
use super::sources::{HIDDEN_SOURCE_NOTE, Reach, TOO_WIDE_NOTE, unavailable_note};
use super::*;
use crate::scope::{ReflectionCaller, ReflectionRight, Scope};

mod covers;
mod pages;

pub(crate) use pages::{
    has_own_stale_item, marked_version_matches, owned_done, owned_tree, stale_base, stale_mark,
};

/// How an agent works the queue, returned with every page.
pub const REFLECT_GUIDANCE: &str = "Work feedback items first: read what the person changed and decide - take it into the engrams (change them, then write_reflection the section with its sources), keep it as their text (write_reflection action=settle outcome=kept), or answer it in a thread (discuss with answers_feedback). Taking feedback into the engrams of another domain needs write access there; without it, answer in a thread or settle it as kept. When an engram write is refused in a run, answer in a thread or settle it as kept too, and say so in the run's summary. Then update items: bring changed engrams into their sections and write them with sources; for a source_too_wide item, the section cites a domain fewer people may read than the page's domain: write the section again without that source and without the text drawn from it (the check sees only named sources, so dropping the source and keeping its text still leaks it); when write_reflection refuses a source for the same reason, leave out its text as well, unless your person, asked, wants to share it on purpose (the write asks them when their client can, and Fluid's Review offers it on the item; this is a deliberate step for a person, not a guard against their own agent; an unattended run never asks, cannot read such a domain at all, and leaves the text out); cover unreflected engrams with a new section or reflection, or, when an unreflected folder needs no page (for example the pact gives it none on purpose), dismiss it with write_reflection action=dismiss and the item's folder and version, so no run looks at it again until its engrams change (the answer's dismissed lists such folders; action=undismiss takes one back); move pages the pact's structure does not fit (its ## Structure bullets are globs, one per top-level bullet); apply a changed pact to the pages it affects, and when the pages follow the pact again, settle PACT.md (write_reflection action=settle without sections settles the whole page). A section built from tentative engrams (status draft, proposed, idea, poc or open) shows a status chip, for example :status[Proposed]{purple}. A chip is text, so it stays on a page whose PACT allows only plain text and tables, unless the PACT says no chips. When a person asks you for a page or space in a session with them, add a bullet to the pact's ## Pages (add the heading if the pact has none) with its path or glob, their request in their words, who asked and the date. Add a matching ## Structure glob and name each section's sources. To place new engrams read ## Pages, and to recreate a page rebuild it from its bullet. An unattended run (a scheduled run or an agent of the loops) writes no pact text (PACT.md or a page pact), moves no page that has its own page pact and changes no page's freshness or follows: where feedback or a thread asks for such a change, answer in the thread and leave the change to a curator, and leave an item on a pact file whose fix changes its text (a missing file, an embedded engram attachment) for a curator, asked in a thread; it still settles a pact. Files under reflections/assets/: link an unreferenced file from the section it belongs to, or remove it with write_reflection action=delete_asset (ask first: removing is irreversible); for a missing file, correct the link, or ask a person to add the file when no engram holds it; an engram attachment cannot be embedded, so copy it into reflections/assets/ yourself (read_engram with include_images: false, then write_reflection action=write_asset) and point the link there. A host_moved item means this instance took the domain over on a shared database and its disk lacks files the previous host wrote: their rows are kept and counted, never written here, so do not rewrite or delete those pages and files; ask a person to copy the domain folder over (or restore it) and sync, or to run the sync with --accept-disk if the files are gone for good. A stale item means the page's freshness ran out or a person marked it not fresh (refresh_requested, owned_marked): reconcile it with its pacts - read the pact texts the answer's pacts carries, in chain order, search the domains you may read for what changed, change only what new information requires and name every source; create the pages its pact asks for with owner set to the page, update the pages it owns and retire the obsolete ones (retire, never delete: an unattended run cannot delete); then record write_reflection action=reconciled with outcome updated or unchanged for each page, the owned pages first and the owner last (the owner with the item's version), skipping the pages in owned_reconciled. changed_engrams 0 lets a page that does not move with the calendar be recorded unchanged at once, unless the page is marked not fresh (refresh_requested, or listed in owned_marked): then read its pacts, the presentation rules and its sources and search before you record it; when a reconciled receipt names still_marked, read the queue again; null means the count is unknown. For page_pact_changed apply the changed pact, then settle the pact file; when its pacts is empty and pact_hash_changed is true, no pact text changed but the page's settings or the pages it follows did, so bring the page in line and record write_reflection action=reconciled; for owner_gone retire the page, or retire it and restore it without owner; for link_retired and link_broken correct or drop the link. Answer review threads in plain words - the people reading them may not see engrams. Answer a person's thread and leave it open. The person who opened it resolves it. Post in a thread only when a person must answer or decide (a question about a page or pact that is empty, unclear, wrong or contradicts the engrams; a decision only a person can take; a change only a curator can make) and to answer a person; never post a progress report (progress shows on the page and in the run's summary), and do not post a request again that an open thread already holds, unless something about it changed. A thread item carries the label of its opening comment and whether it blocks: answer blocking threads first; a praise needs no answer unless it asks something. On a domain only you read, a page may cite engrams of connected domains (by their local name), and the pact's ## Covers bullets (<domain>/<folder glob>) choose which folders count as unreflected. A source shown unavailable carries a reason: not_registered (its domain is not registered here: keep it while the domain may come back), not_asked (its domain comes from a connected server this session or page does not ask), no_answer (its server did not answer) or cut (its server cut its answer short); keep it, and drop it only by writing its section's sources without it. Present every page you write with the crystalline-presentation skill (the skills tool serves it).";

/// An off-structure item's hint when no Structure glob fits any page.
pub const STRUCTURE_HINT: &str = "The pact's ## Structure bullets are read as globs, one per top-level bullet, for example - guides/*.md. None of them matches a page.";

const DEFAULT_LIMIT: usize = 10;
const MAX_LIMIT: usize = 100;

/// One open item of a domain's Reflection.
#[derive(Debug, Clone)]
struct Item {
    kind: &'static str,
    what: &'static str,
    domain: String,
    path: String,
    /// The section's id; `None` for an item about a whole page, the pact or
    /// a folder, and for a section with no id yet (then `heading` names it).
    section: Option<String>,
    heading: String,
    age_secs: i64,
    extra: Value,
    /// What the item's version is a hash of: only what moves when the item
    /// really changes (a thread's last entry, a feedback's text, a section's
    /// source checksums), never an age. See [`item_basis`].
    basis: String,
}

/// Which section an item is about, for grouping: its id, else its heading.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum SectionKey {
    Id(String),
    Heading(String),
}

impl Item {
    /// The group an item belongs to: the section it names, or none (a group
    /// of its own).
    fn group(&self) -> Option<(String, String, SectionKey)> {
        let key = match &self.section {
            Some(id) => SectionKey::Id(id.clone()),
            None if !self.heading.is_empty() => SectionKey::Heading(self.heading.clone()),
            None => return None,
        };
        Some((self.domain.clone(), self.path.clone(), key))
    }

    /// Feedback, then update, then review inside a group.
    fn rank(&self) -> u8 {
        match self.kind {
            "feedback" => 0,
            "update" => 1,
            _ => 2,
        }
    }

    /// Whether the item is a thread whose opening comment blocks: it comes
    /// before the other items of its rank in its group.
    fn blocks(&self) -> bool {
        self.extra.get("blocking") == Some(&Value::Bool(true))
    }
}

/// The age at `now` of what happened `at`. The caller reads the clock once
/// for everything it orders by age, so equal times give equal ages.
fn secs_since_rfc3339(at: Option<&str>, now: Stamp) -> Option<i64> {
    let at = time::parse_rfc3339(at?)?;
    Some((now - at.stamp()).num_seconds().max(0))
}

/// [`secs_since_rfc3339`] for a time in seconds since the epoch.
fn secs_since_epoch(mtime: i64, now: Stamp) -> i64 {
    (now.unix_seconds() - mtime).max(0)
}

/// An item's version: a sha256 over `parts`, each closed by a NUL so two
/// splits of one text never hash alike.
fn item_basis<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update([0u8]);
    }
    crystalline_index::hex_lower(&hasher.finalize())
}

/// A thread's version: how many entries it holds and its last one, so a
/// new message moves it and the passing of time does not.
fn thread_basis(thread: &th::Thread) -> String {
    let count = thread.entries.len().to_string();
    match thread.entries.last() {
        Some(last) => item_basis([
            thread.id.as_str(),
            count.as_str(),
            last.at.as_str(),
            last.author.name.as_str(),
            last.text.as_str(),
        ]),
        None => item_basis([thread.id.as_str(), count.as_str()]),
    }
}

/// Rank items: every group holding feedback first (oldest first among
/// them), then a stale page a person marked not fresh, then every other
/// group oldest first; feedback before update before review inside a
/// group, and a blocking thread before the other threads of its group.
fn rank(items: Vec<Item>) -> Vec<Item> {
    let mut groups: Vec<Vec<Item>> = Vec::new();
    let mut index: HashMap<(String, String, SectionKey), usize> = HashMap::new();
    for item in items {
        match item.group() {
            Some(key) => {
                let at = *index.entry(key).or_insert_with(|| {
                    groups.push(Vec::new());
                    groups.len() - 1
                });
                groups[at].push(item);
            }
            None => groups.push(vec![item]),
        }
    }
    for group in &mut groups {
        group.sort_by_key(|item| (item.rank(), !item.blocks()));
    }
    let oldest = |g: &Vec<Item>| g.iter().map(|i| i.age_secs).max().unwrap_or(0);
    let order = |a: &Vec<Item>, b: &Vec<Item>| {
        oldest(b)
            .cmp(&oldest(a))
            .then_with(|| a[0].path.cmp(&b[0].path))
    };
    groups.sort_by(order);
    // Every group holding feedback comes first as a block, oldest first
    // among them: a person's change is worked before anything else, so a
    // run that reads only the first page sees it, however many old groups
    // wait. A page a person marked not fresh (`refresh_requested`, or a
    // page it owns in `owned_marked`) is a person's request too: it comes
    // right after the feedback, ahead of every other group whatever its
    // age. Every other group follows by age, and a stale page whose
    // freshness only ran out keeps its place by age among them (before a
    // group of the same age and page). `merge_reflect` in
    // crystalline-remote applies the same rule to a merged queue.
    let has_feedback = |g: &Vec<Item>| g.iter().any(|i| i.kind == "feedback");
    let (feedback, rest): (Vec<Vec<Item>>, Vec<Vec<Item>>) =
        groups.into_iter().partition(has_feedback);
    let (stale, rest): (Vec<Vec<Item>>, Vec<Vec<Item>>) = rest
        .into_iter()
        .partition(|g| g.iter().any(|i| i.what == "stale"));
    let (marked, stale): (Vec<Vec<Item>>, Vec<Vec<Item>>) = stale.into_iter().partition(|g| {
        g.iter()
            .any(|i| i.what == "stale" && fanout::marked_by_a_person(&i.extra))
    });
    let mut stale = stale.into_iter().peekable();
    let mut out: Vec<Vec<Item>> = marked;
    for group in rest {
        while stale
            .peek()
            .is_some_and(|s| order(s, &group) != std::cmp::Ordering::Greater)
        {
            out.extend(stale.next());
        }
        out.push(group);
    }
    out.extend(stale);
    // A thread on the whole page comes before the other threads of its
    // page, so a reader's word on the page is read before the sections it
    // is about; no other group moves (`page_threads_first`, the same rule
    // `merge_reflect` in crystalline-remote applies to a merged queue). It
    // applies behind the feedback block, so it never moves a group into it.
    let on_page = |g: &Vec<Item>| {
        g.iter()
            .all(|i| i.section.as_deref() == Some(th::PAGE_ANCHOR))
    };
    let placed = th::page_threads_first(
        out,
        on_page,
        |g| g.iter().any(|i| i.what == "thread"),
        |a, b| a[0].domain == b[0].domain && a[0].path == b[0].path,
    );
    feedback.into_iter().chain(placed).flatten().collect()
}

/// What a thread item carries beside its place: the thread's id and, when
/// its opening comment is a conventional comment, that comment's label and
/// whether it blocks. A plain opening comment adds neither key.
fn thread_extra(thread: &th::Thread) -> Value {
    let opening = thread
        .entries
        .first()
        .filter(|entry| entry.kind == th::EntryKind::Comment)
        .and_then(|entry| parse_conventional(&entry.text));
    match opening {
        Some(comment) => json!({
            "thread": thread.id,
            "label": comment.label.as_str(),
            "blocking": comment.is_blocking(),
        }),
        None => json!({ "thread": thread.id }),
    }
}

/// The text of `sections`, each normalized as the hash sees it, empty ones
/// left out: the two sides of the pact's diff.
fn joined_text<'a>(sections: impl Iterator<Item = &'a str>) -> String {
    let mut out = String::new();
    for text in sections.map(r::normalize_section_text) {
        if text.is_empty() {
            continue;
        }
        out.push_str(&text);
        out.push_str("\n\n");
    }
    out
}

/// The domains a queue runs over, and the ones it leaves out and names.
#[derive(Debug, Default)]
struct QueueScope {
    /// The domains whose queue is read.
    domains: Vec<String>,
    /// Left out: their Reflection's state could not be read.
    unreadable: Vec<String>,
    /// Left out: their Reflection waits for engrams to leave its folder.
    pending: Vec<String>,
    /// Left out: their Reflection is being restored from its backup branch.
    restoring: Vec<String>,
}

/// What one detection build finds: the items, the dismissals still in
/// effect, one note per thing it could not check, and the covered folders
/// whose server did not report them.
type Detected = (
    Vec<Item>,
    Vec<crystalline_index::ReflectionDismissal>,
    Vec<String>,
    Vec<covers::CoverGap>,
);

/// Whether a queue item is shown to a caller at all. An unreflected item
/// is about engrams (the folder they sit in and their names), so a caller
/// who may not see engrams is not told of it, not even as a count.
fn shown_to(item: &Item, engrams_visible: bool) -> bool {
    engrams_visible || item.what != "unreflected"
}

/// One item a headless reflect run would work: its key and version, and
/// the page it is on (empty for an item of no page).
pub(super) struct ReflectDue {
    pub(super) key: crystalline_index::DueKey,
    pub(super) page: String,
}

/// How much of each item [`Engine::detect_reflection`] builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Detail {
    /// Every member a queue row shows: diffs, sources.
    Full,
    /// Only what ranks and counts an item; no diff is rendered and no
    /// source view is built, though every source's state is still read (the
    /// nudge counts).
    Count,
    /// Only the update items, as [`Detail::Count`] builds them: no page is
    /// compared with its baseline for feedback and no thread is queued (the
    /// Reflection home's update count).
    Updates,
}

/// What a queue build does with the sources a connected server serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mounts {
    /// The caller does not see them: not the machine owner, or a door that
    /// does not reach the connected servers (MCP over HTTP, a call a
    /// connected machine forwards).
    Hidden,
    /// The caller sees them, but the build asks no server: the counts the
    /// hooks, the session start and the runs read, which never wait on a
    /// server. Such a source of an owner-private page is no item at all,
    /// since nothing is known of it; one of a page that is not
    /// owner-private any more is still too wide.
    Unasked,
    /// The caller sees them and the build asks their servers, once, when
    /// the page's domain may reach them ([`Engine::asks_mounts`]).
    Asked,
}

impl Mounts {
    /// Whether `caller` sees the connected sources at all: the machine
    /// owner through a door that reaches the connected servers.
    fn seen_by(caller: &ReflectionCaller) -> bool {
        caller.reaches_mounts && super::personal::caller_is_owner(&caller.scope)
    }

    /// For a build that asks the servers on `caller`'s behalf.
    fn asked(caller: &ReflectionCaller) -> Mounts {
        if Mounts::seen_by(caller) {
            Mounts::Asked
        } else {
            Mounts::Hidden
        }
    }

    /// For a build that never waits on a server.
    fn unasked(caller: &ReflectionCaller) -> Mounts {
        if Mounts::seen_by(caller) {
            Mounts::Unasked
        } else {
            Mounts::Hidden
        }
    }
}

impl Engine {
    /// The times (seconds since the epoch) every engram in the domains
    /// `scope` may read here last changed, as the index records them for
    /// each base row (a file's modification time, a virtual write's time),
    /// sorted: what a `stale` item's `changed_engrams` counts from. The read
    /// limit of an unattended run hides the domains it may not read. `None`
    /// when a domain the caller may read cannot be counted here, so the
    /// count is unknown, never 0, which would say that nothing changed:
    /// - a domain mounted from a connected server, under any name, or a
    ///   local copy a server replaces: its engrams change on the server
    ///   ([`pages::counted_elsewhere`]; a run under a read limit is never
    ///   routed to a server and reads none of them);
    /// - a file domain with no index row yet: configured, but not walked
    ///   (its folder is missing or unreadable, or the first sync has not
    ///   reached it), so what changed in it is not known.
    ///
    /// With `remote`, what the connected servers answered for the engrams
    /// an owner-private page cites there ([`Engine::asks_mounts`]), the
    /// mounted domains are no longer counted elsewhere: the cited engrams'
    /// change times are added, and a mounted domain the pages do not cite
    /// is not this page's business. A cited domain whose server did not
    /// answer, or cut its answer, makes the count unknown. The local copies
    /// a server hides are its mounts' names, so they go with them.
    async fn engram_change_times(
        &self,
        scope: &Scope,
        remote: Option<&super::personal::RemoteFacts>,
    ) -> Result<Option<Vec<i64>>> {
        let hidden = self.hidden_domains(scope).await?.unwrap_or_default();
        let shadowed = self.shadowed_domains();
        let mounted: Vec<String> = self
            .sources()
            .map(|sources| {
                sources
                    .table()
                    .mounts
                    .iter()
                    .map(|mount| mount.local.clone())
                    .collect()
            })
            .unwrap_or_default();
        let limited = crate::read_limit::current().is_some();
        let mut times = Vec::new();
        match remote {
            Some(remote) => {
                if !remote.truncated.is_empty() {
                    return Ok(None);
                }
                for facts in remote.facts.values() {
                    let Some(facts) = facts else {
                        return Ok(None);
                    };
                    times.extend(facts.values().map(|fact| fact.mtime));
                }
            }
            None => {
                if pages::counted_elsewhere(mounted.iter().chain(&shadowed), &hidden, limited) {
                    return Ok(None);
                }
            }
        }
        let reader = self.reader();
        for name in self.known_domain_names() {
            if hidden.contains(&name) || shadowed.contains(&name) {
                continue;
            }
            let Some(id) = reader.domain_id(&name).await? else {
                // A virtual domain gets its row with its first engram, so
                // without one it holds none; a file domain not yet walked
                // is unknown.
                if matches!(self.read_source(&name), ContentSource::Virtual) {
                    continue;
                }
                return Ok(None);
            };
            for (path, stamp) in reader.file_stamps(id).await? {
                if !r::is_under_reflections(&path) && !path.eq_ignore_ascii_case("MANIFEST.md") {
                    times.push(stamp.mtime);
                }
            }
        }
        times.sort_unstable();
        Ok(Some(times))
    }

    /// The files under `reflections/assets/` (by path inside
    /// `reflections/`) that only `held` pages of `domain` link: they carry
    /// what those pages show, so the backup holds them back with them. A
    /// file a page that goes out links too stays.
    ///
    /// The links are read from `files`, the bytes the backup is about to
    /// push (by repo path, see
    /// [`crystalline_remote::reflections_backup::collect_backup`]), so a
    /// page known only from its file on disk counts; a held page's links in
    /// the index count as well.
    pub(crate) async fn held_assets(
        &self,
        domain: &str,
        held: &[String],
        spec: &crystalline_remote::provider::OriginSpec,
        files: &BTreeMap<String, Vec<u8>>,
    ) -> Result<BTreeSet<String>> {
        if held.is_empty() {
            return Ok(BTreeSet::new());
        }
        let rows = {
            let store = self.store.lock().await;
            let Some(id) = store.domain_id(domain).await? else {
                return Ok(BTreeSet::new());
            };
            store.list_reflections(id).await?
        };
        let mut by_held = BTreeSet::new();
        for row in &rows {
            if held.contains(&row.path) {
                by_held.extend(r::reflection_asset_refs(&row.content, &row.path));
            }
        }
        let mut by_others = BTreeSet::new();
        for (repo_path, bytes) in files {
            let Some(inner) =
                crystalline_remote::reflections_backup::reflection_path(spec, repo_path)
            else {
                continue;
            };
            let r::ReflectionFile::Page(page) = r::classify(inner) else {
                continue;
            };
            let refs = r::reflection_asset_refs(&String::from_utf8_lossy(bytes), &page);
            if held.contains(&page) {
                by_held.extend(refs);
            } else {
                by_others.extend(refs);
            }
        }
        Ok(by_held.difference(&by_others).cloned().collect())
    }

    /// Schedule a backup of every Reflection this instance backs up that has
    /// a page newly citing a domain fewer people may read (or, under
    /// `reflection.backup_sources` `hold_back` or `refuse`, one its
    /// repository's readers may not read): a page its last backup did not
    /// hold back. Answers the domains marked, sorted. A change of either
    /// `reflection.*` setting marks every Reflection on its own
    /// ([`Engine::configure`]), so a page it lets go goes out too.
    ///
    /// Who may read a domain changes in the accounts store (a domain made
    /// private, a member removed, a role lowered), often from another
    /// process, and nothing in the Reflection is marked by it. Without this
    /// look such a page would stay on the backup branch head until the next
    /// change. The daemon's recount runs it every few minutes, and the JSON
    /// API's accounts routes run it after each change.
    pub async fn schedule_too_wide_backups(&self) -> Vec<String> {
        let mut marked = Vec::new();
        let domains: Vec<String> = self.registered_domain_entries().keys().cloned().collect();
        for domain in domains {
            if self.reflection_switch(&domain) == crystalline_core::ReflectionSwitch::Off
                || !self.backs_up_reflection_here(&domain).await
            {
                continue;
            }
            let pages = match self.too_wide_pages(&domain).await {
                Ok(pages) => pages,
                Err(e) => {
                    tracing::debug!(domain = %domain, "too wide pages not read: {e}");
                    continue;
                }
            };
            let held = self.reflection_backup_held_back(&domain);
            if pages.iter().any(|page| !held.contains(page)) {
                self.mark_reflection_dirty(&domain, crate::reflection_backup::BackupCause::Settled);
                marked.push(domain);
            }
        }
        marked.sort();
        marked
    }

    /// The pages of `domain` (by path inside `reflections/`, sorted) the
    /// Reflection backup holds back: each has a section that cites a domain
    /// fewer people may read than `domain` (the pages the queue names with
    /// `source_too_wide`, for every source, seen by whom or not), or, under
    /// `reflection.backup_sources: hold_back`, one the readers of its
    /// repository may not read ([`Reach::Backup`]). A source whose domain
    /// cannot be checked here is not counted, as in the queue.
    pub(crate) async fn too_wide_pages(&self, domain: &str) -> Result<Vec<String>> {
        let (rows, id) = {
            let store = self.store.lock().await;
            let Some(id) = store.domain_id(domain).await? else {
                return Ok(Vec::new());
            };
            (store.list_reflections(id).await?, id)
        };
        let mut check = TooWide::new(self, domain, id).await?;
        let mut out = Vec::new();
        for row in rows {
            if check.text(&row.path, &row.content).await? {
                out.push(row.path);
            }
        }
        out.sort();
        Ok(out)
    }

    /// The pages of `domain` (by path inside `reflections/`, sorted) whose
    /// bytes among `files` (a backup's collected files, by repo path, see
    /// [`crystalline_remote::reflections_backup::collect_backup`]) cite a
    /// domain fewer people may read, or may and cannot be read: bytes that
    /// are not UTF-8, or records [`r::provenance_unreadable`] says so of.
    /// What [`Engine::too_wide_pages`] says of the index, said of what is
    /// about to go out, so a file edited on disk before the index read it is
    /// held back too.
    pub(crate) async fn too_wide_in_files(
        &self,
        domain: &str,
        spec: &crystalline_remote::provider::OriginSpec,
        files: &BTreeMap<String, Vec<u8>>,
    ) -> Result<Vec<String>> {
        let Some(id) = self.store.lock().await.domain_id(domain).await? else {
            return Ok(Vec::new());
        };
        let mut check = TooWide::new(self, domain, id).await?;
        let mut out = Vec::new();
        for (inner, bytes) in reflection_files(spec, files) {
            let r::ReflectionFile::Page(page) = r::classify(inner) else {
                continue;
            };
            let wide = match std::str::from_utf8(bytes) {
                Ok(text) => check.text(&page, text).await?,
                Err(_) => true,
            };
            if wide {
                out.push(page);
            }
        }
        out.sort();
        Ok(out)
    }

    /// The pages of `domain` among `files` (a backup's collected files) that
    /// go to the backup branch only because `reflection.backup_sources` is
    /// `full`: not in `held`, and citing a domain the readers of the page's
    /// repository may not read ([`Engine::leaves_repository`]) that no
    /// person's confirmation of that repository covers. Under `refuse` the
    /// backup would hold each of them back. Empty under any other setting,
    /// so it costs nothing there.
    pub(crate) async fn sent_only_under_full(
        &self,
        domain: &str,
        spec: &crystalline_remote::provider::OriginSpec,
        files: &BTreeMap<String, Vec<u8>>,
        held: &[String],
    ) -> Result<Vec<String>> {
        if self.backup_sources() != crystalline_core::config::BackupSources::Full {
            return Ok(Vec::new());
        }
        let Some(id) = self.store.lock().await.domain_id(domain).await? else {
            return Ok(Vec::new());
        };
        let disclosures = self.reflection_disclosures(id).await?;
        let table = self.name_table_now().await;
        let mut leaves: HashMap<String, bool> = HashMap::new();
        let mut out = Vec::new();
        for (inner, bytes) in reflection_files(spec, files) {
            let r::ReflectionFile::Page(page) = r::classify(inner) else {
                continue;
            };
            if held.contains(&page) {
                continue;
            }
            let Ok(text) = std::str::from_utf8(bytes) else {
                continue;
            };
            let mut wide = false;
            'records: for record in r::read_provenance(text).into_values() {
                for src in &record.sources {
                    // A connected source holds the page back already.
                    if src.server.is_some() {
                        continue;
                    }
                    let Some(name) = src.domain.as_deref() else {
                        continue;
                    };
                    let Some(local) = self.checkable_domain(&table, name) else {
                        continue;
                    };
                    if local == domain {
                        continue;
                    }
                    let leaves_here = match leaves.get(&local) {
                        Some(leaves_here) => *leaves_here,
                        None => {
                            let leaves_here = self.leaves_repository(domain, &local).await?;
                            leaves.insert(local.clone(), leaves_here);
                            leaves_here
                        }
                    };
                    if !leaves_here {
                        continue;
                    }
                    let mut confirmed = false;
                    for disclosure in disclosures.of(&page, name) {
                        if self
                            .backup_still_confirmed(domain, &local, disclosure)
                            .await
                        {
                            confirmed = true;
                            break;
                        }
                    }
                    if !confirmed {
                        wide = true;
                        break 'records;
                    }
                }
            }
            if wide {
                out.push(page);
            }
        }
        out.sort();
        Ok(out)
    }

    /// Every open item of one domain's Reflection, unranked, as `scope`
    /// may see them: a source in a domain it may not open is counted on its
    /// item and never named. `threads` is [`Engine::all_threads`] of the
    /// same domain, read once by a caller that needs the threads too.
    #[allow(clippy::too_many_arguments)]
    async fn detect_reflection(
        &self,
        domain: &str,
        access: &ReflectionAccess,
        detail: Detail,
        threads: &[(String, th::Thread, String)],
        scope: &Scope,
        stale: bool,
        mounts: Mounts,
    ) -> Result<Vec<Item>> {
        Ok(self
            .detect_reflection_noted(domain, access, detail, threads, scope, stale, mounts)
            .await?
            .0)
    }

    /// [`Engine::detect_reflection`], and beside the items one sentence per
    /// connected server that did not report the engrams the pages cite.
    #[allow(clippy::too_many_arguments)]
    async fn detect_reflection_noted(
        &self,
        domain: &str,
        access: &ReflectionAccess,
        detail: Detail,
        threads: &[(String, th::Thread, String)],
        scope: &Scope,
        stale: bool,
        mounts: Mounts,
    ) -> Result<(Vec<Item>, Vec<String>)> {
        let found = self
            .detect_reflection_with_dismissed(domain, access, detail, threads, scope, stale, mounts)
            .await?;
        Ok((found.0, found.2))
    }

    /// The current version of the `unreflected` item of `folder` in
    /// `domain`'s queue, or `None` when the queue holds none for it (no
    /// engram there is left uncited, or the folder is dismissed with the
    /// version it has now). What a dismiss checks the version it was sent
    /// against. A covered folder of a mounted domain (`<mount>/<folder>`)
    /// is known only from its server, so that one build asks it.
    pub(super) async fn unreflected_version(
        &self,
        domain: &str,
        access: &ReflectionAccess,
        threads: &[(String, th::Thread, String)],
        caller: &ReflectionCaller,
        folder: &str,
    ) -> Result<Option<String>> {
        let mounted_folder = folder
            .split_once('/')
            .is_some_and(|(name, _)| self.mounted_key(name).is_some());
        let mounts = if mounted_folder {
            Mounts::asked(caller)
        } else {
            Mounts::unasked(caller)
        };
        let (items, _, _, gaps) = self
            .detect_reflection_with_dismissed(
                domain,
                access,
                Detail::Updates,
                threads,
                &caller.scope,
                false,
                mounts,
            )
            .await?;
        // A covered folder whose server did not report it cannot be
        // checked: say why, rather than that it has no item.
        if let Some(gap) = gaps.iter().find(|gap| gap.holds(folder)) {
            return Err(EngineError::Refused(gap.dismiss_refusal(folder)));
        }
        Ok(items
            .into_iter()
            .find(|i| {
                i.what == "unreflected"
                    && i.extra.get("folder").and_then(Value::as_str) == Some(folder)
            })
            .map(|i| i.basis))
    }

    /// [`Engine::detect_reflection`], and beside the items the dismissals
    /// of the domain still in effect (each folder whose `unreflected` item
    /// was left out because its set of engrams is the one dismissed) and
    /// one sentence per connected server that did not report the engrams
    /// the pages cite there.
    #[allow(clippy::too_many_arguments)]
    async fn detect_reflection_with_dismissed(
        &self,
        domain: &str,
        access: &ReflectionAccess,
        detail: Detail,
        threads: &[(String, th::Thread, String)],
        scope: &Scope,
        stale: bool,
        mounts: Mounts,
    ) -> Result<Detected> {
        let now = time::now();
        let full = detail == Detail::Full;
        let feedback = detail != Detail::Updates;
        let (rows, host_move, dismissals) = {
            let reader = self.reader();
            (
                reader.list_reflections(access.domain_id).await?,
                reader.host_move(access.domain_id).await?,
                reader.reflection_dismissals(access.domain_id).await?,
            )
        };
        let mut dismissed = Vec::new();
        // The domain's own engrams are scanned once (the unreflected items
        // need all of them); every other domain a source names is read one
        // seek per cited permalink, for every page at once.
        let provenances: Vec<r::Provenance> = rows
            .iter()
            .map(|row| r::read_provenance(&row.content))
            .collect();
        // The pages as a whole: settings, owners, retired ones, chains.
        let texts: BTreeMap<&str, &str> = rows
            .iter()
            .map(|row| (row.path.as_str(), row.content.as_str()))
            .collect();
        let view = pages::PageView::read(&texts.iter().map(|(p, t)| (*p, *t)).collect::<Vec<_>>());
        let mut ages: BTreeMap<&str, i64> = BTreeMap::new();
        let mut pact_changes: BTreeMap<String, pages::PactChange> = BTreeMap::new();
        let mut unsettled: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let foreign: Vec<&r::SourceRef> = provenances
            .iter()
            .flat_map(|prov| prov.values())
            .flat_map(|record| record.sources.iter())
            .filter(|src| src.domain.is_some())
            .collect();
        let sight = if foreign.is_empty() {
            None
        } else {
            Some(self.source_sight(scope, mounts != Mounts::Hidden).await?)
        };
        let sees = |src: &r::SourceRef| sight.as_ref().is_none_or(|sight| sight.sees(src));
        // The mounted domain each source is read as: a connected source's,
        // or the mount a source written while its domain was local is read
        // through now ([`Engine::source_mount`]).
        let table = if foreign.is_empty() {
            None
        } else {
            Some(self.name_table_now().await)
        };
        let mount_of = |src: &r::SourceRef| {
            table
                .as_ref()
                .and_then(|table| self.source_mount(table, src))
        };
        // The connected sources: their servers are asked once for every
        // page of the domain, and only while the domain is owner-private
        // and the caller the owner through a door that reaches them. Once
        // the domain is no longer owner-private, they are too wide for its
        // pages and no server is asked.
        let mounted: Vec<&r::SourceRef> = if mounts == Mounts::Hidden {
            Vec::new()
        } else {
            // A run's build asks only the mounted domains its limit admits;
            // the others it does not see at all.
            foreign
                .iter()
                .copied()
                .filter(|src| mount_of(src).is_some() && sees(src))
                .collect()
        };
        // The pact's `## Covers`: read only on an owner-private domain.
        let cover_globs = rows
            .iter()
            .find(|row| row.path == r::PACT_FILE)
            .map(|row| r::covers_globs(&row.content))
            .unwrap_or_default();
        let owner_private =
            (mounted.is_empty() && cover_globs.is_empty()) || self.owner_private(domain).await?;
        let cover_plan = if owner_private {
            self.cover_plan(
                domain,
                &cover_globs,
                scope,
                mounts == Mounts::Asked,
                mounts != Mounts::Hidden,
            )
            .await?
        } else {
            covers::CoverPlan::default()
        };
        // A stale count needs the answer even when no page cites a server,
        // so that the mounted domains no page cites are not counted elsewhere.
        let counts_stale = stale && full;
        let remote = if mounts == Mounts::Asked
            && owner_private
            && (!mounted.is_empty() || counts_stale || !cover_plan.mounted.is_empty())
            && self.asks_mounts(domain, scope, true).await?
        {
            Some(
                self.cited_and_covered_remote_facts(mounted.iter().copied(), cover_plan.folders())
                    .await,
            )
        } else {
            None
        };
        // A cut answer for a domain asked for folders alone is the
        // covered folders' to tell.
        let cites: HashSet<super::personal::MountedKey> =
            mounted.iter().filter_map(|src| mount_of(src)).collect();
        let mut notes = remote
            .as_ref()
            .map(|remote| super::personal::reflection_notes_citing(remote, |k| cites.contains(k)))
            .unwrap_or_default();
        // A connected source nothing was asked about: no item tells of it.
        let unasked = |src: &r::SourceRef| {
            mount_of(src).is_some() && owner_private && mounts == Mounts::Unasked
        };
        let own = self.engram_facts(access.domain_id, domain).await?;
        let mut facts = self
            .source_facts(
                domain,
                access.domain_id,
                Some(own),
                foreign.iter().copied(),
                remote.as_ref(),
            )
            .await?;
        // Why the servers were not asked about the sources the pages cite
        // there, when they were not.
        if remote.is_none() && foreign.iter().any(|src| mount_of(src).is_some()) {
            let why = self
                .why_mounts_not_asked(domain, scope, mounts != Mounts::Hidden)
                .await?
                .unwrap_or_else(|| "this read does not ask connected servers".to_string());
            facts.not_asked_because(&why);
        }
        let open_thread = |id: &str| {
            threads
                .iter()
                .any(|(_, t, _)| t.id == id && t.status == ThreadStatus::Open)
        };
        let pact_globs = rows
            .iter()
            .find(|row| row.path == r::PACT_FILE)
            .map(|row| r::structure_globs(&row.content))
            .unwrap_or_default();
        // Compiled once for every page of the domain.
        let structure = Structure::new(&pact_globs);
        // Globs that fit no page at all most likely are not meant as globs:
        // every off-structure item then says how the bullets are read.
        let no_glob_fits = !pact_globs.is_empty()
            && !rows
                .iter()
                .any(|row| !r::is_pact_file(&row.path) && structure.fits(&row.path));
        let mut cited: HashSet<String> = HashSet::new();
        let mut gaps: Vec<covers::CoverGap> = Vec::new();
        // The covered engrams of other domains the pages cite.
        let mut cover_cited = covers::CoverCited::default();
        let names = if cover_plan.local.is_empty() {
            None
        } else {
            Some(self.name_table_now().await)
        };
        // Whether this domain's pages may cite each other domain, asked
        // once per domain for the whole scan.
        let mut covers: HashMap<String, bool> = HashMap::new();
        let disclosures = self.reflection_disclosures(access.domain_id).await?;
        let mut items = Vec::new();
        for (row, prov) in rows.iter().zip(&provenances) {
            // The baseline is read for feedback alone, and the pact's is
            // always read: a changed pact is an update.
            let baseline = if feedback || r::is_pact_file(&row.path) {
                std::fs::read_to_string(access.abs(&r::baseline_path(&row.path))).ok()
            } else {
                None
            };
            // While a host move is unresolved, a page whose baseline is not on
            // this disk is one the previous host reflected: without the
            // baseline every section would read as a person's change, so the
            // move's one item stands in for that feedback.
            let no_feedback = baseline.is_none() && host_move.is_some();
            // Without a baseline file (a restore from the backup branch,
            // which does not carry them) the page stands for its baseline.
            let baseline = super::reflection::baseline_or_seed(baseline, Some(&row.content));
            let row_age = secs_since_rfc3339(Some(&row.modified), now).unwrap_or(0);
            ages.insert(row.path.as_str(), row_age);
            if row.path == r::PACT_FILE {
                let changes = if no_feedback {
                    Vec::new()
                } else {
                    r::feedback_changes(&row.content, &baseline)
                };
                if !changes.is_empty() {
                    let extra = if full {
                        let sections = r::split_sections(&row.content);
                        let current = joined_text(sections.iter().map(|s| s.text.as_str()));
                        let reflected_entries = r::parse_baseline(&baseline);
                        let reflected =
                            joined_text(reflected_entries.iter().map(|(_, t)| t.as_str()));
                        // The ids a settle names; a heading typed without
                        // an id gets one on the next write through Crystalline.
                        let ids: Vec<&str> =
                            changes.iter().filter_map(|c| c.id.as_deref()).collect();
                        json!({
                            "diff": diffy::create_patch(&reflected, &current).to_string(),
                            "sections": ids,
                        })
                    } else {
                        Value::Null
                    };
                    items.push(Item {
                        kind: "update",
                        what: "pact_changed",
                        domain: domain.to_string(),
                        path: row.path.clone(),
                        section: None,
                        heading: String::new(),
                        age_secs: row_age,
                        extra,
                        basis: item_basis([row.content.as_str()]),
                    });
                }
                continue;
            }
            // A page pact is no page: no page item (feedback, sources,
            // off_structure) is raised for it. A person's change to it is
            // raised on the pages that follow it (`page_pact_changed`).
            if r::is_pact_file(&row.path) {
                if !no_feedback {
                    let changes = r::feedback_changes(&row.content, &baseline);
                    if !changes.is_empty() {
                        let reflected_entries = r::parse_baseline(&baseline);
                        let reflected =
                            joined_text(reflected_entries.iter().map(|(_, t)| t.as_str()));
                        let sections = r::split_sections(&row.content);
                        let current = joined_text(sections.iter().map(|s| s.text.as_str()));
                        let diff = if full {
                            diffy::create_patch(&reflected, &current).to_string()
                        } else {
                            String::new()
                        };
                        pact_changes.insert(
                            row.path.clone(),
                            pages::PactChange {
                                diff,
                                text: row.content.clone(),
                                age_secs: row_age,
                            },
                        );
                    }
                }
                continue;
            }
            // A retired page is never reconciled: it covers no engram and
            // gets no item about its sources, its structure or its files.
            // It stays inside the too-wide check (and the backup hold-back),
            // and a person's change and threads stay theirs.
            let retired = view.retired.contains(&row.path);
            let changes = if no_feedback || !feedback {
                Vec::new()
            } else {
                r::feedback_changes(&row.content, &baseline)
            };
            let ids: Vec<String> = changes.iter().filter_map(|c| c.id.clone()).collect();
            if !ids.is_empty() {
                unsettled.insert(row.path.clone(), ids);
            }
            for change in changes {
                let record = change.id.as_deref().and_then(|id| prov.get(id));
                if record
                    .and_then(|rec| rec.answered_by.as_deref())
                    .is_some_and(open_thread)
                {
                    continue;
                }
                let age = secs_since_rfc3339(record.and_then(|rec| rec.changed_at.as_deref()), now)
                    .unwrap_or(row_age);
                let extra = if full {
                    let all = record.map(|rec| rec.sources.as_slice()).unwrap_or_default();
                    let sources: Vec<Value> = all
                        .iter()
                        .filter(|s| sees(s))
                        .map(|s| source_view(s, &facts))
                        .collect();
                    let mut extra = json!({
                        "changed_by": record.map(|rec| rec.changed_by.clone()).unwrap_or_default(),
                        "diff": diffy::create_patch(
                            &r::normalize_section_text(&change.before),
                            &r::normalize_section_text(&change.after),
                        )
                        .to_string(),
                        "sources": sources,
                    });
                    let hidden = all.iter().filter(|s| !sees(s)).count();
                    if hidden > 0 {
                        extra["hidden_sources"] = json!(hidden);
                        extra["note"] = json!(HIDDEN_SOURCE_NOTE);
                    }
                    extra
                } else {
                    Value::Null
                };
                items.push(Item {
                    kind: "feedback",
                    what: change.kind.as_str(),
                    domain: domain.to_string(),
                    path: row.path.clone(),
                    section: change.id.clone(),
                    heading: change.heading.clone(),
                    age_secs: age,
                    extra,
                    basis: item_basis([
                        r::normalize_section_text(&change.before).as_str(),
                        r::normalize_section_text(&change.after).as_str(),
                    ]),
                });
            }
            // The sources of domains that cannot be checked here, by
            // domain: the count and the sections that cite them.
            let mut unavailable: BTreeMap<
                (&str, &'static str),
                (usize, Vec<String>, super::sources::Unavailable),
            > = BTreeMap::new();
            for section in r::split_sections(&row.content) {
                let Some(id) = section.id.as_deref() else {
                    continue;
                };
                let Some(record) = prov.get(id) else {
                    continue;
                };
                // Per `what`: the oldest age, the sources shown, how many the
                // caller may not see, and every source's engram with its
                // checksum now, the item's version basis.
                type ByWhat = (i64, Vec<Value>, usize, Vec<String>);
                let mut by_what: BTreeMap<&'static str, ByWhat> = BTreeMap::new();
                let stamp = |src: &r::SourceRef| {
                    format!(
                        "{}{}:{}:{}",
                        src.server
                            .as_deref()
                            .map(|server| format!("{server}|"))
                            .unwrap_or_default(),
                        src.domain.as_deref().unwrap_or_default(),
                        src.engram,
                        facts
                            .fact(src)
                            .map(|f| f.checksum.as_str())
                            .unwrap_or_default()
                    )
                };
                for src in &record.sources {
                    if retired {
                        continue;
                    }
                    // Unreflected stays per domain: citing another domain's
                    // engram covers nothing of this one.
                    if src.domain.is_none() {
                        cited.insert(src.engram.clone());
                    }
                    if let Some(stored) = src.domain.as_deref() {
                        match mount_of(src) {
                            Some(key) => {
                                cover_cited.mounted.insert((key, src.engram.clone()));
                            }
                            None if src.server.is_some() => {}
                            None => {
                                if let Some(local) =
                                    names.as_ref().and_then(|names| names.resolve(stored))
                                {
                                    cover_cited
                                        .local
                                        .insert((local.to_string(), src.engram.clone()));
                                }
                            }
                        }
                    }
                    // A connected source of a page that is not
                    // owner-private any more is too wide (below), and one
                    // nothing was asked about tells nothing.
                    if (src.server.is_some() && !owner_private) || unasked(src) {
                        continue;
                    }
                    // The read and the queue decide a source's state in one place.
                    let state = source_state(src, &facts).0;
                    // A source the caller may not see tells nothing of
                    // itself: whatever its state, and whether its domain is
                    // registered here or not, it counts as one changed
                    // source, aged by the page, never by its engram. A
                    // connected source the caller does not see (or one from
                    // before its domain was connected) is never asked
                    // about, so nothing is known of it to count.
                    if !sees(src) {
                        if mount_of(src).is_some() {
                            continue;
                        }
                        if state != "current" {
                            let entry = by_what.entry("source_changed").or_insert((
                                0,
                                Vec::new(),
                                0,
                                Vec::new(),
                            ));
                            entry.0 = entry.0.max(row_age);
                            entry.2 += 1;
                            entry.3.push(stamp(src));
                        }
                        continue;
                    }
                    let engram_age = || {
                        facts
                            .fact(src)
                            .map_or(row_age, |f| secs_since_epoch(f.mtime, now))
                    };
                    let (what, age) = match state {
                        "missing" => ("source_missing", row_age),
                        "retired" => ("source_retired", engram_age()),
                        "changed" => ("source_changed", engram_age()),
                        "unavailable" => {
                            // By the name the read view shows (the local
                            // one), the stored name when nothing resolves.
                            if let Some(domain) = facts.shown_domain(src).or(src.domain.as_deref())
                                && let Some(why) = facts.unavailable_why(src)
                            {
                                let entry = unavailable
                                    .entry((domain, why.code()))
                                    .or_insert_with(|| (0, Vec::new(), why));
                                entry.0 += 1;
                                if !entry.1.iter().any(|s| s == id) {
                                    entry.1.push(id.to_string());
                                }
                            }
                            continue;
                        }
                        _ => continue,
                    };
                    let entry = by_what
                        .entry(what)
                        .or_insert((0, Vec::new(), 0, Vec::new()));
                    entry.0 = entry.0.max(age);
                    entry.3.push(stamp(src));
                    if full {
                        entry.1.push(source_view(src, &facts));
                    }
                }
                // Sources in a domain fewer people may read than this one
                // (`readers_cover`): written before the rule, edited on disk,
                // pulled in, or left behind when that domain's readers
                // narrowed or this one's widened. Nothing refuses a file, so
                // the queue names the section until a curator takes the
                // source and the text drawn from it out; deleting text is a
                // person's decision, so the page keeps serving meanwhile.
                // One item per section, whatever the number of sources.
                // Only a caller who may open the source's domain is told:
                // for anyone else the item would set a hidden source in a
                // domain registered here apart from one in a name nothing
                // resolves, and a hidden source tells nothing of itself.
                let mut wide_shown: Vec<Value> = Vec::new();
                let mut wide_stamps: Vec<String> = Vec::new();
                let mut wide_domains: Vec<String> = Vec::new();
                for src in record.sources.iter().filter(|src| sees(src)) {
                    // A connected source is for an owner-private page
                    // alone: on any other page it is too wide, whoever may
                    // read the page, and no person can share it on purpose.
                    if src.server.is_some() {
                        if !owner_private {
                            wide_stamps.push(stamp(src));
                            if full {
                                wide_shown.push(source_view(src, &facts));
                            }
                        }
                        continue;
                    }
                    let Some(local) = facts.checked_domain(src) else {
                        continue;
                    };
                    let covered = match covers.get(local) {
                        Some(covered) => *covered,
                        None => {
                            let covered = self.readers_cover(domain, local).await?;
                            covers.insert(local.to_string(), covered);
                            covered
                        }
                    };
                    if covered {
                        continue;
                    }
                    // Shared on purpose by a person, for the page's readers
                    // and repository as they still are.
                    if let Some(stored) = src.domain.as_deref()
                        && self
                            .source_covered_on_page(domain, &row.path, local, stored, &disclosures)
                            .await?
                    {
                        continue;
                    }
                    if !wide_domains.iter().any(|d| d == local) {
                        wide_domains.push(local.to_string());
                    }
                    wide_stamps.push(format!(
                        "{}:{}",
                        src.domain.as_deref().unwrap_or_default(),
                        src.engram
                    ));
                    if full {
                        wide_shown.push(source_view(src, &facts));
                    }
                }
                if !wide_stamps.is_empty() {
                    wide_stamps.sort();
                    wide_domains.sort();
                    // What a person is asked to share it on purpose (Fluid's
                    // Review asks it), and the basis their yes carries back;
                    // it names only domains this caller may open. A section
                    // too wide only through connected sources asks nothing:
                    // those cannot be shared on purpose.
                    let (question, basis) = if wide_domains.is_empty() {
                        (Value::Null, Value::Null)
                    } else {
                        let ask = self
                            .disclosure_ask_for(
                                domain,
                                &row.path,
                                &wide_domains,
                                std::slice::from_ref(&section.text),
                            )
                            .await?;
                        (json!(ask.question), json!(ask.basis))
                    };
                    let extra = json!({
                        "sources": wide_shown,
                        "note": TOO_WIDE_NOTE,
                        "question": question,
                        "basis": basis,
                    });
                    items.push(Item {
                        kind: "update",
                        what: "source_too_wide",
                        domain: domain.to_string(),
                        path: row.path.clone(),
                        section: Some(id.to_string()),
                        heading: section.heading.clone(),
                        age_secs: row_age,
                        extra,
                        basis: item_basis(wide_stamps.iter().map(String::as_str)),
                    });
                }
                for (what, (age, sources, hidden, mut stamps)) in by_what {
                    stamps.sort();
                    let mut extra = json!({ "sources": sources });
                    if hidden > 0 {
                        extra["hidden_sources"] = json!(hidden);
                        extra["note"] = json!(HIDDEN_SOURCE_NOTE);
                    }
                    items.push(Item {
                        kind: "update",
                        what,
                        domain: domain.to_string(),
                        path: row.path.clone(),
                        section: Some(id.to_string()),
                        heading: section.heading.clone(),
                        age_secs: age,
                        extra,
                        basis: item_basis(stamps.iter().map(String::as_str)),
                    });
                }
            }
            // One item per page and domain that cannot be checked here, so
            // no agent drops a source because a domain is offline. Those in
            // a domain the caller may not open are on the section's changed
            // item above, as any other source it may not see.
            for ((source_domain, code), (count, sections, why)) in unavailable {
                let basis = item_basis(
                    [source_domain, &count.to_string()]
                        .into_iter()
                        .chain(sections.iter().map(String::as_str)),
                );
                items.push(Item {
                    kind: "update",
                    what: "source_unavailable",
                    domain: domain.to_string(),
                    path: row.path.clone(),
                    section: None,
                    heading: String::new(),
                    age_secs: row_age,
                    extra: json!({
                        "source_domain": source_domain,
                        "count": count,
                        "sections": sections,
                        "reason": code,
                        "note": unavailable_note(source_domain, &why),
                    }),
                    basis,
                });
            }
            // An owned page has its place from its owner, and a retired
            // page is out of the way (design 2.3).
            if !retired && !view.is_owned(&row.path) && !structure.fits(&row.path) {
                items.push(Item {
                    kind: "update",
                    what: "off_structure",
                    domain: domain.to_string(),
                    path: row.path.clone(),
                    section: None,
                    heading: String::new(),
                    age_secs: row_age,
                    extra: if no_glob_fits {
                        json!({ "structure": pact_globs, "hint": STRUCTURE_HINT })
                    } else {
                        json!({ "structure": pact_globs })
                    },
                    basis: item_basis(pact_globs.iter().map(String::as_str)),
                });
            }
        }
        // A Reflection's files: a reference to a file that is not
        // there, an engram attachment embedded outside Crystalline (a plain
        // editor, a room), and a file no page links. Reflections and
        // PACT.md are the pages that count; threads and the baseline never do.
        let assets = self.asset_list_in(AssetHome::Reflection, domain).await?;
        let mut referenced: HashSet<String> = HashSet::new();
        for row in &rows {
            let row_age = secs_since_rfc3339(Some(&row.modified), now).unwrap_or(0);
            // A retired page's files still count as linked; it is asked to
            // fix none of them.
            let retired = view.retired.contains(&row.path);
            for section in r::split_sections(&row.content) {
                let mut missing: Vec<String> = Vec::new();
                for asset in r::reflection_asset_refs(&section.text, &row.path) {
                    // The disk, not the row: a file the walker has not indexed
                    // yet is there, and a row whose bytes are not on this disk
                    // (kept through a host move, or deleted while nothing
                    // watched) is a broken image here (R26).
                    if !reflection_abs(&access.root, &asset).is_file() {
                        missing.push(asset.clone());
                    }
                    referenced.insert(asset);
                }
                let embedded = r::engram_attachment_embeds(&section.text, &row.path);
                if retired {
                    continue;
                }
                for (what, key, list) in [
                    ("asset_missing", "assets", missing),
                    ("engram_attachment", "targets", embedded),
                ] {
                    if list.is_empty() {
                        continue;
                    }
                    let basis = item_basis(list.iter().map(String::as_str));
                    let mut extra = serde_json::Map::new();
                    extra.insert(key.to_string(), json!(list));
                    items.push(Item {
                        kind: "update",
                        what,
                        domain: domain.to_string(),
                        path: row.path.clone(),
                        section: section.id.clone(),
                        heading: section.heading.clone(),
                        age_secs: row_age,
                        extra: Value::Object(extra),
                        basis,
                    });
                }
            }
        }
        for asset in &assets {
            // A file the previous host's disk keeps is the move's to report;
            // nobody is asked to link or remove what is not here.
            if referenced.contains(&asset.path)
                || (host_move.is_some() && !reflection_abs(&access.root, &asset.path).is_file())
            {
                continue;
            }
            items.push(Item {
                kind: "update",
                what: "asset_unreferenced",
                domain: domain.to_string(),
                path: String::new(),
                section: None,
                heading: String::new(),
                age_secs: secs_since_rfc3339(Some(&asset.modified), now).unwrap_or(0),
                extra: json!({ "asset": asset.path }),
                basis: item_basis([asset.path.as_str()]),
            });
        }
        // An unresolved host move with rows this disk lacks: one item for
        // the domain, counts only (Task 50).
        if let Some(host_move) = host_move
            .as_ref()
            .filter(|m| m.walked && m.only_elsewhere.total() > 0)
        {
            items.push(Item {
                kind: "update",
                what: "host_moved",
                domain: domain.to_string(),
                path: String::new(),
                section: None,
                heading: String::new(),
                age_secs: secs_since_rfc3339(Some(&host_move.at), now).unwrap_or(0),
                extra: json!({ "only_elsewhere": host_move.only_elsewhere }),
                basis: item_basis([host_move.at.as_str()]),
            });
        }
        // Rule A (Jordi 2026-11-23): an engram a worked page with a freshness
        // (or an owned page) cited and dropped stays covered while its
        // checksum is the one the page cited.
        for kept in self.reader().reflection_covered(access.domain_id).await? {
            if view.worked(&kept.path)
                && facts
                    .own
                    .get(&kept.permalink)
                    .is_some_and(|fact| fact.checksum == kept.checksum)
            {
                cited.insert(kept.permalink);
            }
        }
        let states = self.reflection_reconciles(domain).await?;
        let hashes = r::pact_hashes(texts.iter().map(|(p, t)| (*p, *t)));
        let inputs = pages::PageInputs {
            domain,
            texts: &texts,
            ages: &ages,
            states: &states,
            hashes: &hashes,
            pact_changes: &pact_changes,
            unsettled: &unsettled,
            full,
        };
        items.extend(pages::page_items(&view, &inputs));
        if stale {
            // The automation clock, as the status and the trigger read it.
            let now = self.automation_clock().stamp().unix_seconds();
            let mut found: Vec<(Item, i64)> = view
                .pages
                .keys()
                .filter_map(|path| pages::stale_item(&view, &inputs, path, now))
                .collect();
            if !found.is_empty() {
                let changed = if full {
                    Some(self.engram_change_times(scope, remote.as_ref()).await?)
                } else {
                    None
                };
                for (item, since) in &mut found {
                    if let Some(changed) = &changed {
                        item.extra["changed_engrams"] = match changed {
                            Some(times) => {
                                let unchanged = times.partition_point(|mtime| mtime <= since);
                                json!(times.len() - unchanged)
                            }
                            None => Value::Null,
                        };
                    }
                    // The page's own source changes are part of its
                    // reconcile: they fold into its stale item.
                    let mut folded = Vec::new();
                    items.retain(|other| {
                        if other.what == "source_changed" && other.path == item.path {
                            folded.push(json!({
                                "section": other.section,
                                "heading": other.heading,
                                "sources": other.extra.get("sources").cloned().unwrap_or_default(),
                            }));
                            false
                        } else {
                            true
                        }
                    });
                    if !folded.is_empty() {
                        item.extra["source_changed"] = json!(folded);
                    }
                }
                items.extend(found.into_iter().map(|(item, _)| item));
            }
        }
        let mut loose: BTreeMap<String, Vec<&EngramFact>> = BTreeMap::new();
        for fact in facts.own.values() {
            if cited.contains(&fact.permalink)
                || fact.permalink == "manifest"
                || crystalline_index::is_retired_status(&fact.status.to_lowercase())
            {
                continue;
            }
            let folder = fact
                .permalink
                .split_once('/')
                .map(|(f, _)| f)
                .unwrap_or("")
                .to_string();
            loose.entry(folder).or_default().push(fact);
        }
        for (folder, mut engrams) in loose {
            engrams.sort_by(|a, b| a.permalink.cmp(&b.permalink));
            let oldest = engrams
                .iter()
                .map(|f| secs_since_epoch(f.mtime, now))
                .max()
                .unwrap_or(0);
            // The version is the folder's set of engrams: an engram added,
            // removed or cited by a page moves it, an edit does not.
            let basis = item_basis(engrams.iter().map(|f| f.permalink.as_str()));
            // An agent judged that this set needs no page: the item stays
            // out until the set changes.
            if let Some(dismissal) = dismissals
                .iter()
                .find(|d| d.folder == folder && d.version == basis)
            {
                dismissed.push(dismissal.clone());
                continue;
            }
            items.push(Item {
                kind: "update",
                what: "unreflected",
                domain: domain.to_string(),
                path: String::new(),
                section: None,
                heading: String::new(),
                age_secs: oldest,
                extra: json!({
                    "folder": folder,
                    "count": engrams.len(),
                    "engrams": engrams.iter().take(10).map(|f| f.permalink.clone()).collect::<Vec<_>>(),
                    "version": basis,
                }),
                basis,
            });
        }
        items.extend(
            self.cover_items(
                domain,
                &cover_plan,
                remote.as_ref(),
                &cover_cited,
                &dismissals,
                &mut dismissed,
                &mut notes,
                &mut gaps,
                now,
            )
            .await?,
        );
        for (path, thread, text) in threads.iter().filter(|_| feedback) {
            if thread.status != ThreadStatus::Open || th::waiting_on(thread) != Waiting::Agent {
                continue;
            }
            // The anchor names its section by id or, on a heading that had
            // none when the thread was opened, by heading: either way the
            // item names the section as it stands now, so it joins that
            // section's group. A section that is gone keeps the anchor's own
            // form.
            // A thread on the whole page names no section: it keeps `_page`
            // and has no heading, and is never looked up (a heading that
            // reads `_page` is no match for it).
            let sections = r::split_sections(text);
            let (section, heading) = match (
                (!thread.anchor.section.is_page())
                    .then(|| r::find_section(&sections, thread.anchor.section.key()))
                    .flatten(),
                &thread.anchor.section,
            ) {
                (Some(found), _) => (found.id.clone(), found.heading.clone()),
                (None, SectionRef::Id(id)) => (Some(id.clone()), String::new()),
                (None, SectionRef::Heading(heading)) => (None, heading.clone()),
            };
            items.push(Item {
                kind: "review",
                what: "thread",
                domain: domain.to_string(),
                path: path.clone(),
                section,
                heading,
                age_secs: secs_since_rfc3339(Some(thread.last_at()), now).unwrap_or(0),
                extra: thread_extra(thread),
                basis: thread_basis(thread),
            });
        }
        Ok((items, dismissed, notes, gaps))
    }

    fn page_json(
        items: &[Item],
        kinds: &[String],
        limit: Option<usize>,
        page: Option<usize>,
        engrams_visible: bool,
    ) -> Value {
        let filtered: Vec<&Item> = items
            .iter()
            .filter(|i| kinds.is_empty() || kinds.iter().any(|k| k == i.kind))
            .filter(|i| shown_to(i, engrams_visible))
            .collect();
        let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
        let page = page.unwrap_or(1).max(1);
        let offset = (page - 1).saturating_mul(limit);
        let count = |k: &str| filtered.iter().filter(|i| i.kind == k).count();
        // Each pact text a stale item on this page names, once per answer.
        let mut pacts: BTreeMap<String, serde_json::Map<String, Value>> = BTreeMap::new();
        let queue: Vec<Value> = filtered
            .iter()
            .enumerate()
            .skip(offset)
            .take(limit)
            .map(|(n, i)| {
                let mut row = json!({
                    "n": n + 1,
                    "kind": i.kind,
                    "what": i.what,
                    "domain": i.domain,
                    "path": i.path,
                    "section": i.section,
                    "heading": i.heading,
                    "age_secs": i.age_secs,
                });
                if let (Value::Object(target), Value::Object(extra)) = (&mut row, i.extra.clone()) {
                    for (k, v) in extra {
                        if k == pages::PACT_TEXTS {
                            if let Value::Object(texts) = v {
                                pacts.entry(i.domain.clone()).or_default().extend(texts);
                            }
                            continue;
                        }
                        target.insert(k, v);
                    }
                }
                if !engrams_visible {
                    let obj = row.as_object_mut().expect("an object");
                    obj.remove("sources");
                    obj.remove("engrams");
                    obj.remove("folder");
                    // The engram file paths a page links.
                    obj.remove("targets");
                    // What an item says of sources in other domains.
                    obj.remove("source_domain");
                    obj.remove("hidden_sources");
                    obj.remove("note");
                    obj.remove("sections");
                    // How many engrams changed, and the sources a stale
                    // item took in from its page.
                    obj.remove("changed_engrams");
                    obj.remove("source_changed");
                }
                row
            })
            .collect();
        let mut answer = json!({
            "total": filtered.len(),
            "page": page,
            "limit": limit,
            "count": queue.len(),
            "kinds": { "feedback": count("feedback"), "update": count("update"), "review": count("review") },
            "queue": queue,
            "guidance": REFLECT_GUIDANCE,
        });
        if !pacts.is_empty() {
            answer["pacts"] = json!(pacts);
        }
        answer
    }

    /// The domains a queue or a count runs over: the named ones (each once,
    /// in the order first named), or every registered domain whose
    /// Reflection is in effect here. Beside them, the domains of an unnamed
    /// scope whose state could not be read: they are left out, not a
    /// failure of the whole scope, and those whose Reflection is pending.
    /// `lenient` screens the named ones the way the unnamed scope screens
    /// every domain (see `ReflectParams::skip_unavailable`).
    async fn reflect_scope(&self, named: &[String], lenient: bool) -> Result<QueueScope> {
        let mut once: Vec<String> = Vec::new();
        for name in named {
            if !once.contains(name) {
                once.push(name.clone());
            }
        }
        if !named.is_empty() && !lenient {
            return Ok(QueueScope {
                domains: once,
                ..QueueScope::default()
            });
        }
        let names = if named.is_empty() {
            let mut names = self.known_domain_names();
            names.sort();
            names.dedup();
            names
        } else {
            // A name nobody registered is left out like any other domain
            // the queue cannot work, never reported as unreadable.
            let known = self.known_domain_names();
            once.into_iter().filter(|n| known.contains(n)).collect()
        };
        // An unnamed queue leaves out a read-only domain (like evolve) and a
        // local copy a connected server replaces (decision D19).
        let shadowed = self.shadowed_domains();
        let mut out = Vec::new();
        let mut unreadable = Vec::new();
        let mut pending = Vec::new();
        let mut restoring = Vec::new();
        for name in names {
            if shadowed.contains(&name) || self.writes_refused(&name).await {
                continue;
            }
            match self.reflection_state(&name).await {
                Ok(ReflectionState::On { .. }) => out.push(name),
                Ok(ReflectionState::Pending { .. }) => pending.push(name),
                // Its home is here, but no work runs on it until its
                // restore from the backup branch has finished.
                Ok(ReflectionState::Restoring) => restoring.push(name),
                // Not served here: another instance's queue, or nobody's yet.
                Ok(
                    ReflectionState::Off
                    | ReflectionState::Homeless
                    | ReflectionState::Elsewhere { .. }
                    | ReflectionState::HostedElsewhere { .. },
                ) => {}
                Err(e) => {
                    tracing::warn!(
                        "reflect: the Reflection state of '{name}' could not be read: {e}"
                    );
                    unreadable.push(name);
                }
            }
        }
        Ok(QueueScope {
            domains: out,
            unreadable,
            pending,
            restoring,
        })
    }

    /// Every registered domain whose Reflection is in effect here, as an
    /// unnamed queue runs over them.
    pub(super) async fn reflections_here(&self) -> Result<Vec<String>> {
        Ok(self.reflect_scope(&[], false).await?.domains)
    }

    /// The `reflect` tool.
    pub async fn reflect(&self, p: &ReflectParams, caller: &ReflectionCaller) -> Result<Value> {
        for kind in &p.kinds {
            if !matches!(kind.as_str(), "feedback" | "update" | "review") {
                return Err(EngineError::Invalid(format!(
                    "`{kind}` is not a reflect kind; use feedback, update or review"
                )));
            }
        }
        // A named domain that cannot be worked is refused, unless the caller
        // asked for the unnamed queue's leniency over its names.
        let named = !p.domains.is_empty() && !p.skip_unavailable;
        // Stale pages go to a run (an unattended session, or one whose
        // lease limits what it reads) and on request, never by default to
        // an interactive session (review I8).
        let stale = p.stale.unwrap_or_else(|| {
            crate::read_limit::current().is_some() || matches!(caller.scope, Scope::Agent { .. })
        });
        let mut items = Vec::new();
        let mut dismissed: Vec<Value> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let mut swept = Vec::new();
        let mut visible_everywhere = true;
        let QueueScope {
            domains: scope,
            mut unreadable,
            pending,
            restoring,
        } = self.reflect_scope(&p.domains, p.skip_unavailable).await?;
        // A domain whose Reflection waits for engrams to leave its folder is
        // named, for a caller who reads that Reflection, so the person learns
        // why its queue is not there (names only, as for unreadable).
        let mut waiting = Vec::new();
        for domain in pending {
            if matches!(
                self.caller_reflection_right(&domain, caller).await,
                Ok((right, _)) if right >= ReflectionRight::Read
            ) {
                waiting.push(domain);
            }
        }
        // The same for a domain whose Reflection is being restored.
        let mut restored_later = Vec::new();
        for domain in restoring {
            if matches!(
                self.caller_reflection_right(&domain, caller).await,
                Ok((right, _)) if right >= ReflectionRight::Read
            ) {
                restored_later.push(domain);
            }
        }
        for domain in scope {
            let access = match self
                .require_reflection(&domain, caller, ReflectionRight::Read)
                .await
            {
                Ok(access) => access,
                Err(e) if named => return Err(e),
                Err(_) => continue,
            };
            // One page answers every swept domain, so a domain that hides
            // engrams from the caller strips the sources, folders, engrams and targets of the whole page.
            visible_everywhere &= access.engrams_visible;
            let found = match self.all_threads(&access).await {
                Ok(threads) => {
                    self.detect_reflection_with_dismissed(
                        &domain,
                        &access,
                        Detail::Full,
                        &threads,
                        &caller.scope,
                        stale,
                        Mounts::asked(caller),
                    )
                    .await
                }
                Err(e) => Err(e),
            };
            match found {
                Ok((found, gone, said, _)) => {
                    items.extend(found);
                    for note in said {
                        if !notes.contains(&note) {
                            notes.push(note);
                        }
                    }
                    dismissed.extend(gone.into_iter().map(
                        |d| json!({ "domain": domain, "folder": d.folder, "by": d.by, "at": d.at }),
                    ));
                }
                Err(e) if named => return Err(e),
                // One domain that cannot be read never costs the whole
                // queue: it is named in the answer and left out.
                Err(e) => {
                    tracing::warn!("reflect: the queue of '{domain}' could not be read: {e}");
                    unreadable.push(domain);
                    continue;
                }
            }
            swept.push(domain);
        }
        let mut value =
            Self::page_json(&rank(items), &p.kinds, p.limit, p.page, visible_everywhere);
        value["scope"] = json!({ "domains": swept, "kinds": p.kinds });
        // Present only when a domain was left out, so a whole answer keeps
        // its shape.
        if !unreadable.is_empty() {
            value["scope"]["unreadable"] = json!(unreadable);
        }
        if !waiting.is_empty() {
            value["scope"]["pending"] = json!(waiting);
        }
        if !restored_later.is_empty() {
            value["scope"]["restoring"] = json!(restored_later);
        }
        // The unreflected folders an agent dismissed, so a person can see
        // them and take one back (`undismiss`). A folder is engram
        // information: left out for a caller who may not see engrams, and
        // present only when one is dismissed, so a whole answer keeps its
        // shape.
        if visible_everywhere && !dismissed.is_empty() {
            value["dismissed"] = Value::Array(dismissed);
        }
        // One sentence per connected server that did not report the
        // engrams the pages cite there; present only when one did not.
        if !notes.is_empty() {
            value["notes"] = json!(notes);
        }
        Ok(value)
    }

    /// One domain's queue for the REST view: the same detection, nothing recorded.
    pub async fn reflect_queue(
        &self,
        domain: &str,
        limit: Option<usize>,
        page: Option<usize>,
        caller: &ReflectionCaller,
    ) -> Result<Value> {
        let access = self
            .require_reflection(domain, caller, ReflectionRight::Read)
            .await?;
        let threads = self.all_threads(&access).await?;
        let (items, notes) = self
            .detect_reflection_noted(
                domain,
                &access,
                Detail::Full,
                &threads,
                &caller.scope,
                false,
                Mounts::asked(caller),
            )
            .await?;
        let items = rank(items);
        let mut value = Self::page_json(&items, &[], limit, page, access.engrams_visible);
        value["domain"] = json!(domain);
        if !notes.is_empty() {
            value["notes"] = json!(notes);
        }
        Ok(value)
    }

    /// The review screen's data: open threads split by who they wait on,
    /// grouped by reflection, oldest first, and the queue's first page. Each
    /// thread's `anchor.heading` is the heading of its section, null for the
    /// introduction, the whole page and a section that is gone: the screen
    /// has no page text to find it in.
    pub async fn reflection_review(
        &self,
        domain: &str,
        caller: &ReflectionCaller,
    ) -> Result<Value> {
        let access = self
            .require_reflection(domain, caller, ReflectionRight::Read)
            .await?;
        let mut people: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        let mut agent: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        let mut titles: HashMap<String, String> = HashMap::new();
        let mut sections: HashMap<&str, Vec<r::Section>> = HashMap::new();
        let threads = self.all_threads(&access).await?;
        for (path, thread, text) in &threads {
            if thread.status != ThreadStatus::Open {
                continue;
            }
            titles
                .entry(path.clone())
                .or_insert_with(|| r::title_of(text, path));
            let bucket = match th::waiting_on(thread) {
                Waiting::People => &mut people,
                Waiting::Agent => &mut agent,
            };
            let sections = sections
                .entry(path)
                .or_insert_with(|| r::split_sections(text));
            // Both resolve the anchor by id or by heading.
            let mut view = thread_view(path, thread, text);
            view["anchor"]["heading"] = json!(
                r::anchor_section(sections, &thread.anchor.section)
                    .map(|s| s.heading.as_str())
                    .filter(|heading| !heading.is_empty())
            );
            bucket.entry(path.clone()).or_default().push(view);
        }
        // "Oldest" is the opening time, as in the thread list: threads
        // inside a group and the groups by their first thread.
        let opened = |t: &Value| t["opened_at"].as_str().unwrap_or_default().to_string();
        let groups = |map: BTreeMap<String, Vec<Value>>| -> Vec<Value> {
            let mut out: Vec<(String, Value)> = map
                .into_iter()
                .map(|(path, mut threads)| {
                    threads.sort_by_key(|t| opened(t));
                    let oldest = threads.first().map(opened).unwrap_or_default();
                    let title = titles.get(&path).cloned().unwrap_or_default();
                    (
                        oldest,
                        json!({ "path": path, "title": title, "threads": threads }),
                    )
                })
                .collect();
            out.sort_by(|a, b| a.0.cmp(&b.0));
            out.into_iter().map(|(_, v)| v).collect()
        };
        let (items, notes) = self
            .detect_reflection_noted(
                domain,
                &access,
                Detail::Full,
                &threads,
                &caller.scope,
                false,
                Mounts::asked(caller),
            )
            .await?;
        let items = rank(items);
        let mut queue = Self::page_json(&items, &[], Some(50), Some(1), access.engrams_visible);
        queue["domain"] = json!(domain);
        if !notes.is_empty() {
            queue["notes"] = json!(notes);
        }
        Ok(json!({
            "domain": domain,
            "waiting_for_people": groups(people),
            "waiting_for_the_agent": groups(agent),
            "queue": queue,
        }))
    }

    /// The Reflection home's summary: what [`Engine::reflection_review`]
    /// answers, cut to what the home draws. The open threads by who they
    /// wait on, the queue's update count (`updates`, the review's
    /// `kinds.update`, counted with no page compared for feedback, no diff
    /// rendered and no source looked up), the distinct pages those updates
    /// are on (`pages_to_update`) and the open
    /// threads by page, each thread with its first quote and the people in
    /// it, never its entries. Pages and their threads come oldest first, by
    /// when a thread was opened. The threads files are read once.
    pub async fn reflection_summary(
        &self,
        domain: &str,
        caller: &ReflectionCaller,
    ) -> Result<Value> {
        let access = self
            .require_reflection(domain, caller, ReflectionRight::Read)
            .await?;
        let threads = self.all_threads(&access).await?;
        let (mut for_people, mut for_agent) = (0usize, 0usize);
        // Per page: its title and its open threads with their opening time.
        type Opened<'a> = Vec<(&'a str, Value)>;
        let mut pages: BTreeMap<&str, (String, Opened)> = BTreeMap::new();
        for (path, thread, text) in &threads {
            if thread.status != ThreadStatus::Open {
                continue;
            }
            let waiting = th::waiting_on(thread);
            match waiting {
                Waiting::People => for_people += 1,
                Waiting::Agent => for_agent += 1,
            }
            // Everyone who wrote in the thread, once, in the order they
            // first wrote; an author's last entry says whether it is an agent.
            let mut people: Vec<(&str, bool)> = Vec::new();
            for entry in &thread.entries {
                match people.iter_mut().find(|(n, _)| *n == entry.author.name) {
                    Some(seen) => seen.1 = entry.author.agent,
                    None => people.push((&entry.author.name, entry.author.agent)),
                }
            }
            let view = json!({
                "id": thread.id,
                "quote": thread.anchor.quote,
                "waiting_on": waiting.as_str(),
                "opened_at": thread.opened_at(),
                "people": people
                    .iter()
                    .map(|(name, agent)| json!({ "name": name, "agent": agent }))
                    .collect::<Vec<_>>(),
            });
            pages
                .entry(path.as_str())
                .or_insert_with(|| (r::title_of(text, path), Vec::new()))
                .1
                .push((thread.opened_at(), view));
        }
        let mut open_by_page: Vec<(&str, Value)> = pages
            .into_iter()
            .map(|(path, (title, mut list))| {
                list.sort_by(|a, b| a.0.cmp(b.0));
                let oldest = list.first().map(|(at, _)| *at).unwrap_or_default();
                let threads: Vec<Value> = list.into_iter().map(|(_, v)| v).collect();
                (
                    oldest,
                    json!({ "path": path, "title": title, "threads": threads }),
                )
            })
            .collect();
        open_by_page.sort_by(|a, b| a.0.cmp(b.0));
        let items = self
            .detect_reflection(
                domain,
                &access,
                Detail::Updates,
                &threads,
                &caller.scope,
                false,
                // The home counts what Review shows, so it asks too.
                Mounts::asked(caller),
            )
            .await?;
        let shown: Vec<&Item> = items
            .iter()
            .filter(|i| i.kind == "update" && shown_to(i, access.engrams_visible))
            .collect();
        // A page counts once however many of its sections wait; an item of
        // no page (a loose file, unreflected engrams, a host move) is in
        // `updates` only.
        let pages_to_update = shown
            .iter()
            .filter(|i| !i.path.is_empty())
            .map(|i| i.path.as_str())
            .collect::<BTreeSet<_>>()
            .len();
        Ok(json!({
            "domain": domain,
            "waiting_for_the_agent": for_agent,
            "waiting_for_people": for_people,
            "updates": shown.len(),
            "pages_to_update": pages_to_update,
            "open_by_page": open_by_page.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        }))
    }

    /// Every item of `domain`'s reflect queue that a headless run would
    /// work, each with its stable key and its version (R3), for the
    /// automation status: what the caller may see, and no update of a page
    /// a person has open in a live editor. A page whose freshness ran out
    /// (`stale`) is due work too. The caller curates the Reflection; the
    /// gate refuses anyone else.
    ///
    /// With `ask_mounts` the build asks the connected servers, within
    /// `remote.deadline_ms`, about the connected domains the pages cite and
    /// the pact covers, so a change there is due work; beside the items come
    /// one sentence per server that did not answer. A source of such a
    /// server is never due for being unavailable. Without it no server is
    /// asked.
    pub(super) async fn reflect_due_items(
        &self,
        domain: &str,
        caller: &ReflectionCaller,
        ask_mounts: bool,
    ) -> Result<(Vec<ReflectDue>, Vec<String>)> {
        let access = self
            .require_reflection(domain, caller, ReflectionRight::Curate)
            .await?;
        let threads = self.all_threads(&access).await?;
        let mounts = if ask_mounts {
            Mounts::asked(caller)
        } else {
            Mounts::unasked(caller)
        };
        let (mut items, notes) = self
            .detect_reflection_noted(
                domain,
                &access,
                Detail::Count,
                &threads,
                &caller.scope,
                true,
                mounts,
            )
            .await?;
        // A connected server that did not answer makes nothing due.
        if mounts == Mounts::Asked {
            items.retain(|item| {
                item.what != "source_unavailable"
                    || item
                        .extra
                        .get("source_domain")
                        .and_then(Value::as_str)
                        .is_none_or(|name| self.mounted_key(name).is_none())
            });
        }
        let rooms = self.collab_rooms();
        let mut out = Vec::new();
        for item in items {
            if !shown_to(&item, access.engrams_visible) {
                continue;
            }
            if item.kind == "update"
                && !item.path.is_empty()
                && let Some(rooms) = &rooms
                && rooms
                    .has_live_doc(
                        domain,
                        &crate::collab::session::RoomDoc::Reflection(item.path.clone()),
                        None,
                    )
                    .await
            {
                continue;
            }
            let key = match item.extra.get("thread").and_then(Value::as_str) {
                Some(id) if item.what == "thread" => format!("thread:{id}"),
                _ => {
                    let place = item.section.as_deref().unwrap_or(&item.heading);
                    let detail = ["folder", "asset", "source_domain"]
                        .iter()
                        .find_map(|k| item.extra.get(*k).and_then(Value::as_str))
                        .unwrap_or_default();
                    format!("{}:{}#{place}:{detail}", item.what, item.path)
                }
            };
            out.push(ReflectDue {
                key: crystalline_index::DueKey {
                    kind: item.kind.to_string(),
                    key,
                    version: item.basis,
                },
                page: item.path,
            });
        }
        out.sort_by(|a, b| (&a.key.kind, &a.key.key).cmp(&(&b.key.kind, &b.key.key)));
        out.dedup_by(|a, b| a.key == b.key);
        Ok((out, notes))
    }

    /// Open items per domain the caller curates here, for the nudges (R9):
    /// a domain with no open item is left out, and so is one whose queue
    /// cannot be read (a nudge is a hint, never a failure).
    pub async fn reflect_open_counts(
        &self,
        domains: &[String],
        caller: &ReflectionCaller,
    ) -> Result<Vec<(String, usize)>> {
        let mut out = Vec::new();
        for domain in self.reflect_scope(domains, false).await?.domains {
            let Ok(access) = self
                .require_reflection(&domain, caller, ReflectionRight::Curate)
                .await
            else {
                continue;
            };
            let found = match self.all_threads(&access).await {
                Ok(threads) => {
                    // Stale pages are no open item for a nudge (review I8).
                    // The nudges and the count tick the hooks read never
                    // wait on a server.
                    self.detect_reflection(
                        &domain,
                        &access,
                        Detail::Count,
                        &threads,
                        &caller.scope,
                        false,
                        Mounts::unasked(caller),
                    )
                    .await
                }
                Err(e) => Err(e),
            };
            let n = match found {
                Ok(items) => items.len(),
                Err(e) => {
                    tracing::warn!(
                        "reflect: the open items of '{domain}' could not be counted: {e}"
                    );
                    continue;
                }
            };
            if n > 0 {
                out.push((domain, n));
            }
        }
        Ok(out)
    }

    /// The domains whose Reflection `caller` curates here: what every nudge
    /// counts over.
    pub async fn curated_reflections(&self, caller: &ReflectionCaller) -> Result<BTreeSet<String>> {
        let mut out = BTreeSet::new();
        for domain in self.reflect_scope(&[], false).await?.domains {
            if self
                .require_reflection(&domain, caller, ReflectionRight::Curate)
                .await
                .is_ok()
            {
                out.insert(domain);
            }
        }
        Ok(out)
    }

    /// Count every Reflection's open items as the machine owner and record
    /// the counts in `<state_dir>/hooks/maintenance.json`, for the hooks and
    /// for `hook_status`. The daemon's count tick calls this; nothing else
    /// writes `reflect_open`.
    pub async fn record_reflect_counts(&self) -> Result<BTreeMap<String, u64>> {
        // The same pass looks for pages a change of readers left too wide,
        // so they drop off the backup branch without waiting for an edit.
        self.schedule_too_wide_backups().await;
        // The unnamed scope already leaves out a hidden copy and a read-only
        // domain, so nothing is filtered here.
        let counts: BTreeMap<String, u64> = self
            .reflect_open_counts(&[], &ReflectionCaller::owner())
            .await?
            .into_iter()
            .map(|(domain, n)| (domain, n as u64))
            .collect();
        if let Ok(state_dir) = self.journal_state_dir() {
            crate::maintenance::record_reflect_open_under(&state_dir, &counts);
        }
        Ok(counts)
    }
}

/// One domain's too-wide check, with what it reads once: the confirmations
/// on its pages, the name table and each source domain's coverage.
struct TooWide<'a> {
    engine: &'a Engine,
    domain: &'a str,
    disclosures: super::disclosure::Disclosures,
    table: Arc<crystalline_core::names::NameTable>,
    covers: HashMap<String, bool>,
}

impl<'a> TooWide<'a> {
    async fn new(engine: &'a Engine, domain: &'a str, id: DomainId) -> Result<TooWide<'a>> {
        Ok(TooWide {
            engine,
            domain,
            disclosures: engine.reflection_disclosures(id).await?,
            table: engine.name_table_now().await,
            covers: HashMap::new(),
        })
    }

    /// Whether page `path` with `text` has a section citing a domain fewer
    /// people may read than the page's own, or records that cannot be read
    /// in full ([`r::provenance_unreadable`]), which may hide one. A source
    /// whose domain cannot be checked here is not counted, as in the queue;
    /// a connected source always counts.
    async fn text(&mut self, path: &str, text: &str) -> Result<bool> {
        if r::provenance_unreadable(text) {
            return Ok(true);
        }
        let (engine, domain) = (self.engine, self.domain);
        for record in r::read_provenance(text).into_values() {
            for src in &record.sources {
                // A connected source belongs on an owner-private page alone,
                // and such a page has no origin to back it up to: on a page
                // that goes out it is always too wide, and it is never held
                // against a local domain of the same name.
                if src.server.is_some() {
                    return Ok(true);
                }
                let Some(name) = src.domain.as_deref() else {
                    continue;
                };
                let Some(local) = engine.checkable_domain(&self.table, name) else {
                    continue;
                };
                if local == domain {
                    continue;
                }
                let covered = match self.covers.get(&local) {
                    Some(covered) => *covered,
                    None => {
                        let covered = engine
                            .readers_cover_in(domain, &local, Reach::Backup)
                            .await?;
                        self.covers.insert(local.clone(), covered);
                        covered
                    }
                };
                // A person shared it on purpose, for the readers and the
                // repository the page has now (`source_covered`).
                let covered = covered
                    || engine
                        .source_covered_on_page_in(
                            domain,
                            path,
                            &local,
                            name,
                            &self.disclosures,
                            Reach::Backup,
                        )
                        .await?;
                if !covered {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

/// The files of a backup's collected `files` (by repo path) inside the
/// Reflection folder of `spec`'s domain, by their path inside it.
fn reflection_files<'a>(
    spec: &'a crystalline_remote::provider::OriginSpec,
    files: &'a BTreeMap<String, Vec<u8>>,
) -> impl Iterator<Item = (&'a str, &'a [u8])> + 'a {
    files.iter().filter_map(move |(repo_path, bytes)| {
        crystalline_remote::reflections_backup::reflection_path(spec, repo_path)
            .map(|inner| (inner, bytes.as_slice()))
    })
}

#[cfg(test)]
mod clock_tests {
    use super::*;

    #[test]
    fn ages_are_taken_from_one_instant() {
        let now = time::parse_rfc3339("2026-12-30T12:00:00Z").unwrap().stamp();
        let at = |secs| (now - time::seconds(secs)).rfc3339();
        assert_eq!(secs_since_rfc3339(Some(&at(90)), now), Some(90));
        assert_eq!(secs_since_rfc3339(Some(&at(-90)), now), Some(0));
        assert_eq!(secs_since_rfc3339(Some("yesterday"), now), None);
        assert_eq!(secs_since_rfc3339(None, now), None);
        assert_eq!(secs_since_epoch(now.unix_seconds() - 90, now), 90);
        assert_eq!(secs_since_epoch(now.unix_seconds() + 90, now), 0);
    }

    /// Two reads of the clock can give two items of the same time different
    /// ages, and the age decides their order.
    #[test]
    fn the_detection_reads_the_clock_once() {
        let source = include_str!("reflect.rs");
        let from = source
            .find("async fn detect_reflection_with_dismissed")
            .unwrap();
        let to = source.find("fn page_json").unwrap();
        assert_eq!(source[from..to].matches("time::now()").count(), 1);
        // What it calls gets the time from it.
        for part in [
            include_str!("reflect/covers.rs"),
            include_str!("reflect/pages.rs"),
        ] {
            assert!(!part.contains("time::now()"));
        }
    }
}

#[cfg(test)]
mod rank_tests {
    use super::*;

    #[test]
    fn the_guidance_tells_how_a_personal_domain_cites_connected_domains() {
        assert!(REFLECT_GUIDANCE.contains(
            "On a domain only you read, a page may cite engrams of connected domains (by their local name), and the pact's ## Covers bullets (<domain>/<folder glob>) choose which folders count as unreflected. A source shown unavailable carries a reason: not_registered (its domain is not registered here: keep it while the domain may come back), not_asked (its domain comes from a connected server this session or page does not ask), no_answer (its server did not answer) or cut (its server cut its answer short); keep it, and drop it only by writing its section's sources without it."
        ));
    }

    fn item(what: &'static str, path: &str, section: Option<&str>, age_secs: i64) -> Item {
        Item {
            kind: "update",
            what,
            domain: "eng".into(),
            path: path.into(),
            section: section.map(str::to_string),
            heading: String::new(),
            age_secs,
            extra: Value::Null,
            basis: String::new(),
        }
    }

    /// A stale page and another group of the same age on the same page: the
    /// stale group comes first, the tie rule the merged queue of a connected
    /// machine keeps too (`crystalline_remote::fanout`).
    #[test]
    fn a_stale_page_comes_before_a_group_of_equal_age_and_page() {
        let ranked = rank(vec![
            item("link_broken", "w.md", Some("s1"), 100),
            item("stale", "w.md", None, 100),
            item("source_changed", "a.md", Some("s2"), 50),
        ]);
        let order: Vec<&str> = ranked.iter().map(|i| i.what).collect();
        assert_eq!(order, ["stale", "link_broken", "source_changed"]);
    }

    fn thread(path: &str, section: &str, age_secs: i64, blocking: bool) -> Item {
        Item {
            kind: "review",
            what: "thread",
            extra: json!({ "thread": format!("t-{age_secs}"), "blocking": blocking }),
            ..item("thread", path, Some(section), age_secs)
        }
    }

    /// A thread on the whole page comes before the other threads of its
    /// page, however old those are; the page's older feedback and the
    /// update group behind the section thread keep their places, inside the
    /// page group a blocking thread still comes first, and other pages keep
    /// their place.
    #[test]
    fn page_threads_come_before_the_pages_section_groups() {
        let feedback = Item {
            kind: "feedback",
            ..item("changed", "w.md", Some("s0"), 400)
        };
        let ranked = rank(vec![
            feedback,
            thread("w.md", "s1", 300, true),
            item("link_broken", "w.md", Some("s2"), 250),
            thread("a.md", "s3", 200, false),
            thread("w.md", th::PAGE_ANCHOR, 100, false),
            thread("w.md", th::PAGE_ANCHOR, 50, true),
        ]);
        let order: Vec<(&str, &str, i64)> = ranked
            .iter()
            .map(|i| (i.path.as_str(), i.section.as_deref().unwrap(), i.age_secs))
            .collect();
        assert_eq!(
            order,
            [
                ("w.md", "s0", 400),
                ("w.md", "_page", 50),
                ("w.md", "_page", 100),
                ("w.md", "s1", 300),
                ("w.md", "s2", 250),
                ("a.md", "s3", 200),
            ]
        );
    }

    /// Path, section and age of each ranked item, in queue order.
    fn places(ranked: &[Item]) -> Vec<(&str, &str, i64)> {
        ranked
            .iter()
            .map(|i| (i.path.as_str(), i.section.as_deref().unwrap(), i.age_secs))
            .collect()
    }

    /// A section thread older than the page's feedback, and a newer thread
    /// on the whole page: the feedback comes first as part of the feedback
    /// block (it used to stay where its age put it, behind both threads;
    /// changed on purpose in 0.38.1), and the page thread still moves up
    /// before the section thread behind it.
    #[test]
    fn a_page_thread_comes_before_an_older_section_thread_behind_the_feedback() {
        let feedback = Item {
            kind: "feedback",
            ..item("changed", "w.md", Some("s0"), 200)
        };
        let ranked = rank(vec![
            thread("w.md", "s1", 300, false),
            feedback,
            thread("w.md", th::PAGE_ANCHOR, 100, false),
        ]);
        assert_eq!(
            places(&ranked),
            [
                ("w.md", "s0", 200),
                ("w.md", "_page", 100),
                ("w.md", "s1", 300)
            ]
        );
    }

    /// A thread on the whole page older than every other group of its page
    /// comes first after the feedback block: the feedback used to come last
    /// by age and comes first since 0.38.1, on purpose.
    #[test]
    fn an_oldest_page_thread_comes_first_after_the_feedback() {
        let feedback = Item {
            kind: "feedback",
            ..item("changed", "w.md", Some("s0"), 200)
        };
        let ranked = rank(vec![
            thread("w.md", "s1", 300, false),
            feedback,
            thread("w.md", th::PAGE_ANCHOR, 400, false),
        ]);
        assert_eq!(
            places(&ranked),
            [
                ("w.md", "s0", 200),
                ("w.md", "_page", 400),
                ("w.md", "s1", 300)
            ]
        );
    }

    /// A section thread in a group with feedback stays in the feedback
    /// block: a thread on the whole page does not move ahead of it, so no
    /// group without feedback comes before a feedback group.
    #[test]
    fn a_page_thread_does_not_move_into_the_feedback_block() {
        let feedback = Item {
            kind: "feedback",
            ..item("changed", "w.md", Some("s1"), 200)
        };
        let ranked = rank(vec![
            thread("w.md", "s1", 300, false),
            feedback,
            thread("w.md", th::PAGE_ANCHOR, 100, false),
        ]);
        assert_eq!(
            places(&ranked),
            [
                ("w.md", "s1", 200),
                ("w.md", "s1", 300),
                ("w.md", "_page", 100)
            ]
        );
    }

    /// A domain's unreflected folder: no page, no section, a group of its own.
    fn unreflected(folder: &str, age_secs: i64) -> Item {
        Item {
            extra: json!({ "folder": folder }),
            ..item("unreflected", "", None, age_secs)
        }
    }

    /// A stale page; `marked` says how a person marked it not fresh: on the
    /// page itself (`refresh_requested`), on a page it owns (`owned_marked`)
    /// or not at all (its freshness ran out).
    fn stale(path: &str, age_secs: i64, marked: Option<&str>) -> Item {
        let extra = match marked {
            Some("page") => json!({
                "refresh_requested": { "at": "2026-12-10T09:22:00+00:00", "by": "jordi" },
                "owned_marked": [],
            }),
            Some(child) => json!({ "refresh_requested": null, "owned_marked": [child] }),
            None => json!({ "refresh_requested": null, "owned_marked": [] }),
        };
        Item {
            extra,
            ..item("stale", path, None, age_secs)
        }
    }

    /// What and path of each ranked item, in queue order.
    fn whats(ranked: &[Item]) -> Vec<(&str, &str)> {
        ranked.iter().map(|i| (i.what, i.path.as_str())).collect()
    }

    /// A page a person marked a minute ago comes before sixteen older
    /// unreflected folders: it is a person's request, not a scheduled
    /// check, and a run that reads only the first page must see it. A mark
    /// on a page it owns counts the same.
    #[test]
    fn a_page_a_person_marked_comes_before_older_update_groups() {
        for marked in ["page", "owned/child.md"] {
            let mut items: Vec<Item> = (0..16)
                .map(|n| unreflected(&format!("f{n}"), 10_000 + n))
                .collect();
            items.push(stale("roadmap.md", 60, Some(marked)));
            let ranked = rank(items);
            assert_eq!(
                whats(&ranked)[0],
                ("stale", "roadmap.md"),
                "{marked}: {:?}",
                whats(&ranked)
            );
        }
    }

    /// Two feedback groups stay ahead of a marked page; it comes right
    /// after them, before the older unreflected folders.
    #[test]
    fn a_marked_page_comes_right_after_the_feedback() {
        let feedback = |path: &str, age| Item {
            kind: "feedback",
            ..item("changed", path, Some("s1"), age)
        };
        let mut items: Vec<Item> = (0..16)
            .map(|n| unreflected(&format!("f{n}"), 10_000 + n))
            .collect();
        items.push(stale("roadmap.md", 60, Some("page")));
        items.push(feedback("a.md", 20_000));
        items.push(feedback("b.md", 30_000));
        let ranked = rank(items);
        assert_eq!(
            whats(&ranked)[..3],
            [
                ("changed", "b.md"),
                ("changed", "a.md"),
                ("stale", "roadmap.md")
            ],
            "{:?}",
            whats(&ranked)
        );
    }

    /// A stale page whose freshness only ran out keeps its place by age
    /// among the update groups, behind a marked page.
    #[test]
    fn a_stale_page_that_is_not_marked_keeps_its_place_by_age() {
        let ranked = rank(vec![
            unreflected("old", 500),
            stale("week.md", 300, None),
            unreflected("new", 100),
            stale("roadmap.md", 60, Some("page")),
        ]);
        assert_eq!(
            whats(&ranked),
            [
                ("stale", "roadmap.md"),
                ("unreflected", ""),
                ("stale", "week.md"),
                ("unreflected", ""),
            ]
        );
        assert_eq!(ranked[1].age_secs, 500);
    }

    /// Every group holding feedback comes first as a block, oldest first
    /// among them, ahead of older update groups and threads: a person's
    /// change is the first thing a run reads, however many old folders wait.
    /// A marked page comes next, then every other group by age, with a
    /// stale page whose freshness only ran out placed by its age.
    #[test]
    fn feedback_groups_come_first_as_a_block() {
        let feedback = |path: &str, age| Item {
            kind: "feedback",
            ..item("changed", path, Some("s1"), age)
        };
        let ranked = rank(vec![
            unreflected("old", 50_000),
            thread("t.md", "s2", 40_000, false),
            feedback("a.md", 100),
            stale("week.md", 30_000, None),
            feedback("b.md", 200),
            stale("roadmap.md", 60, Some("page")),
            unreflected("new", 10),
        ]);
        assert_eq!(
            whats(&ranked),
            [
                ("changed", "b.md"),
                ("changed", "a.md"),
                ("stale", "roadmap.md"),
                ("unreflected", ""),
                ("thread", "t.md"),
                ("stale", "week.md"),
                ("unreflected", ""),
            ]
        );
        assert_eq!(ranked[3].age_secs, 50_000);
    }

    /// A page with no other threads keeps age order: the thread on the
    /// whole page stays behind the page's older feedback and update groups.
    #[test]
    fn a_page_thread_on_a_page_without_other_threads_keeps_age_order() {
        let feedback = Item {
            kind: "feedback",
            ..item("changed", "w.md", Some("s0"), 300)
        };
        let ranked = rank(vec![
            feedback,
            item("link_broken", "w.md", Some("s1"), 200),
            thread("w.md", th::PAGE_ANCHOR, 100, false),
        ]);
        assert_eq!(
            places(&ranked),
            [
                ("w.md", "s0", 300),
                ("w.md", "s1", 200),
                ("w.md", "_page", 100)
            ]
        );
    }
}

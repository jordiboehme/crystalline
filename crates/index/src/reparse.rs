//! The reparse after a parser change: hold every engram of a domain against
//! what the parser reads from its text now, and write only what differs.
//!
//! A domain records the [`PARSE_GENERATION`] its rows were derived with. When
//! a release raises it, the rows of every older domain may be wrong, and most
//! of them are not: a parser change touches the few engrams that use what it
//! changed. So the reparse reads and compares, and a row that already says
//! what the parser reads is not written, its chunks and their vectors
//! included.
//!
//! # Small steps, so nobody waits
//!
//! The engrams are listed and worked through in batches of 256. A batch's rows
//! are read on a read connection, its texts are parsed off-thread, and no lock
//! is held for either. Only a batch with something to write takes the store
//! lock, for one transaction. A write of anybody else lands between two
//! batches, or inside one: each row is rewritten through
//! [`Store::update_engram_checked`], so a row that changed since it was read
//! keeps what the other write gave it, and a deleted one stays gone.
//!
//! # Rows that move
//!
//! A rename or a move gives a row another path and parses nothing, so a row
//! that is not at the path it was listed under still holds what the older
//! parser read. The run therefore keeps by row id what it has settled, and
//! lists the domain again until every row there is settled. That last listing
//! needs no lock it shares with the stamp: a row that is settled stays right
//! wherever it moves, and a row that is new since then was written by this
//! parser.
//!
//! # References
//!
//! A rewritten engram's references are new rows, and binding them is a pass
//! over all unresolved references of the domain. The run makes that pass once
//! at its end, before the stamp, and in between only now and then, so the
//! engrams of a long run do not go without their references until it is over.
//! What points to a rewritten engram stays bound, since the engram keeps its
//! id. After a run that stopped, the walk of the next sync binds what is left,
//! and so does the end of the next run, whether it rewrote anything or not.
//!
//! # The stamp
//!
//! The generation is stamped at the end, when every text could be read. A row
//! the index refuses, because another engram owns the permalink its text
//! claims, is tried once more after everything else: the owner may have given
//! the permalink up in a batch of its own. One refused again keeps its rows
//! and is reported, and does not hold the stamp back, since comparing the
//! domain again would refuse it again. A row whose file is not there does hold
//! it back: the file may have been renamed, and the walk that moves the row
//! after it parses nothing. A run that stops before the stamp leaves the old
//! generation and what it has written; the next one compares again, finds
//! those rows right and writes only the rest.
//!
//! # Where the text comes from
//!
//! A virtual domain's row holds the whole document, so its text comes from
//! the store. A file domain's row holds the body alone: the frontmatter is
//! only there as the columns derived from it, and nothing says how many lines
//! it had, which every stored line number counts. So a file domain is
//! compared with its files, each read once and none written. Reflection pages
//! are stored whole in both kinds, and are compared from the store.

use std::collections::{HashMap, VecDeque};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::task::JoinSet;

use crystalline_core::{PARSE_GENERATION, parse_engram};

use crate::embed::{ChunkParams, chunk_engram, chunk_reflection};
use crate::error::{IndexError, Result};
use crate::store::{
    DerivedRow, DomainId, EngramId, EngramRecord, FileStamp, NewChunk, NewReflectionChunk,
    ReadStore, ReflectionRow, Store,
};
use crate::store_lock::{StoreGuard, StoreLock};
use crate::sync::{
    CONCURRENCY, PathChange, PathChangeKind, ReflectionPathChange, ReflectionPathKind, SyncReport,
    check_walker, duration_ms, file_mtime, refresh_tag_aliases, sha256_hex,
};

/// Engrams read, compared and, where they differ, rewritten per step: the
/// texts of one batch are what a reparse holds in memory, and one batch's
/// rewrites are the longest it keeps the store lock.
const BATCH: usize = 256;

/// How long a run waits at least between two passes over the domain's
/// unresolved references. A pass reads every one of them, dangling ones
/// included, while it holds the store lock, so it is not made after each
/// batch: with 100,000 dangling links one takes seconds, and a run may have
/// hundreds of batches.
const BIND_EVERY: Duration = Duration::from_secs(60);

/// How a [`Reparse::run_with`] goes: engrams per batch, and the wait between
/// two passes over the references.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct Pace {
    pub batch: usize,
    pub bind_every: Duration,
}

impl From<usize> for Pace {
    fn from(batch: usize) -> Pace {
        Pace {
            batch,
            bind_every: BIND_EVERY,
        }
    }
}

/// How often one run lists the domain at most. Each listing after the first
/// finds only what moved or changed during the one before, so a run comes
/// nowhere near it; one that does leaves the rest to the next sync.
const LISTINGS: usize = 20;

/// How a reparse reaches the store.
pub enum ReparseStore<'a, S: Store + ?Sized> {
    /// The caller owns the store for the whole run, so nobody else writes
    /// through it meanwhile: [`crate::sync_domain_with`], which is handed a
    /// bare store and no lock.
    Held(&'a S),
    /// The lock around the store, taken for each batch that writes, and the
    /// store's read connections. Without any, a read takes the lock too, for
    /// that read alone.
    Locked {
        lock: &'a StoreLock<S>,
        readers: Option<Arc<dyn ReadStore>>,
    },
}

/// The store of one read or one write, given back when dropped.
enum Taken<'a, S: ?Sized> {
    Held(&'a S),
    Guard(StoreGuard<'a, S>),
}

impl<S: ?Sized> Deref for Taken<'_, S> {
    type Target = S;

    fn deref(&self) -> &S {
        match self {
            Taken::Held(store) => store,
            Taken::Guard(guard) => guard,
        }
    }
}

/// One read, on a read connection where there is one.
macro_rules! read {
    ($store:expr, $method:ident($($arg:expr),*)) => {
        match $store {
            ReparseStore::Locked { readers: Some(readers), .. } => readers.$method($($arg),*).await,
            store => store.take().await.$method($($arg),*).await,
        }
    };
}

impl<'a, S: Store + ?Sized> ReparseStore<'a, S> {
    /// Reach the store through its lock.
    pub async fn locked(lock: &'a StoreLock<S>) -> ReparseStore<'a, S> {
        let readers = lock.lock().await.read_pool();
        ReparseStore::Locked { lock, readers }
    }

    async fn take(&self) -> Taken<'a, S> {
        match self {
            ReparseStore::Held(store) => Taken::Held(store),
            ReparseStore::Locked { lock, .. } => Taken::Guard(lock.lock().await),
        }
    }
}

/// One reparse of one domain, after its walk (a file domain) or on its own (a
/// virtual one). Drafts (actor rows) are not touched; each is reparsed on its
/// next write.
pub struct Reparse<'a, S: Store + ?Sized> {
    pub store: ReparseStore<'a, S>,
    pub name: &'a str,
    pub domain: DomainId,
    /// The folder of a file domain, whose files are the text; `None` for a
    /// virtual domain, whose rows hold it.
    pub root: Option<&'a Path>,
    pub chunk_params: &'a ChunkParams,
    /// The instance that claimed the domain's host lock: on a shared database
    /// every transaction checks that it still holds it, as an apply does
    /// ([`crate::DomainScan::walked_by`]).
    pub walker: Option<&'a str>,
}

/// What a finished reparse did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reparsed {
    /// Engrams compared.
    pub checked: usize,
    /// Engrams whose rows differed and were written.
    pub rewritten: usize,
    /// Whether the domain is at the current generation now. Not when a text
    /// could not be read or a file is not where its row says: the next sync
    /// tries again.
    pub stamped: bool,
    /// The paths of the engrams that held the stamp back: a text that could
    /// not be read, a file that is not where its row says.
    pub left_out: Vec<String>,
}

/// Where a [`Reparse::run_with`] seam runs: the windows another writer can
/// land in.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReparseStep {
    /// The engrams are listed for the first time; no text is read yet.
    Listed,
    /// The rows of batch `n` (from 0) are read; nothing of it is written yet.
    Read(usize),
    /// Batch `n` is done, its rewrites committed.
    Done(usize),
}

/// What a [`Reparse::run_with`] seam answers.
#[doc(hidden)]
pub type ReparseSeam<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>;

/// What comparing one row came to.
enum Compared {
    /// The rows say what the parser reads.
    Same,
    Differs(Box<Rewrite>),
    /// There is no text to parse: the file is not there, or the store lost
    /// the document. The rows stay; a file's are for the next walk to settle.
    NoText,
    /// The text no longer parses. The rows of its last good version stay.
    Unparsed(String),
    /// The text could not be read. The rows stay, and so does the generation.
    Unread(String),
}

/// One engram to rewrite.
struct Rewrite {
    /// The row it was compared with.
    id: EngramId,
    record: EngramRecord,
    chunks: Vec<NewChunk>,
    /// The stored checksum its row was compared under.
    expected: String,
}

/// What a run knows of one row it has read.
enum Standing {
    /// Its rows are this parser's, or its text gives none.
    Settled,
    /// It moved or changed between its read and its write: compare it again.
    MovedOn,
    /// Its text could not be read.
    Unread,
    /// No file at this path. Compared again at another one.
    NoFile(String),
    /// The index refused its rows: why, and whether it was tried again.
    Refused { why: String, again: bool },
}

/// One reflection page to rewrite, its text as it was compared.
struct PageRewrite {
    row: ReflectionRow,
}

impl<S: Store + ?Sized> Reparse<'_, S> {
    /// Run the reparse when the domain is behind; `None` when it is not.
    ///
    /// `report` takes what the run changed, batch by batch as each commits,
    /// so after an error it holds exactly what is in the index: `updated`,
    /// `changes`, the references resolved, and `failed` and `unread` for the
    /// engrams left as they were. An engram that was right already is in
    /// none of them.
    pub async fn run(&self, report: &mut SyncReport) -> Result<Option<Reparsed>> {
        self.run_with(report, BATCH, &|_| Box::pin(async {})).await
    }

    /// [`Reparse::run`] at the given pace, with a seam awaited at each
    /// [`ReparseStep`]: a test-only way to put another writer's change
    /// exactly between two steps.
    #[doc(hidden)]
    pub async fn run_with<'s>(
        &self,
        report: &mut SyncReport,
        pace: impl Into<Pace>,
        seam: &'s (dyn Fn(ReparseStep) -> ReparseSeam<'s> + Sync),
    ) -> Result<Option<Reparsed>> {
        if read!(&self.store, parse_generation(self.domain))? >= PARSE_GENERATION {
            return Ok(None);
        }
        let started = Instant::now();
        let Pace { batch, bind_every } = pace.into();
        let mut listed = read!(&self.store, engram_paths(self.domain))?;
        seam(ReparseStep::Listed).await;
        tracing::info!(
            domain = self.name,
            engrams = listed.len(),
            "checking {} engram(s) of '{}' after a parser change",
            listed.len(),
            self.name
        );
        let mut run = Reparsed {
            checked: 0,
            rewritten: 0,
            stamped: false,
            left_out: Vec::new(),
        };
        let mut rows: HashMap<EngramId, Standing> = HashMap::new();
        let mut n = 0;
        let mut listings = 1;
        // Since when rewritten rows may wait for their references, and how long
        // the last pass took: the passes get a tenth of the time at most.
        let mut bound = Instant::now();
        let mut took = Duration::ZERO;
        let mut unbound = 0;
        let all_settled = loop {
            let mut paths = left_to_compare(&listed, &mut rows);
            if paths.is_empty() {
                break true;
            }
            if listings == LISTINGS {
                break false;
            }
            // One order for every instance, so two that reparse the same
            // virtual domain take their row locks the same way round.
            paths.sort_unstable();
            for paths in paths.chunks(batch.max(1)) {
                self.batch(paths, n, seam, &mut rows, &mut run, report)
                    .await?;
                n += 1;
                if run.rewritten > unbound && bound.elapsed() >= bind_every.max(took * 10) {
                    let pass = Instant::now();
                    self.bind(report).await?;
                    took = pass.elapsed();
                    bound = Instant::now();
                    unbound = run.rewritten;
                }
            }
            listed = read!(&self.store, engram_paths(self.domain))?;
            listings += 1;
        };
        run.checked = rows.len();
        self.bind(report).await?;
        // What the last listing still holds of the rows without new ones.
        let mut refused = 0;
        let mut unread = 0;
        let mut no_file = 0;
        listed.sort_unstable_by(|a, b| a.1.cmp(&b.1));
        for (id, path) in listed {
            match rows.remove(&id) {
                Some(Standing::Refused { why, .. }) => {
                    refused += 1;
                    report.failed.push((path, why));
                }
                Some(Standing::Unread) => {
                    unread += 1;
                    run.left_out.push(path);
                }
                Some(Standing::NoFile(_)) => {
                    no_file += 1;
                    run.left_out.push(path);
                }
                _ => {}
            }
        }
        self.reflections(report).await?;
        // A folder that is gone answers for every file as a deleted one does,
        // so nothing was compared.
        if let Some(root) = self.root {
            std::fs::metadata(root).map_err(|source| IndexError::Io {
                path: root.display().to_string(),
                source,
            })?;
        }
        if all_settled && run.left_out.is_empty() {
            self.stamp().await?;
            run.stamped = true;
        }
        tracing::info!(
            domain = self.name,
            checked = run.checked,
            rewritten = run.rewritten,
            refused,
            unread,
            no_file,
            duration_ms = duration_ms(started.elapsed()),
            "checked {} engram(s) of '{}' after a parser change, {} rewritten",
            run.checked,
            self.name,
            run.rewritten
        );
        Ok(Some(run))
    }

    /// Read, compare and, where they differ, rewrite the rows at `paths`, the
    /// batch `n` of the run, and note in `rows` how each stands.
    async fn batch<'s>(
        &self,
        paths: &[String],
        n: usize,
        seam: &'s (dyn Fn(ReparseStep) -> ReparseSeam<'s> + Sync),
        rows: &mut HashMap<EngramId, Standing>,
        run: &mut Reparsed,
        report: &mut SyncReport,
    ) -> Result<()> {
        let read = read!(&self.store, derived_rows(self.domain, paths))?;
        seam(ReparseStep::Read(n)).await;
        let mut rewrites = Vec::new();
        for (id, path, compared) in self.compare(read).await? {
            let standing = match compared {
                Compared::Same => Standing::Settled,
                Compared::Differs(rewrite) => {
                    rewrites.push(*rewrite);
                    continue;
                }
                Compared::NoText if self.root.is_some() => {
                    tracing::debug!(
                        domain = self.name,
                        path = path.as_str(),
                        "reparse: an engram without a file is left to the next walk"
                    );
                    Standing::NoFile(path)
                }
                Compared::NoText => {
                    tracing::debug!(
                        domain = self.name,
                        path = path.as_str(),
                        "reparse: an engram without a text keeps its rows"
                    );
                    Standing::Settled
                }
                Compared::Unparsed(error) if self.root.is_some() => {
                    report.failed.push((path, error));
                    Standing::Settled
                }
                Compared::Unparsed(error) => {
                    tracing::debug!(
                        domain = self.name,
                        path = path.as_str(),
                        error,
                        "reparse: an engram that no longer parses keeps its rows"
                    );
                    Standing::Settled
                }
                Compared::Unread(error) => {
                    report.failed.push((path, error));
                    report.unread += 1;
                    Standing::Unread
                }
            };
            rows.insert(id, standing);
        }
        if !rewrites.is_empty() {
            rewrites.sort_unstable_by(|a, b| a.record.path.cmp(&b.record.path));
            let written = self.write(rewrites, report).await?;
            run.rewritten += written.rewritten;
            for (id, outcome) in written.rows {
                let standing = match outcome {
                    Outcome::Written => Standing::Settled,
                    Outcome::MovedOn => Standing::MovedOn,
                    Outcome::Refused(why) => Standing::Refused {
                        why,
                        again: matches!(rows.get(&id), Some(Standing::Refused { .. })),
                    },
                };
                rows.insert(id, standing);
            }
        }
        seam(ReparseStep::Done(n)).await;
        Ok(())
    }

    /// Parse and compare one batch off-thread.
    async fn compare(&self, rows: Vec<DerivedRow>) -> Result<Vec<(EngramId, String, Compared)>> {
        let share = rows.len().div_ceil(CONCURRENCY).max(1);
        let mut rows = VecDeque::from(rows);
        let mut set = JoinSet::new();
        while !rows.is_empty() {
            let part: Vec<DerivedRow> = rows.drain(..share.min(rows.len())).collect();
            let root: Option<PathBuf> = self.root.map(Path::to_path_buf);
            let params = self.chunk_params.clone();
            set.spawn_blocking(move || {
                part.into_iter()
                    .map(|row| {
                        let (id, path) = (row.id, row.record.path.clone());
                        // A parser that panics on one text costs that engram
                        // alone, as in the walk.
                        let compared =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                compare_row(row, root.as_deref(), &params)
                            }))
                            .unwrap_or_else(|_| Compared::Unread("the parse panicked".to_string()));
                        (id, path, compared)
                    })
                    .collect::<Vec<_>>()
            });
        }
        let mut out = Vec::new();
        while let Some(part) = set.join_next().await {
            out.extend(part.map_err(|e| IndexError::db(format!("a reparse task ended: {e}")))?);
        }
        Ok(out)
    }

    /// Rewrite the rows of one batch that differ, in one transaction.
    async fn write(&self, rewrites: Vec<Rewrite>, report: &mut SyncReport) -> Result<Written> {
        let store = self.store.take().await;
        let store = &*store;
        let tx = store.begin().await?;
        match self.write_in(store, rewrites).await {
            Ok(mut written) => {
                tx.commit().await?;
                report.updated += written.rewritten;
                report.changes.append(&mut written.changes);
                Ok(written)
            }
            Err(e) => {
                let _ = tx.rollback().await;
                Err(e)
            }
        }
    }

    async fn write_in(&self, store: &S, rewrites: Vec<Rewrite>) -> Result<Written> {
        check_walker(store, self.domain, self.name, self.walker).await?;
        let mut written = Written::default();
        let mut manifest = false;
        for Rewrite {
            id: read,
            record,
            chunks,
            expected,
        } in rewrites
        {
            let id = match store
                .update_engram_checked(self.domain, &record, &expected)
                .await
            {
                Ok(Some(id)) => id,
                // Deleted, renamed or changed since it was read.
                Ok(None) | Err(IndexError::StaleEdit { .. }) => {
                    tracing::debug!(
                        domain = self.name,
                        path = record.path.as_str(),
                        "reparse: an engram moved on between its read and its write"
                    );
                    written.rows.push((read, Outcome::MovedOn));
                    continue;
                }
                Err(IndexError::Constraint(why)) => {
                    written.rows.push((read, Outcome::Refused(why)));
                    continue;
                }
                Err(e) => return Err(e),
            };
            // Another engram with the same text may have taken the path: the
            // rows are right for it, and the one that was read is elsewhere.
            if id != read {
                written.rows.push((read, Outcome::MovedOn));
            }
            written.rows.push((id, Outcome::Written));
            store.replace_chunks(id, &chunks).await?;
            manifest |= record.path == "MANIFEST.md";
            written.rewritten += 1;
            written.changes.push(PathChange {
                kind: PathChangeKind::Modified,
                path: record.path,
                from: None,
                from_permalink: None,
                permalink: Some(record.permalink),
                checksum: Some(record.stamp.sha256),
            });
        }
        if manifest {
            refresh_tag_aliases(store, self.domain).await?;
        }
        Ok(written)
    }

    /// Bind the domain's unresolved references, in a transaction of its own.
    async fn bind(&self, report: &mut SyncReport) -> Result<()> {
        let store = self.store.take().await;
        let store = &*store;
        let tx = store.begin().await?;
        let result = async {
            check_walker(store, self.domain, self.name, self.walker).await?;
            let relations = store.resolve_pending_relations(self.domain).await?;
            Ok((relations, store.resolve_pending_links(self.domain).await?))
        }
        .await;
        match result {
            Ok((relations, links)) => {
                tx.commit().await?;
                report.relations_resolved += relations;
                report.links_resolved += links;
                Ok(())
            }
            Err(e) => {
                let _ = tx.rollback().await;
                Err(e)
            }
        }
    }

    /// Reparse the Reflection's pages as well, whose titles and sections the
    /// parser's rules cut too. A page is compared from its stored text, and
    /// its chunks by what they say: a fingerprint that moved with the
    /// embedding model is no difference.
    async fn reflections(&self, report: &mut SyncReport) -> Result<()> {
        for stamp in read!(&self.store, list_reflection_stamps(self.domain))? {
            let Some(row) = read!(&self.store, get_reflection(self.domain, &stamp.path))? else {
                continue;
            };
            let held = read!(&self.store, reflection_chunks(self.domain, &stamp.path))?;
            let params = self.chunk_params.clone();
            let page = tokio::task::spawn_blocking(move || compare_page(row, &held, &params))
                .await
                .map_err(|e| IndexError::db(format!("a reparse task ended: {e}")))?;
            if let Some(page) = page {
                self.write_page(page, report).await?;
            }
        }
        Ok(())
    }

    async fn write_page(&self, page: PageRewrite, report: &mut SyncReport) -> Result<()> {
        let store = self.store.take().await;
        let store = &*store;
        let tx = store.begin().await?;
        let result = async {
            check_walker(store, self.domain, self.name, self.walker).await?;
            // Changed or gone since it was read: left to that write.
            let current = store.get_reflection(self.domain, &page.row.path).await?;
            if current.is_none_or(|now| now.sha256 != page.row.sha256) {
                return Ok(false);
            }
            crate::reflection::index_reflection_row(
                store,
                self.domain,
                &page.row,
                self.chunk_params,
            )
            .await?;
            Ok(true)
        }
        .await;
        match result {
            Ok(wrote) => {
                tx.commit().await?;
                if wrote {
                    report.reflection_changes.push(ReflectionPathChange {
                        path: page.row.path,
                        kind: ReflectionPathKind::Changed,
                        checksum: Some(page.row.sha256),
                    });
                }
                Ok(())
            }
            Err(e) => {
                let _ = tx.rollback().await;
                Err(e)
            }
        }
    }

    /// Record the current generation, in a transaction of its own.
    async fn stamp(&self) -> Result<()> {
        let store = self.store.take().await;
        let store = &*store;
        let tx = store.begin().await?;
        let result = async {
            check_walker(store, self.domain, self.name, self.walker).await?;
            store
                .set_parse_generation(self.domain, PARSE_GENERATION)
                .await
        }
        .await;
        match result {
            Ok(()) => tx.commit().await,
            Err(e) => {
                let _ = tx.rollback().await;
                Err(e)
            }
        }
    }
}

/// The paths of `listed` a run still has to compare: the rows it has not
/// settled, and once there are none, those the index refused, a second time.
fn left_to_compare(
    listed: &[(EngramId, String)],
    rows: &mut HashMap<EngramId, Standing>,
) -> Vec<String> {
    let mut paths: Vec<String> = listed
        .iter()
        .filter(|(id, path)| match rows.get(id) {
            None | Some(Standing::MovedOn) => true,
            Some(Standing::NoFile(at)) => at != path,
            Some(Standing::Settled | Standing::Unread | Standing::Refused { .. }) => false,
        })
        .map(|(_, path)| path.clone())
        .collect();
    if paths.is_empty() {
        for (id, path) in listed {
            if let Some(Standing::Refused { again, .. }) = rows.get_mut(id)
                && !*again
            {
                *again = true;
                paths.push(path.clone());
            }
        }
    }
    paths
}

/// How the rewrite of one row came out.
enum Outcome {
    Written,
    /// Not at the path it was read at any more, or with another text.
    MovedOn,
    /// The index refused it (a permalink another row owns), and why.
    Refused(String),
}

/// What one batch's transaction did.
#[derive(Default)]
struct Written {
    rewritten: usize,
    /// How each row of the batch came out.
    rows: Vec<(EngramId, Outcome)>,
    changes: Vec<PathChange>,
}

/// Parse one engram's text and hold the result against its rows. Blocking.
fn compare_row(row: DerivedRow, root: Option<&Path>, params: &ChunkParams) -> Compared {
    let path = row.record.path.as_str();
    let mut stamp = row.record.stamp.clone();
    let record = match root {
        Some(root) => {
            let abs = root.join(path);
            let read = std::fs::metadata(&abs).and_then(|meta| Ok((meta, std::fs::read(&abs)?)));
            let (meta, bytes) = match read {
                Ok(read) => read,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Compared::NoText,
                Err(e) => return Compared::Unread(e.to_string()),
            };
            let sha256 = sha256_hex(&bytes);
            // The row describes the file it was read from, so its stamp
            // stays. A file with other bytes, edited since the walk or
            // without its time and size moving, is indexed as it is now, as
            // a walk that read it would.
            if sha256 != stamp.sha256 {
                stamp = FileStamp {
                    mtime: file_mtime(&meta),
                    size: meta.len(),
                    sha256,
                };
            }
            let Ok(text) = String::from_utf8(bytes) else {
                return Compared::Unparsed("file is not valid UTF-8".to_string());
            };
            match parse_engram(&crystalline_core::to_lf(&text)) {
                Ok(engram) => EngramRecord::from_engram(&engram, path, stamp),
                Err(e) => return Compared::Unparsed(e.to_string()),
            }
        }
        None => {
            let text = &row.record.content;
            // A row whose document is missing reads as an empty one, which
            // parses, to an engram with nothing in it.
            if text.is_empty() && stamp.size > 0 {
                return Compared::NoText;
            }
            match parse_engram(text) {
                Ok(engram) => {
                    let mut record = EngramRecord::from_engram(&engram, path, stamp);
                    record.content = text.clone();
                    record
                }
                Err(e) => return Compared::Unparsed(e.to_string()),
            }
        }
    };
    if record.stamp == row.record.stamp && row.agrees_with(&record) {
        return Compared::Same;
    }
    let chunks = chunk_engram(
        &record.title,
        record.description.as_deref(),
        &record.content,
        params,
    );
    Compared::Differs(Box::new(Rewrite {
        id: row.id,
        record,
        chunks,
        expected: row.record.stamp.sha256,
    }))
}

/// Hold one stored page against what its text gives now; the page to write
/// when they differ. Blocking.
fn compare_page(
    row: ReflectionRow,
    held: &[NewReflectionChunk],
    params: &ChunkParams,
) -> Option<PageRewrite> {
    fn says(c: &NewReflectionChunk) -> (i64, i64, Option<&str>, &str, &str) {
        (
            c.chunk.seq,
            c.section_ord,
            c.section.as_deref(),
            &c.heading,
            &c.chunk.text,
        )
    }
    let title = crystalline_core::reflection::title_of(&row.content, &row.path);
    let chunks = chunk_reflection(&title, &row.content, params);
    if title == row.title && held.iter().map(says).eq(chunks.iter().map(says)) {
        return None;
    }
    Some(PageRewrite {
        row: ReflectionRow { title, ..row },
    })
}

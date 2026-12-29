//! Counting the people who use this server, for the usage metrics (0.42.0).
//!
//! There is a [`Usage`] only while `CRYSTALLINE_METRICS_USAGE` is on. The
//! surfaces tell it that an account did something ([`Usage::acted`]), and one
//! task turns that into metrics and into the rows of `account_use` and
//! `account_day`. How many people were active, and on how many days, is worked
//! out from those rows, so a restart loses nothing and two servers on one
//! database say the same.
//!
//! Only an account is a person. Agents, the machine owner, anonymous readers
//! and share links have none: the callers leave them out, and a name that is
//! no account is dropped here without a trace.
//!
//! A metric says through which program somebody came, never who. The name of a
//! program is free text of the client's, so `program_name` cleans it and
//! hides one that names its own user, and only `NAMES_MAX` names are told
//! apart. No name of an account or a program is logged, at no level, and no
//! error text either, because it could hold one.
//!
//! The database never holds anybody up for this. Every call to it ends after
//! `DATABASE_WAIT`, and after one that failed nothing is written for a
//! minute.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use crystalline_core::metrics::{self, Action, UserCounts};
use crystalline_core::time;
use tokio::sync::{mpsc, watch};
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};
use unicode_normalization::UnicodeNormalization;

use crate::auth_store::{AccountUse, AuthStore, DAY, normalize_account_name};

const MINUTE: i64 = 60;

/// A visit starts with the first activity after a longer break than this.
const VISIT_BREAK: i64 = 30 * MINUTE;

/// How often the row of one account and program is written at most, and how
/// long nothing is written after the database failed.
const WRITE_AGAIN: i64 = MINUTE;

/// How long a row is kept after its last activity.
const KEEP: i64 = 30 * DAY;

/// The periods people are counted for, as they are sent, in seconds.
const PERIODS: [(&str, i64); 4] = [
    ("1h", 60 * MINUTE),
    ("1d", DAY),
    ("7d", 7 * DAY),
    ("30d", KEEP),
];

/// The least number of days of each group of [`UserCounts::frequency`].
const FREQUENCY_FROM: [u32; 4] = [1, 2, 5, 12];

/// How often the people are counted.
const COUNT_EVERY: Duration = Duration::from_secs(5 * 60);

/// How long one call to the database may take, and with it hold the guard of
/// the accounts.
const DATABASE_WAIT: Duration = Duration::from_secs(2);

/// How long the task may go on after the server stops, everything included.
const STOP_WAIT: Duration = Duration::from_secs(2);

/// How many activities may wait for the task. More are dropped.
const QUEUE: usize = 1024;

/// How much of a program's name is looked at. The rest is cut before it
/// waits in the queue.
const RAW_NAME_MAX: usize = 256;

/// How long the cleaned name of a program may be.
const NAME_MAX: usize = 64;

/// How many names of programs are told apart in the metrics, [`RESERVED`]
/// included. The rest is [`OTHER`].
const NAMES_MAX: usize = 20;

/// How many names of programs the rows may hold. It is more than
/// [`NAMES_MAX`], so a program that many people start to use can take the
/// place of one that nobody uses any more, and it is a limit, because a client
/// can send another name with every session.
///
/// [`WEB`] and [`RESERVED`] get their row beyond it.
const STORED_NAMES_MAX: usize = 100;

/// How many letters a word of a display name needs to name a person.
const NAME_LETTERS: usize = 3;

const WEB: &str = "web";
/// Everybody once, whatever they use.
const ANY: &str = "any";
const OTHER: &str = "other";
/// A program that sends no name.
const UNKNOWN: &str = "unknown";
/// The names that always have a place: [`UNKNOWN`], and what a connected
/// Crystalline is called when it does not say which program it speaks for.
const RESERVED: [&str; 2] = [UNKNOWN, "crystalline"];

/// Where somebody came in.
#[derive(Clone, Copy, Debug)]
pub enum Door<'a> {
    /// The web UI.
    Web,
    /// A program, with the name it gives itself.
    Program(Option<&'a str>),
}

/// Unix seconds.
type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Takes what people do and hands it to the task that counts.
pub struct Usage {
    queue: mpsc::Sender<Activity>,
    clock: Clock,
}

impl Usage {
    /// Start to count over `auth` until `shutdown` says so.
    pub fn start(auth: Arc<AuthStore>, shutdown: watch::Receiver<bool>) -> Arc<Usage> {
        Usage::start_with(auth, Arc::new(|| time::now().unix_seconds()), shutdown)
    }

    /// [`Usage::start`] with a clock of Unix seconds a test sets.
    #[cfg(any(test, feature = "testing"))]
    pub fn start_at(
        auth: Arc<AuthStore>,
        clock: impl Fn() -> i64 + Send + Sync + 'static,
        shutdown: watch::Receiver<bool>,
    ) -> Arc<Usage> {
        Usage::start_with(auth, Arc::new(clock), shutdown)
    }

    fn start_with(
        auth: Arc<AuthStore>,
        clock: Clock,
        shutdown: watch::Receiver<bool>,
    ) -> Arc<Usage> {
        let (usage, queue) = Usage::new(clock.clone());
        tokio::spawn(run(Counter::new(auth, clock), queue, shutdown));
        Arc::new(usage)
    }

    fn new(clock: Clock) -> (Usage, mpsc::Receiver<Activity>) {
        let (queue, waiting) = mpsc::channel(QUEUE);
        (Usage { queue, clock }, waiting)
    }

    /// `account` did something that counts. Never waits: when the task is far
    /// behind, or the server stops, this is not counted.
    ///
    /// A name that is no account counts nothing.
    pub fn acted(&self, account: &str, door: Door<'_>, action: Action) {
        self.tell(account, door, Some(action));
    }

    /// `account` is still at work, without a new action: a visit goes on, or
    /// starts again after a break. Never waits, as [`Usage::acted`].
    pub fn still_active(&self, account: &str, door: Door<'_>) {
        self.tell(account, door, None);
    }

    /// Wait for the task to end after the server was told to stop. What
    /// waited then is counted, or `STOP_WAIT` is over.
    pub async fn finished(&self) {
        let _ = timeout(STOP_WAIT, self.queue.closed()).await;
    }

    fn tell(&self, account: &str, door: Door<'_>, action: Option<Action>) {
        if let Some(activity) = Activity::new(account, door, action, (self.clock)()) {
            let _ = self.queue.try_send(activity);
        }
    }
}

/// Remove the rows nobody was active in for 30 days, without counting
/// anybody: what a server with usage off does once at its start, so rows from
/// before the option went off do not stay for good. Newer ones stay, because
/// another server on the same database may still count.
pub async fn forget_old_uses(auth: Arc<AuthStore>) {
    let now = time::now().unix_seconds();
    in_time(auth.prune_account_uses(now - KEEP, now)).await;
}

/// The answer of the database, or `None` when it failed or took too long.
async fn in_time<T>(call: impl Future<Output = Result<T>>) -> Option<T> {
    match timeout(DATABASE_WAIT, call).await {
        Ok(Ok(answer)) => Some(answer),
        Ok(Err(_)) => {
            tracing::debug!("the accounts database could not be used for the usage metrics");
            None
        }
        Err(_) => {
            tracing::debug!("the accounts database took too long for the usage metrics");
            None
        }
    }
}

/// Something an account did.
struct Activity {
    account: String,
    /// `None` for the web UI.
    program: Option<String>,
    action: Option<Action>,
    at: i64,
}

impl Activity {
    /// `None` when `account` cannot be the name of an account.
    fn new(account: &str, door: Door<'_>, action: Option<Action>, at: i64) -> Option<Activity> {
        let program = match door {
            Door::Web => None,
            Door::Program(name) => Some(
                name.unwrap_or_default()
                    .chars()
                    .take(RAW_NAME_MAX)
                    .collect(),
            ),
        };
        Some(Activity {
            account: normalize_account_name(account).ok()?,
            program,
            action,
            at,
        })
    }
}

/// The task: count until the server stops, and what waits then. The end of it
/// is what [`Usage::finished`] sees, because the queue goes with it.
async fn run(
    mut counter: Counter,
    mut queue: mpsc::Receiver<Activity>,
    shutdown: watch::Receiver<bool>,
) {
    let mut stop = shutdown.clone();
    let too_late = async {
        stopped(&mut stop).await;
        sleep(STOP_WAIT).await;
    };
    tokio::select! {
        _ = count_until_stopped(&mut counter, &mut queue, shutdown) => {}
        _ = too_late => {}
    }
}

async fn count_until_stopped(
    counter: &mut Counter,
    queue: &mut mpsc::Receiver<Activity>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut count = interval(COUNT_EVERY);
    count.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = stopped(&mut shutdown) => break,
            // Before the queue, which is never empty on a busy server.
            _ = count.tick() => tokio::select! {
                biased;
                // The next start counts the people again. What waits in the
                // queue would be lost.
                _ = stopped(&mut shutdown) => break,
                _ = counter.count_people() => {}
            },
            activity = queue.recv() => match activity {
                Some(activity) => counter.count(activity).await,
                None => return,
            },
        }
    }
    // What waits already is still counted: the daemon sends the last metrics
    // after this. The queue stays open until then, so its end is the end of
    // the task, and what comes later is not looked at.
    for _ in 0..queue.len() {
        let Ok(activity) = queue.try_recv() else {
            return;
        };
        counter.count(activity).await;
    }
}

/// Ends when the server stops, or when nobody is left to say so.
async fn stopped(shutdown: &mut watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|stop| *stop).await;
}

/// What this server knows about one account in one program.
#[derive(Clone, Copy)]
struct Seen {
    active: i64,
    written: i64,
}

impl Seen {
    /// Whether an activity at `now` belongs to the same visit. A clock that
    /// went back by more than a minute says nothing, and the row decides.
    fn goes_on(&self, now: i64) -> bool {
        (-MINUTE..=VISIT_BREAK).contains(&(now - self.active))
    }
}

/// The state of the task.
struct Counter {
    auth: Arc<AuthStore>,
    clock: Clock,
    /// The accounts seen since the last count, `None` for a name that is
    /// none. Read again after each count, so a new display name is noticed.
    people: HashMap<String, Option<Person>>,
    /// By account and stored name of the program. Only visits that may still
    /// go on are kept, so it is as large as the last half hour, and nothing
    /// stays of a removed account.
    seen: HashMap<(String, String), Seen>,
    /// The names this process counts visits and actions under. It only grows,
    /// up to [`NAMES_MAX`]: a name that made room would still be sent.
    names: BTreeSet<String>,
    /// The last day written per account. Only today's are kept, and only of
    /// people who are in the rows, so nothing stays of a removed account.
    days: HashMap<String, i64>,
    /// Whether [`Counter::names`] was filled from the rows.
    filled: bool,
    /// The names in the rows, up to [`STORED_NAMES_MAX`].
    stored: BTreeSet<String>,
    /// When the database failed last.
    failed_at: Option<i64>,
}

impl Counter {
    fn new(auth: Arc<AuthStore>, clock: Clock) -> Counter {
        Counter {
            auth,
            clock,
            people: HashMap::new(),
            seen: HashMap::new(),
            names: RESERVED.map(String::from).into(),
            days: HashMap::new(),
            filled: false,
            stored: BTreeSet::new(),
            failed_at: None,
        }
    }

    /// Count one activity.
    async fn count(&mut self, activity: Activity) {
        let Activity {
            account,
            program,
            action,
            at,
        } = activity;
        let program = match (self.person(&account, at).await, program) {
            (None, _) => return,
            (Some(_), None) => WEB.to_string(),
            (Some(person), Some(raw)) => program_name(&raw, person),
        };
        let access = self.access(&program);
        if let Some(action) = action {
            metrics::user_action(action, &access);
        }
        let stored = self.stored_name(program);
        if self.note(&account, stored, at).await {
            metrics::user_visit(&access);
        }
        self.note_day(account, at).await;
    }

    /// The account of that name. `None` when there is none, and when the
    /// database does not say: without the names of a person the name of the
    /// program could be theirs.
    async fn person(&mut self, account: &str, now: i64) -> Option<&Person> {
        if !self.people.contains_key(account) {
            if self.paused(now) {
                return None;
            }
            let auth = Arc::clone(&self.auth);
            let found = in_time(auth.account_displays([account])).await;
            let mut found = self.answered(found, now)?;
            let person = found
                .remove(account)
                .map(|display| Person::new(account, display.as_deref()));
            self.people.insert(account.to_string(), person);
        }
        self.people.get(account)?.as_ref()
    }

    /// Keep that `account` was active, in the row too when it is due; true
    /// when a visit starts.
    async fn note(&mut self, account: &str, program: String, now: i64) -> bool {
        let key = (account.to_string(), program);
        let seen = self.seen.get_mut(&key).filter(|seen| seen.goes_on(now));
        let goes_on = seen.is_some();
        if let Some(seen) = seen {
            seen.active = seen.active.max(now);
        }
        if let Some(seen) = self.seen.get(&key)
            && (now - seen.written).abs() < WRITE_AGAIN
        {
            return false;
        }
        if self.paused(now) {
            return false;
        }
        // The row can be a minute behind what is known here.
        let visit_before = if goes_on { i64::MIN } else { now - VISIT_BREAK };
        let auth = Arc::clone(&self.auth);
        let noted = in_time(auth.note_account_use(&key.0, &key.1, now, visit_before)).await;
        // Without an answer nothing is kept, so the next activity asks again
        // and a visit is counted then. One is missed: when the time ran out
        // here and Postgres wrote the row all the same, the next activity
        // finds the visit in it and does not count it.
        let Some(visit) = self.answered(noted, now) else {
            return false;
        };
        // The visit goes on and still there was no row: the account was
        // removed and made again, and the new one was not here today yet.
        if visit && goes_on {
            self.days.remove(&key.0);
        }
        self.seen.insert(
            key,
            Seen {
                active: now,
                written: now,
            },
        );
        visit
    }

    /// Keep that `account` was there on the day of `now`. The database is
    /// asked once a day, and again with the next activity after it failed.
    async fn note_day(&mut self, account: String, now: i64) {
        let day = now.div_euclid(DAY);
        if self.days.get(&account) == Some(&day) || self.paused(now) {
            return;
        }
        let auth = Arc::clone(&self.auth);
        let noted = in_time(auth.note_account_day(&account, day)).await;
        if self.answered(noted, now).is_some() {
            self.days.insert(account, day);
        }
    }

    /// Count the people from the rows, and remove the old rows. When the
    /// rows cannot be read, the metrics keep the last counts for a while.
    async fn count_people(&mut self) {
        let now = (self.clock)();
        let today = now.div_euclid(DAY);
        self.seen.retain(|_, seen| seen.goes_on(now));
        self.days.retain(|_, day| *day == today);
        let since = now - KEEP;
        let auth = Arc::clone(&self.auth);
        let uses = in_time(auth.account_uses(since)).await;
        let Some(uses) = self.answered(uses, now) else {
            return;
        };
        // An account without a use was removed. A new one of its name that
        // came back through another program has a use, so it keeps the day of
        // the old one, and today can be missing for it.
        let here: HashSet<&str> = uses.iter().map(|used| &*used.account).collect();
        self.days
            .retain(|account, _| here.contains(account.as_str()));
        // Today and the 29 days before it.
        let days = in_time(auth.account_days(today - KEEP / DAY + 1..=today)).await;
        let Some(days) = self.answered(days, now) else {
            return;
        };
        let accounts = in_time(auth.enabled_account_count()).await;
        let Some(accounts) = self.answered(accounts, now) else {
            return;
        };
        let names = top_names(&uses);
        metrics::user_counts(people_counts(&uses, &names, now, accounts, &days));
        if !self.filled {
            self.filled = true;
            for name in names {
                if self.names.len() < NAMES_MAX {
                    self.names.insert(name.to_string());
                }
            }
        }
        self.stored = uses.into_iter().map(|used| used.program).collect();
        self.people.clear();
        let pruned = in_time(auth.prune_account_uses(since, now)).await;
        self.answered(pruned, now);
    }

    /// The name visits and actions are sent under.
    fn access(&mut self, program: &str) -> String {
        let known = program == WEB
            || self.names.contains(program)
            || (program != OTHER
                && self.names.len() < NAMES_MAX
                && self.names.insert(program.to_string()));
        if known { program } else { OTHER }.to_string()
    }

    /// The name the row gets.
    fn stored_name(&mut self, program: String) -> String {
        if self.stored.contains(&program) {
            return program;
        }
        let always = program == WEB || RESERVED.contains(&program.as_str());
        if !always && self.stored.len() >= STORED_NAMES_MAX {
            return OTHER.to_string();
        }
        self.stored.insert(program.clone());
        program
    }

    /// Remember when the database did not answer.
    fn answered<T>(&mut self, answer: Option<T>, now: i64) -> Option<T> {
        self.failed_at = answer.is_none().then_some(now);
        answer
    }

    /// Whether the database failed less than a minute ago. A database that
    /// hangs would otherwise hold the guard of the accounts for one person
    /// after the other.
    fn paused(&self, now: i64) -> bool {
        self.failed_at
            .is_some_and(|failed| (now - failed).abs() < WRITE_AGAIN)
    }
}

/// The names of an account, in the [`words`] a program is compared with.
struct Person {
    /// The login as a whole, and without what stands around it in an address
    /// or behind a Windows domain. A program has these words side by side.
    logins: Vec<Vec<String>>,
    /// Words that name the person on their own: each longer one of the
    /// display name, and every name written together.
    alone: Vec<String>,
}

impl Person {
    fn new(login: &str, display: Option<&str>) -> Person {
        let before_at = login.split('@').next().unwrap_or_default();
        let without_domain = before_at.rsplit('\\').next().unwrap_or_default();
        let mut logins: Vec<_> = [login, before_at, without_domain]
            .into_iter()
            .flat_map(|name| [words(name), words(&without_apostrophes(name))])
            .collect();
        logins.retain(|login| !login.is_empty());
        let display = display.unwrap_or_default();
        let mut alone = words(display);
        let together = alone.concat();
        alone.extend(words(&without_apostrophes(display)));
        alone.retain(|word| word.chars().filter(|c| c.is_alphabetic()).count() >= NAME_LETTERS);
        alone.push(together);
        alone.extend(logins.iter().map(|login| login.concat()));
        Person { logins, alone }
    }

    /// Whether `program` holds a name of this person.
    fn is_in(&self, program: &str) -> bool {
        let program = words(program);
        program.iter().any(|word| self.alone.contains(word))
            || self
                .logins
                .iter()
                .any(|login| program.windows(login.len()).any(|run| run == login))
    }
}

/// Lowercase, split at everything that is no letter or digit.
fn words(name: &str) -> Vec<String> {
    // One character for a letter with its accent, however it was written.
    let name = name.nfc().collect::<String>().to_lowercase();
    name.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(String::from)
        .collect()
}

/// `O'Brien` as `OBrien`. A name is looked for in both ways, because a
/// program can be called `obrien-bot` as well as `o-brien-bot`.
fn without_apostrophes(name: &str) -> String {
    name.replace(['\'', '\u{2019}'], "")
}

/// What a program calls itself, without its version.
fn without_version(name: &str) -> &str {
    name.split('/').next().unwrap_or_default()
}

/// Lowercase, only `a-z`, `0-9`, `.`, `_` and `-`.
fn folded(name: &str) -> String {
    name.trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_whitespace() { '-' } else { c })
        .filter(|c| matches!(c, 'a'..='z' | '0'..='9' | '.' | '_' | '-'))
        .collect()
}

/// The name of the program `person` uses, from what it calls itself.
///
/// It is [`OTHER`] when it holds the login of the person, one longer word of
/// the display name, or one of these names written together, and when it would
/// look like a value of ours. A name with a letter outside `a` to `z` is
/// [`OTHER`] too, because without that letter it could still be read as a
/// name.
///
/// This hides more than it must: for a person called like a program, that
/// program is [`OTHER`]. And it does not notice another spelling of a name,
/// such as `joerg` for Jörg, or a name written together with something else,
/// such as `adabot` or `ada2` for `ada`.
fn program_name(raw: &str, person: &Person) -> String {
    let raw = without_version(raw);
    if raw.nfc().any(|c| c.is_alphabetic() && !c.is_ascii()) {
        return OTHER.to_string();
    }
    let mut name = folded(raw);
    if name.is_empty() {
        return UNKNOWN.to_string();
    }
    // The cleaned name too: it can put together what a sign kept apart.
    let is_theirs = person.is_in(raw) || person.is_in(&name);
    if is_theirs || [WEB, ANY, OTHER].contains(&name.as_str()) {
        return OTHER.to_string();
    }
    name.truncate(NAME_MAX);
    name
}

/// The names of programs that are told apart: [`RESERVED`], then the ones
/// most people use, then by name. Two servers get the same ones from the same
/// rows.
fn top_names(uses: &[AccountUse]) -> BTreeSet<&str> {
    let mut people: BTreeMap<&str, usize> = BTreeMap::new();
    for used in uses {
        let name = used.program.as_str();
        if name != WEB && name != OTHER && !RESERVED.contains(&name) {
            *people.entry(name).or_default() += 1;
        }
    }
    let mut names: Vec<(&str, usize)> = people.into_iter().collect();
    names.sort_by_key(|(name, people)| (Reverse(*people), *name));
    let names = names.into_iter().map(|(name, _)| name);
    RESERVED.into_iter().chain(names).take(NAMES_MAX).collect()
}

/// The counts as they are sent. Between the reads an account can go, so the
/// people that were active are the least number of accounts.
///
/// The groups of `frequency` add up to the people active in 30 days, but for
/// a few: `active` looks at 30 times 24 hours and so at a part of one more
/// day, somebody can come between the reads, and a day that could not be
/// written is missing until the next activity.
fn people_counts(
    uses: &[AccountUse],
    names: &BTreeSet<&str>,
    now: i64,
    accounts: u64,
    days: &[u32],
) -> UserCounts {
    let active = active_people(uses, names, now);
    let people = active.iter().map(|(_, _, people)| *people).max();
    let frequency = frequency(days);
    UserCounts {
        accounts: accounts
            .max(people.unwrap_or_default())
            .max(frequency.iter().sum()),
        active,
        frequency,
    }
}

/// How many people were there on how many days, by [`FREQUENCY_FROM`].
fn frequency(days: &[u32]) -> [u64; 4] {
    let mut groups = [0; 4];
    for days in days {
        if let Some(group) = FREQUENCY_FROM.iter().rposition(|from| days >= from) {
            groups[group] += 1;
        }
    }
    groups
}

/// How many people were active in each period, through each program and at
/// all. A program of the last 30 days has all four periods, with a 0 where
/// nobody came.
fn active_people(
    uses: &[AccountUse],
    names: &BTreeSet<&str>,
    now: i64,
) -> Vec<(&'static str, String, u64)> {
    let mut last: BTreeMap<&str, HashMap<&str, i64>> = BTreeMap::from([(ANY, HashMap::new())]);
    for used in uses {
        let name = used.program.as_str();
        let access = if name == WEB || names.contains(name) {
            name
        } else {
            OTHER
        };
        for access in [access, ANY] {
            let people = last.entry(access).or_default();
            let at = people.entry(&used.account).or_insert(i64::MIN);
            *at = used.last_active_at.max(*at);
        }
    }
    let mut active = Vec::new();
    for (access, people) in last {
        for (period, seconds) in PERIODS {
            let count = people.values().filter(|at| **at >= now - seconds).count();
            active.push((period, access.to_string(), count as u64));
        }
    }
    active
}

#[cfg(test)]
mod tests;

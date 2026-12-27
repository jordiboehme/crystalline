use std::sync::atomic::{AtomicI64, Ordering};

use crystalline_core::metrics::Options;
use crystalline_core::metrics::testing::{Point, Recording, record_all};

use super::*;
use crate::auth_store::{AgentLoops, Role, test_backend, test_store};

/// Any time, as Unix seconds: 8 in the morning in UTC.
const START: i64 = 1_800_000_000;
const HOUR: i64 = 60 * MINUTE;

const ACTIVE: &str = "crystalline.users.active";
const FREQUENCY: &str = "crystalline.users.frequency";
const VISITS: &str = "crystalline.users.visits";
const ACTIONS: &str = "crystalline.users.actions";
const ACCOUNTS: &str = "crystalline.users.accounts";

const GLEAN: Door<'static> = Door::Program(Some("Glean/4.2"));

fn record() -> Recording {
    record_all(Options { domains: false })
}

/// A server that counts, with a clock the test moves. The test does what the
/// task does, one step at a time.
struct Server {
    counter: Counter,
    usage: Usage,
    queue: mpsc::Receiver<Activity>,
    clock: Arc<AtomicI64>,
}

impl Server {
    async fn start(auth: &Arc<AuthStore>) -> Server {
        let clock = Arc::new(AtomicI64::new(START));
        let read = {
            let clock = clock.clone();
            Arc::new(move || clock.load(Ordering::Relaxed))
        };
        let (usage, queue) = Usage::new(read.clone());
        let mut server = Server {
            counter: Counter::new(auth.clone(), read),
            usage,
            queue,
            clock,
        };
        server.counter.count_people().await;
        server
    }

    fn at(&self, now: i64) {
        self.clock.store(now, Ordering::Relaxed);
    }

    async fn work(&mut self) {
        while let Ok(activity) = self.queue.try_recv() {
            self.counter.count(activity).await;
        }
    }

    async fn read(&mut self, account: &str, door: Door<'_>) {
        self.usage.acted(account, door, Action::Read);
        self.work().await;
    }

    async fn count_at(&mut self, now: i64) {
        self.at(now);
        self.counter.count_people().await;
    }
}

async fn store_with(names: &[&str]) -> (Arc<AuthStore>, crate::auth_store::TestGuard) {
    let (store, guard) = test_store().await;
    add(&store, names).await;
    (Arc::new(store), guard)
}

async fn add(store: &AuthStore, names: &[&str]) {
    for name in names {
        store
            .add_user(name, name, None, Role::Editor, "pw12345678")
            .await
            .unwrap();
    }
}

/// How many times a counter was told, by the `access` of each.
fn told(recording: &Recording, metric: &str) -> BTreeMap<String, usize> {
    let mut told = BTreeMap::new();
    for point in recording.points(metric) {
        assert_eq!(point.value, 1.0);
        let (_, access) = point
            .tags
            .into_iter()
            .find(|(k, _)| *k == "access")
            .unwrap();
        *told.entry(access).or_default() += 1;
    }
    told
}

fn times(expected: &[(&str, usize)]) -> BTreeMap<String, usize> {
    expected.iter().map(|(k, n)| (k.to_string(), *n)).collect()
}

/// The people of each access in the four periods, shortest first.
fn active(recording: &Recording) -> BTreeMap<String, [f64; 4]> {
    let mut active: BTreeMap<String, [f64; 4]> = BTreeMap::new();
    for point in recording.points(ACTIVE) {
        let [(_, period), (_, access)] = point.tags.try_into().unwrap();
        let at = PERIODS.iter().position(|(p, _)| *p == period).unwrap();
        active.entry(access).or_insert([-1.0; 4])[at] = point.value;
    }
    active
}

/// The people who came on 1, 2 to 4, 5 to 11 and 12 to 30 days.
fn frequency(recording: &Recording) -> [f64; 4] {
    let points = recording.points(FREQUENCY);
    assert_eq!(points.len(), 4, "always all four");
    ["1", "2-4", "5-11", "12-30"].map(|days| {
        let of_these = |point: &&Point| point.tags == [("days", days.to_string())];
        points.iter().find(of_these).unwrap().value
    })
}

fn people(expected: &[(&str, [f64; 4])]) -> BTreeMap<String, [f64; 4]> {
    expected.iter().map(|(k, n)| (k.to_string(), *n)).collect()
}

fn named(raw: &str, login: &str, display: &str) -> String {
    program_name(raw, &Person::new(login, Some(display)))
}

#[test]
fn a_program_name_is_cleaned() {
    let long = "x".repeat(70);
    for (raw, expected) in [
        ("Claude Code/2.1", "claude-code"),
        ("Glean", "glean"),
        ("  my.tool_1 / beta", "my.tool_1"),
        ("tool \u{1f980}(dev)", "tool-dev"),
        ("mail@host:80\n", "mailhost80"),
        ("", "unknown"),
        ("/2.1", "unknown"),
        ("\u{1f980}", "unknown"),
        ("unknown", "unknown"),
        ("crystalline", "crystalline"),
        ("Web", "other"),
        ("any", "other"),
        ("other", "other"),
        (&long, &long[..64]),
    ] {
        assert_eq!(named(raw, "zoe", "Zoe"), expected, "{raw:?}");
    }
}

/// A program that calls itself like its user would put a name into a tag.
#[test]
fn a_program_named_like_its_user_is_other() {
    for (raw, login, display) in [
        ("ada", "ada", ""),
        ("Ada/1.0", "ada", ""),
        ("ada-bot", "ada", ""),
        ("the_ada.bot", "ada", ""),
        ("claude-code", "code", ""),
        ("ada", "ada@example.com", ""),
        ("ada-lovelace-cli", "ada.lovelace", ""),
        ("Ada Lovelace", "al", "Ada Lovelace"),
        ("mcp-ada-lovelace", "al", "Ada Lovelace"),
        ("ada_lovelace", "al", "Ada Lovelace / Team"),
        (&format!("{}-lovelace", "x".repeat(60)), "lovelace", ""),
        // Every character that is no letter or digit is a border.
        ("Claude (ada@example.com)", "ada", "Ada"),
        ("ada@corp.com", "ada@example.com", "Ada"),
        ("ada.lovelace@corp.com", "al", "Ada Lovelace"),
        ("claude:ada", "ada", "Ada"),
        ("claude:al", "al", ""),
        ("claude+ada", "ada@example.com", ""),
        ("ada", "corp\\ada", ""),
        ("corp\\ada", "corp\\ada", ""),
        // One name of the person is enough, in any order.
        ("ada-lovelace", "al", "Lovelace, Ada"),
        ("ada-lovelace", "al", "Team/Ada Lovelace"),
        ("ada-bot", "al", "Ada Lovelace"),
        ("lovelace", "al", "Ada Lovelace"),
        // Written together.
        ("adalovelace", "al", "Ada Lovelace"),
        ("AdaLovelace-cli", "ada.lovelace", ""),
        ("claude lixu", "x1", "Li Xu"),
        ("a:da", "ada", ""),
        // With an apostrophe, straight or curly, and without it.
        ("obrien-bot", "x1", "Conan O'Brien"),
        ("obrien-bot", "x1", "Conan O\u{2019}Brien"),
        ("O'Brien/1.0", "x1", "Conan O\u{2019}Brien"),
        ("o brien", "x1", "Conan O'Brien"),
        ("conan-obrien", "conan.o'brien", ""),
        ("Ada's tool", "ada", ""),
        ("ada\u{2019}s-tool", "x1", "Ada Lovelace"),
        // Letters a tag would drop.
        ("j\u{f6}rg-bot", "x1", "J\u{f6}rg"),
        ("jo\u{308}rg-bot", "x1", "J\u{f6}rg"),
        ("j\u{f6}rg-bot", "x1", "Jo\u{308}rg"),
        ("\u{4e2d}", "x1", "\u{4e2d}"),
        ("caf\u{e9}", "x1", ""),
        // The price: a person called like a program.
        ("claude-code", "cd", "Claude Dupont"),
    ] {
        assert_eq!(named(raw, login, display), "other", "{raw} of {login}");
    }
}

#[test]
fn a_program_that_is_not_named_like_its_user_keeps_its_name() {
    for (raw, login, display, expected) in [
        ("claude-code", "ada", "Ada", "claude-code"),
        ("adapter", "ada", "Ada", "adapter"),
        ("claude-code", "\u{4e2d}", "\u{4e2d}", "claude-code"),
        ("claude-code", "---", "-", "claude-code"),
        // What comes after the `@` is the same for everybody there.
        ("corp-tool.com", "ada@corp.com", "Ada", "corp-tool.com"),
        // Short words are in many names.
        ("de-tool", "x1", "Ada de Lovelace", "de-tool"),
        ("Claude Code/2.1 (caf\u{e9})", "ada", "Ada", "claude-code"),
        ("glean", "ada", "Ada Lovelace", "glean"),
        ("", "ada", "Ada Lovelace", "unknown"),
        ("crystalline", "ada", "Ada Lovelace", "crystalline"),
        // Another spelling is not noticed.
        ("joerg-bot", "x1", "J\u{f6}rg", "joerg-bot"),
        // Nor is a name written together with something else.
        ("adabot", "ada", "Ada", "adabot"),
        ("ada2", "ada", "Ada", "ada2"),
    ] {
        assert_eq!(named(raw, login, display), expected, "{raw} of {login}");
    }
}

/// The name of the person is looked up, the display name too.
#[tokio::test]
async fn the_names_of_the_account_are_read() {
    let recording = record();
    let (store, _guard) = store_with(&["ada"]).await;
    store
        .add_user("al", "Grace Hopper", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    let mut server = Server::start(&store).await;
    server.read("Ada", Door::Program(Some("ada-bot"))).await;
    server.read("al", Door::Program(Some("grace-hopper"))).await;
    server.read("al", Door::Program(Some("ada-bot"))).await;
    server.read("al", Door::Program(Some("hopper"))).await;
    assert_eq!(
        told(&recording, ACTIONS),
        times(&[("ada-bot", 1), ("other", 3)])
    );
    let stored = store.account_uses(0).await.unwrap();
    let stored: Vec<_> = stored.iter().map(|u| (&*u.account, &*u.program)).collect();
    assert_eq!(
        stored,
        [("ada", "other"), ("al", "ada-bot"), ("al", "other")]
    );
}

#[tokio::test]
async fn a_person_over_two_programs_is_one_person() {
    let recording = record();
    let (store, _guard) = store_with(&["ada", "bob"]).await;
    let mut server = Server::start(&store).await;
    let any = |n: f64| people(&[("any", [n; 4])]);
    assert_eq!(active(&recording), any(0.0), "nobody came yet");
    server.read("ada", Door::Web).await;
    server.read("ada", GLEAN).await;
    server.count_at(START).await;
    let one = [1.0; 4];
    assert_eq!(
        active(&recording),
        people(&[("any", one), ("glean", one), ("web", one)])
    );
    assert_eq!(told(&recording, VISITS), times(&[("glean", 1), ("web", 1)]));
    assert_eq!(recording.points(ACCOUNTS)[0].value, 2.0);
    let actions = recording.points(ACTIONS);
    assert_eq!(
        actions[0].tags,
        [("action", "read".into()), ("access", "web".into())]
    );
}

#[tokio::test]
async fn people_are_counted_in_four_periods() {
    let recording = record();
    let (store, _guard) = store_with(&["ada"]).await;
    let mut server = Server::start(&store).await;
    server.read("ada", Door::Web).await;
    for (later, expected) in [
        (59 * MINUTE, [1.0, 1.0, 1.0, 1.0]),
        (2 * HOUR, [0.0, 1.0, 1.0, 1.0]),
        (2 * DAY, [0.0, 0.0, 1.0, 1.0]),
        (20 * DAY, [0.0, 0.0, 0.0, 1.0]),
    ] {
        server.count_at(START + later).await;
        let both = people(&[("any", expected), ("web", expected)]);
        assert_eq!(active(&recording), both, "{later}");
    }
    server.count_at(START + 31 * DAY).await;
    assert_eq!(active(&recording), people(&[("any", [0.0; 4])]));
    assert_eq!(
        store.prune_account_uses(i64::MAX, START).await.unwrap(),
        0,
        "pruned"
    );
}

#[tokio::test]
async fn a_visit_starts_after_a_break() {
    let recording = record();
    let (store, _guard) = store_with(&["ada"]).await;
    let mut server = Server::start(&store).await;
    let visits = || recording.points(VISITS).len();
    server.read("ada", Door::Web).await;
    assert_eq!(visits(), 1);
    let mut now = START + 29 * MINUTE;
    server.at(now);
    server.read("ada", Door::Web).await;
    assert_eq!(visits(), 1, "after 29 minutes");
    // Not written, because the row was just now, but the visit goes on.
    now += 59;
    server.at(now);
    server.read("ada", Door::Web).await;
    now += 29 * MINUTE + 30;
    server.at(now);
    server.read("ada", Door::Web).await;
    assert_eq!(visits(), 1, "the break counts from the last activity");
    now += 31 * MINUTE;
    server.at(now);
    server.read("ada", Door::Web).await;
    assert_eq!(visits(), 2, "after 31 minutes");
}

/// Going on with the work keeps a visit alive, and starts one after a break.
/// It is no action.
#[tokio::test]
async fn staying_active_is_no_action() {
    let recording = record();
    let (store, _guard) = store_with(&["ada"]).await;
    let mut server = Server::start(&store).await;
    server.read("ada", Door::Web).await;
    for minutes in [20, 40] {
        server.at(START + minutes * MINUTE);
        server.usage.still_active("ada", Door::Web);
        server.work().await;
    }
    server.at(START + 60 * MINUTE);
    server.read("ada", Door::Web).await;
    assert_eq!(recording.points(VISITS).len(), 1);
    assert_eq!(recording.points(ACTIONS).len(), 2);
    server.at(START + 100 * MINUTE);
    server.usage.still_active("ada", Door::Web);
    server.work().await;
    assert_eq!(recording.points(VISITS).len(), 2);
    assert_eq!(recording.points(ACTIONS).len(), 2);
}

#[tokio::test]
async fn many_actions_in_a_minute_write_one_row_once() {
    let recording = record();
    let (store, _guard) = store_with(&["ada"]).await;
    let mut server = Server::start(&store).await;
    let before = store.calls();
    for second in 0..100 {
        server.at(START + second * 59 / 99);
        server.read("ada", Door::Web).await;
    }
    assert_eq!(store.calls() - before, 3, "who it is, the row and the day");
    assert_eq!(recording.points(ACTIONS).len(), 100);
    let row = |at| AccountUse {
        account: "ada".into(),
        program: "web".into(),
        last_active_at: at,
        last_visit_at: START,
    };
    assert_eq!(store.account_uses(0).await.unwrap(), [row(START)]);
    server.at(START + MINUTE);
    server.read("ada", Door::Web).await;
    assert_eq!(store.account_uses(0).await.unwrap(), [row(START + MINUTE)]);
}

#[tokio::test]
async fn a_restart_keeps_the_counts_and_starts_no_visit() {
    let recording = record();
    let (store, _guard) = store_with(&["ada"]).await;
    let mut server = Server::start(&store).await;
    server.read("ada", GLEAN).await;
    drop(server);
    let mut server = Server::start(&store).await;
    let one = [1.0; 4];
    assert_eq!(active(&recording), people(&[("any", one), ("glean", one)]));
    server.at(START + 10 * MINUTE);
    server.read("ada", GLEAN).await;
    assert_eq!(recording.points(VISITS).len(), 1);
}

#[tokio::test]
async fn two_servers_on_one_database_say_the_same() {
    let recording = record();
    let (store, guard) = store_with(&["ada", "bob"]).await;
    let mut one = Server::start(&store).await;
    let mut two = Server::start(&Arc::new(guard.second().await)).await;
    one.read("ada", Door::Web).await;
    two.read("ada", Door::Web).await;
    two.read("bob", GLEAN).await;
    one.count_at(START).await;
    let first = active(&recording);
    two.count_at(START).await;
    assert_eq!(active(&recording), first);
    assert_eq!(first["any"], [2.0; 4]);
    assert_eq!(told(&recording, VISITS), times(&[("glean", 1), ("web", 1)]));
}

/// `acted` is no async function, so all it could do is block, and the queue
/// is never read here.
#[test]
fn a_full_queue_drops_what_comes() {
    let (usage, mut queue) = Usage::new(Arc::new(|| START));
    for n in 0..QUEUE + 10 {
        usage.acted(&format!("p{n}"), Door::Web, Action::Read);
    }
    let mut kept = 0;
    while let Ok(activity) = queue.try_recv() {
        assert_eq!(activity.account, format!("p{kept}"));
        kept += 1;
    }
    assert_eq!(kept, QUEUE);
}

/// Agents, the machine owner and a removed account are no people.
#[tokio::test]
async fn a_name_that_is_no_account_counts_nothing() {
    let recording = record();
    let (store, _guard) = store_with(&["ada", "gone"]).await;
    store
        .add_agent("nightly", None, AgentLoops::Both, "cli", "", 86_400)
        .await
        .unwrap();
    store.remove_user("gone").await.unwrap();
    let mut server = Server::start(&store).await;
    let nobody = [
        "nightly",
        "gone",
        crate::OWNER_IDENTITY_NAME,
        "",
        "two words",
    ];
    for name in nobody {
        server.read(name, Door::Web).await;
        server.read(name, GLEAN).await;
    }
    assert_eq!(recording.points(ACTIONS), []);
    assert_eq!(recording.points(VISITS), []);
    assert_eq!(store.account_uses(0).await.unwrap(), []);
    server.count_at(START).await;
    assert_eq!(active(&recording), people(&[("any", [0.0; 4])]));
}

#[tokio::test]
async fn a_disabled_account_is_not_active() {
    let recording = record();
    let (store, _guard) = store_with(&["ada", "bob"]).await;
    let mut server = Server::start(&store).await;
    server.read("ada", Door::Web).await;
    server.read("bob", Door::Web).await;
    store.set_disabled("bob", true).await.unwrap();
    server.count_at(START).await;
    assert_eq!(active(&recording)["any"], [1.0; 4]);
    assert_eq!(recording.points(ACCOUNTS)[0].value, 1.0);
}

/// A running server tells the first names apart. The counts, and the next
/// server, take the names most people use.
#[tokio::test]
async fn twenty_names_are_told_apart() {
    let recording = record();
    let (store, _guard) = store_with(&["ada", "bob"]).await;
    let mut server = Server::start(&store).await;
    for n in 10..40 {
        let program = format!("tool{n}");
        server.read("ada", Door::Program(Some(&program))).await;
    }
    server.read("ada", Door::Program(None)).await;
    server.read("ada", Door::Program(Some("crystalline"))).await;
    server.read("bob", Door::Program(Some("tool39"))).await;
    server.read("bob", Door::Web).await;
    let mut expected: Vec<String> = (10..28).map(|n| format!("tool{n}")).collect();
    expected.extend(["unknown", "crystalline", "other", "web"].map(String::from));
    expected.sort();
    let names = |told: BTreeMap<String, usize>| told.into_keys().collect::<Vec<_>>();
    assert_eq!(names(told(&recording, ACTIONS)), expected);
    assert_eq!(told(&recording, ACTIONS)["other"], 13);

    server.count_at(START).await;
    let first = active(&recording);
    assert_eq!(recording.points(ACTIVE).len(), 92, "the most there can be");
    assert_eq!(first["tool39"], [2.0; 4], "two people use it");
    assert!(first.contains_key("tool26") && !first.contains_key("tool27"));
    assert_eq!(first["other"], [1.0; 4], "one person, over many programs");

    drop(recording);
    let recording = record();
    let mut server = Server::start(&store).await;
    server.read("ada", Door::Program(Some("tool39"))).await;
    server.read("ada", Door::Program(Some("tool27"))).await;
    assert_eq!(
        told(&recording, ACTIONS),
        times(&[("other", 1), ("tool39", 1)])
    );
}

/// A client that sends another name each time cannot fill the table.
#[tokio::test]
async fn the_rows_hold_a_limited_number_of_names() {
    let (store, _guard) = store_with(&["ada"]).await;
    let mut server = Server::start(&store).await;
    for n in 0..STORED_NAMES_MAX + 20 {
        let program = format!("run{n}");
        server.read("ada", Door::Program(Some(&program))).await;
        if n % 50 == 0 {
            server.count_at(START).await;
        }
    }
    let mut expected = vec![OTHER, WEB];
    expected.extend(RESERVED);
    server.read("ada", Door::Web).await;
    server.read("ada", Door::Program(None)).await;
    server.read("ada", Door::Program(Some("crystalline"))).await;
    let uses = store.account_uses(0).await.unwrap();
    let names: BTreeSet<&str> = uses.iter().map(|used| &*used.program).collect();
    for name in &expected {
        assert!(names.contains(name), "{name}");
    }
    assert_eq!(names.len(), STORED_NAMES_MAX + expected.len());
}

/// What is kept in memory is as large as the last half hour, and a removed
/// account that is made again starts anew.
#[tokio::test]
async fn nothing_is_kept_of_a_visit_that_ended() {
    let recording = record();
    let (store, _guard) = store_with(&["ada", "bob"]).await;
    let mut server = Server::start(&store).await;
    server.read("ada", Door::Web).await;
    server.read("bob", Door::Web).await;
    store.remove_user("ada").await.unwrap();
    server.count_at(START + 5 * MINUTE).await;
    server.read("ada", Door::Web).await;
    assert_eq!(recording.points(ACTIONS).len(), 2, "the account is gone");
    add(&store, &["ada"]).await;
    server.count_at(START + 10 * MINUTE).await;
    server.read("ada", Door::Web).await;
    assert_eq!(recording.points(VISITS).len(), 3);
    assert_eq!(server.counter.seen.len(), 2);
    let mut of: Vec<&String> = server.counter.days.keys().collect();
    of.sort();
    assert_eq!(of, ["ada", "bob"]);

    server.count_at(START + 41 * MINUTE).await;
    assert!(server.counter.seen.is_empty());
    assert!(server.counter.people.is_empty());
    store.remove_user("ada").await.unwrap();
    server.count_at(START + 46 * MINUTE).await;
    let of: Vec<&String> = server.counter.days.keys().collect();
    assert_eq!(of, ["bob"], "a removed account is forgotten");
    server.count_at(START + DAY).await;
    assert!(server.counter.days.is_empty(), "yesterday is forgotten");
}

/// A clock that jumps back starts no visit and writes no row back, and the
/// row is still written only once a minute.
#[tokio::test]
async fn a_clock_that_jumps_back_starts_no_visit() {
    let recording = record();
    let (store, _guard) = store_with(&["ada"]).await;
    let mut server = Server::start(&store).await;
    server.read("ada", Door::Web).await;
    for back in [30, 10 * MINUTE, DAY] {
        server.at(START - back);
        server.read("ada", Door::Web).await;
        let before = store.calls();
        server.read("ada", Door::Web).await;
        assert_eq!(store.calls(), before);
    }
    server.count_at(START - DAY).await;
    server.read("ada", Door::Web).await;
    assert_eq!(recording.points(VISITS).len(), 1);
    let row = store.account_uses(0).await.unwrap().remove(0);
    assert_eq!((row.last_active_at, row.last_visit_at), (START, START));
    assert_eq!(active(&recording)["web"], [1.0; 4], "it counts as active");
}

/// A database that hangs holds the accounts for two seconds a minute at
/// most. The actions of people who are known count on, the visit is counted
/// when the database is back, and the connection works on.
#[tokio::test]
async fn a_database_that_hangs_is_left_alone_for_a_minute() {
    let recording = record();
    let (store, guard) = store_with(&["ada", "bob"]).await;
    let mut server = Server::start(&store).await;
    let other = guard.second().await;
    server.read("ada", Door::Web).await;

    other.hold_uses().await;
    let begin = std::time::Instant::now();
    server.read("ada", GLEAN).await;
    let waited = begin.elapsed();
    assert!(
        (DATABASE_WAIT..DATABASE_WAIT * 5).contains(&waited),
        "{waited:?}"
    );
    let before = store.calls();
    server.read("ada", GLEAN).await;
    server.read("ada", Door::Program(Some("cli"))).await;
    server.read("bob", Door::Web).await;
    assert_eq!(store.calls(), before, "nobody asks the database");
    other.let_uses_go().await;
    assert_eq!(
        told(&recording, ACTIONS),
        times(&[("cli", 1), ("glean", 2), ("web", 1)])
    );
    assert_eq!(told(&recording, VISITS), times(&[("web", 1)]));

    server.at(START + MINUTE);
    server.read("ada", GLEAN).await;
    server.read("bob", Door::Web).await;
    assert_eq!(told(&recording, VISITS), times(&[("glean", 1), ("web", 2)]));
}

/// Counts that cannot be read stay as they were. That they end after a while
/// is tested in crystalline-core.
#[tokio::test]
async fn a_failed_read_keeps_the_counts() {
    let recording = record();
    let (store, _guard) = store_with(&["ada"]).await;
    let mut server = Server::start(&store).await;
    server.read("ada", Door::Web).await;
    server.count_at(START).await;
    let before = active(&recording);
    store.set_table_aside("account_use", true).await;
    server.count_at(START + 2 * HOUR).await;
    assert_eq!(active(&recording), before);
    assert_eq!(recording.points(ACCOUNTS).len(), 1);
    store.set_table_aside("account_use", false).await;
    server.count_at(START + 2 * HOUR).await;
    assert_eq!(active(&recording)["web"], [0.0, 1.0, 1.0, 1.0]);
}

/// The task counts what waits when the server stops, and ends.
#[tokio::test]
async fn the_task_ends_with_the_server_and_loses_nothing() {
    let recording = record();
    let (store, _guard) = store_with(&["ada", "bob"]).await;
    let clock: Clock = Arc::new(|| START);
    let (usage, queue) = Usage::new(clock.clone());
    let (stop, shutdown) = watch::channel(false);
    let task = tokio::spawn(run(Counter::new(store.clone(), clock), queue, shutdown));
    for _ in 0..50 {
        usage.acted("ada", Door::Web, Action::Write);
        usage.acted("bob", GLEAN, Action::Search);
    }
    stop.send(true).unwrap();
    timeout(Duration::from_secs(30), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        told(&recording, ACTIONS),
        times(&[("glean", 50), ("web", 50)])
    );
    assert_eq!(store.account_uses(0).await.unwrap().len(), 2);
    usage.acted("ada", Door::Web, Action::Write);
    assert_eq!(recording.points(ACTIONS).len(), 100);
}

/// The rows and the number of accounts are read one after the other, and an
/// account can go in between.
#[test]
fn there_are_never_more_active_people_than_accounts() {
    let uses: Vec<AccountUse> = ["ada", "bob"]
        .map(|account| AccountUse {
            account: account.to_string(),
            program: WEB.to_string(),
            last_active_at: START,
            last_visit_at: START,
        })
        .into();
    for (accounts, expected) in [(1, 2), (2, 2), (5, 5)] {
        let counts = people_counts(&uses, &BTreeSet::new(), START, accounts, &[1, 0]);
        assert!(counts.active.contains(&("30d", ANY.to_string(), 2)));
        assert_eq!(counts.accounts, expected);
    }
    // The days are read on their own too: a third person can come before.
    let counts = people_counts(&uses, &BTreeSet::new(), START, 2, &[1, 3, 30]);
    assert_eq!(counts.frequency, [1, 1, 0, 1]);
    assert_eq!(counts.accounts, 3);
}

/// A stop gives up a count of the people that is under way, counts what
/// waits, and is over in time although the database hangs.
#[tokio::test]
async fn a_stop_does_not_wait_for_a_count_of_the_people() {
    let recording = record();
    let (store, guard) = store_with(&["ada"]).await;
    let other = guard.second().await;
    other.hold_uses().await;
    let (stop, shutdown) = watch::channel(false);
    let before = store.calls();
    let usage = Usage::start(store.clone(), shutdown);
    usage.acted("ada", Door::Web, Action::Write);
    while store.calls() == before {
        tokio::task::yield_now().await;
    }

    let begin = std::time::Instant::now();
    stop.send(true).unwrap();
    usage.finished().await;
    let waited = begin.elapsed();
    assert!(waited < STOP_WAIT + Duration::from_secs(1), "{waited:?}");
    let over = timeout(Duration::from_secs(1), usage.queue.closed()).await;
    assert!(over.is_ok(), "the task is over");
    // On Postgres the connection still waits for the count that was given up.
    if test_backend() != "postgres" {
        assert_eq!(told(&recording, ACTIONS), times(&[("web", 1)]));
    }
    other.let_uses_go().await;
}

/// Without usage only what is older than 30 days goes.
#[tokio::test]
async fn old_uses_are_forgotten_without_counting() {
    let (store, _guard) = store_with(&["ada"]).await;
    let now = time::now().unix_seconds();
    for (program, days) in [("old", 31), ("glean", 29), ("web", 0)] {
        let at = now - days * DAY;
        store
            .note_account_use("ada", program, at, at)
            .await
            .unwrap();
        store.note_account_day("ada", at / DAY).await.unwrap();
    }
    forget_old_uses(store.clone()).await;
    assert_eq!(store.account_days(0..=i64::MAX).await.unwrap(), [2]);
    let uses = store.account_uses(0).await.unwrap();
    let left: Vec<&str> = uses.iter().map(|used| used.program.as_str()).collect();
    assert_eq!(left, ["glean", "web"]);
}

#[tokio::test]
async fn people_are_grouped_by_their_days() {
    let recording = record();
    let on = [1, 2, 4, 5, 11, 12, 30];
    let names = on.map(|days| format!("p{days}"));
    let (store, _guard) = store_with(&names.each_ref().map(|name| &**name)).await;
    add(&store, &["never"]).await;
    let mut server = Server::start(&store).await;
    assert_eq!(frequency(&recording), [0.0; 4], "nobody came yet");
    for ago in (0..30).rev() {
        server.at(START - ago * DAY);
        for (name, days) in names.iter().zip(on) {
            if ago < days {
                server.read(name, Door::Web).await;
            }
        }
    }
    server.count_at(START).await;
    assert_eq!(frequency(&recording), [1.0, 2.0, 2.0, 2.0]);
    assert_eq!(recording.points(ACCOUNTS)[0].value, 8.0);
    assert_eq!(active(&recording)["any"][3], 7.0, "the same people");
}

/// A day is a day in UTC. One person over two programs, in the web UI and
/// without an action, is there once, and the day begins anew at midnight.
#[tokio::test]
async fn a_day_counts_once_whatever_was_used() {
    let recording = record();
    let (store, _guard) = store_with(&["ada"]).await;
    let midnight = (START / DAY + 1) * DAY;
    let mut server = Server::start(&store).await;
    server.usage.still_active("ada", Door::Web);
    server.work().await;
    server.at(midnight - 1);
    server.read("ada", GLEAN).await;
    server.count_at(midnight - 1).await;
    assert_eq!(frequency(&recording), [1.0, 0.0, 0.0, 0.0]);
    server.at(midnight);
    server.read("ada", GLEAN).await;
    server.count_at(midnight).await;
    assert_eq!(frequency(&recording), [0.0, 1.0, 0.0, 0.0]);
}

/// Today and the 29 days before it. `active` looks at 30 times 24 hours, so
/// it still has somebody whose last day just left.
#[tokio::test]
async fn the_thirtieth_day_is_in_and_the_next_is_not() {
    let recording = record();
    let (store, _guard) = store_with(&["ada"]).await;
    let mut server = Server::start(&store).await;
    server.read("ada", Door::Web).await;
    let out = (START / DAY + 30) * DAY;
    for (now, expected) in [(out - 1, 1.0), (out, 0.0)] {
        server.count_at(now).await;
        assert_eq!(frequency(&recording), [expected, 0.0, 0.0, 0.0]);
        assert_eq!(active(&recording)["any"][3], 1.0);
    }
}

#[tokio::test]
async fn two_servers_note_the_same_day() {
    let recording = record();
    let (store, guard) = store_with(&["ada"]).await;
    let mut one = Server::start(&store).await;
    let mut two = Server::start(&Arc::new(guard.second().await)).await;
    for server in [&mut one, &mut two] {
        server.read("ada", Door::Web).await;
        server.count_at(START).await;
        assert_eq!(frequency(&recording), [1.0, 0.0, 0.0, 0.0]);
    }
}

#[tokio::test]
async fn the_days_of_a_disabled_or_removed_account_do_not_count() {
    let recording = record();
    let (store, _guard) = store_with(&["ada", "bob"]).await;
    let mut server = Server::start(&store).await;
    for day in 0..2 {
        server.at(START + day * DAY);
        server.read("ada", Door::Web).await;
        server.read("bob", Door::Web).await;
    }
    let now = START + DAY;
    store.set_disabled("bob", true).await.unwrap();
    server.count_at(now).await;
    assert_eq!(frequency(&recording), [0.0, 1.0, 0.0, 0.0]);
    store.remove_user("ada").await.unwrap();
    server.count_at(now).await;
    assert_eq!(frequency(&recording), [0.0; 4]);
    // The new account of that name is there today for the first time.
    add(&store, &["ada"]).await;
    server.at(now + MINUTE);
    server.read("ada", Door::Web).await;
    server.count_at(now + MINUTE).await;
    assert_eq!(frequency(&recording), [1.0, 0.0, 0.0, 0.0]);
}

/// The account is removed and made again between two counts, and the day of
/// the old one is still remembered.
#[tokio::test]
async fn a_new_account_starts_its_days_anew() {
    let recording = record();
    let (store, _guard) = store_with(&["ada"]).await;
    let mut server = Server::start(&store).await;
    server.read("ada", Door::Web).await;
    store.remove_user("ada").await.unwrap();
    add(&store, &["ada"]).await;
    server.at(START + 2 * MINUTE);
    server.read("ada", Door::Web).await;
    server.count_at(START + 2 * MINUTE).await;
    assert_eq!(frequency(&recording), [1.0, 0.0, 0.0, 0.0]);
}

/// One server is past midnight, the other is some minutes behind and counts:
/// the new day stays, but it is not there yet for the one behind.
#[tokio::test]
async fn servers_around_midnight_keep_the_days_of_each_other() {
    let recording = record();
    let (store, guard) = store_with(&["ada"]).await;
    let mut ahead = Server::start(&store).await;
    let mut behind = Server::start(&Arc::new(guard.second().await)).await;
    let midnight = (START / DAY + 1) * DAY;
    ahead.at(midnight + MINUTE);
    ahead.read("ada", Door::Web).await;
    behind.count_at(midnight - MINUTE).await;
    assert_eq!(frequency(&recording), [0.0; 4]);
    ahead.count_at(midnight + MINUTE).await;
    assert_eq!(frequency(&recording), [1.0, 0.0, 0.0, 0.0]);
}

/// Each day the clock showed counts once it was reached, and a day it showed
/// before is not lost, nor counted twice.
#[tokio::test]
async fn a_clock_that_jumps_back_loses_no_day() {
    let recording = record();
    let (store, _guard) = store_with(&["ada"]).await;
    let mut server = Server::start(&store).await;
    for (now, expected) in [
        (START, [1.0, 0.0, 0.0, 0.0]),
        (START - DAY, [1.0, 0.0, 0.0, 0.0]),
        (START, [0.0, 1.0, 0.0, 0.0]),
    ] {
        server.at(now);
        server.read("ada", Door::Web).await;
        server.count_at(now).await;
        assert_eq!(frequency(&recording), expected);
    }
    assert_eq!(store.account_days(0..=i64::MAX).await.unwrap(), [2]);
}

/// The day is written with the first activity and not looked at again.
#[tokio::test]
async fn many_actions_on_a_day_write_it_once() {
    let _recording = record();
    let (store, _guard) = store_with(&["ada"]).await;
    let mut server = Server::start(&store).await;
    server.read("ada", Door::Web).await;
    let before = store.calls();
    for minutes in 1..=100 {
        server.at(START + minutes * MINUTE);
        server.read("ada", Door::Web).await;
    }
    assert_eq!(store.calls() - before, 100, "only the use, once a minute");
    server.count_at(START + 100 * MINUTE).await;
    assert_eq!(server.counter.days.len(), 1, "a count does not forget it");
    assert_eq!(store.account_days(0..=i64::MAX).await.unwrap(), [1]);
}

/// A day that could not be written is tried again after the pause, not only
/// the next day. Counts that cannot be read stay as they were, all of them.
#[tokio::test]
async fn a_day_that_was_not_written_is_tried_again() {
    let recording = record();
    let (store, _guard) = store_with(&["ada", "bob"]).await;
    let mut server = Server::start(&store).await;
    server.read("bob", Door::Web).await;
    server.count_at(START).await;
    store.set_table_aside("account_day", true).await;
    server.read("ada", Door::Web).await;
    let before = store.calls();
    server.read("ada", Door::Web).await;
    assert_eq!(store.calls(), before, "nobody asks the database");
    server.count_at(START).await;
    assert_eq!(frequency(&recording), [1.0, 0.0, 0.0, 0.0]);
    assert_eq!(active(&recording)["any"], [1.0; 4]);
    store.set_table_aside("account_day", false).await;

    server.at(START + MINUTE);
    server.read("ada", Door::Web).await;
    server.count_at(START + MINUTE).await;
    assert_eq!(frequency(&recording), [2.0, 0.0, 0.0, 0.0]);
    assert_eq!(active(&recording)["any"], [2.0; 4]);
}

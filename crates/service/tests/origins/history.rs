//! The history of an engram: what GitHub is asked, who is answered, and what
//! a restore writes.

use std::path::PathBuf;
use std::sync::Arc;

use crystalline_core::Generated;
use crystalline_core::threads::Author;
use crystalline_core::time::{self, OffsetStamp};
use crystalline_remote::RemoteError;
use crystalline_remote::provider::FileCommit;
use crystalline_service::engine::EngineError;
use crystalline_service::params::{ReadParams, WriteParams};
use crystalline_service::rest::{AuthStore, MemberLevel, Role};
use crystalline_service::scope::DomainAccess;
use crystalline_service::{Engine, HistoryPage, ReflectionCaller, Scope};
use serde_json::{Value, json};

use super::origin::{commit_files, engine_with, engram, manifest, manifest_sharing_direct};
use crate::support::{MockProvider, sha256_hex};

pub(super) const ALPHA: &str = "notes/alpha.md";

pub(super) struct Team {
    pub(super) tmp: tempfile::TempDir,
    pub(super) root: PathBuf,
    pub(super) eng: Engine,
    pub(super) mock: Arc<MockProvider>,
}

fn row(sha: &str, name: &str, message: &str) -> FileCommit {
    FileCommit {
        sha: sha.into(),
        at: "2026-12-01T10:00:00Z".into(),
        author_name: Some(name.into()),
        message: message.into(),
    }
}

/// A commit of the whole repository with `path` holding `bytes`.
pub(super) fn commit(mock: &MockProvider, path: &str, bytes: Vec<u8>) -> String {
    mock.add_commit(commit_files(&[("MANIFEST.md", manifest()), (path, bytes)]))
}

pub(super) async fn connect(mock: Arc<MockProvider>, head: &str, subpath: Option<&str>) -> Team {
    connect_with(mock, head, subpath, false).await
}

pub(super) async fn connect_with(
    mock: Arc<MockProvider>,
    head: &str,
    subpath: Option<&str>,
    read_only: bool,
) -> Team {
    let tmp = tempfile::tempdir().unwrap();
    mock.set_branch("main", head);
    let root = tmp.path().join("team");
    let eng = engine_with(
        &tmp.path().join("config.yaml"),
        &tmp.path().join("origins"),
        mock.clone(),
        true,
        false,
    )
    .await;
    eng.origin_add(
        "acme/brand-knowledge",
        Some("team"),
        subpath,
        None,
        Some(root.to_str().unwrap()),
        None,
    )
    .await
    .unwrap();
    let eng = eng.with_read_only(read_only);
    Team {
        tmp,
        root,
        eng,
        mock,
    }
}

/// `alpha` in three versions, the newest one here too. Oldest first.
pub(super) async fn three_versions() -> (Team, [String; 3]) {
    let mock = Arc::new(MockProvider::new());
    let shas = ["one", "one\ntwo", "one\n2\nthree"]
        .map(|body| commit(&mock, ALPHA, engram("Alpha", "alpha", body)));
    list(&mock, ALPHA, &[&shas[2], &shas[1], &shas[0]]);
    let team = connect(mock, &shas[2], None).await;
    (team, shas)
}

/// The commits of `path`, newest first.
pub(super) fn list(mock: &MockProvider, path: &str, shas: &[&str]) {
    let rows = shas
        .iter()
        .map(|sha| row(sha, "Ada L", &format!("Edit {sha}\n\nMore about it")))
        .collect();
    mock.set_file_commits(path, rows);
}

fn person() -> ReflectionCaller {
    ReflectionCaller::person(Scope::Unrestricted, "jordi")
}

fn account(name: &str) -> ReflectionCaller {
    let scope = Scope::User {
        account: name.into(),
        admin: false,
    };
    ReflectionCaller::person(scope, name)
}

const PAGE: HistoryPage<'static> = HistoryPage::Engram("alpha");

/// `text` without its `generated` line, and who and when that line names.
pub(super) fn stamped(text: &str) -> (String, Option<Generated>) {
    let generated = crystalline_core::parse_engram(text)
        .unwrap()
        .frontmatter
        .generated;
    let rest = crystalline_core::emit::remove_frontmatter_field(text, "generated");
    (rest, generated)
}

/// `text` is `old` with nothing changed but its stamp: `who`, no model, and a
/// time from `since` on.
pub(super) fn assert_restored(text: &str, old: &[u8], who: &str, since: OffsetStamp) {
    let (rest, generated) = stamped(text);
    assert_eq!(rest, std::str::from_utf8(old).unwrap());
    let generated = generated.unwrap();
    assert_eq!((generated.by.as_str(), &generated.model), (who, &None));
    assert!(generated.at.unwrap() >= since, "{text}");
}

fn seconds_ago() -> OffsetStamp {
    (time::now() - time::seconds(1)).to_offset_utc()
}

impl Team {
    async fn history(&self, n: u32) -> Value {
        self.eng
            .page_history("team", PAGE, n, &person())
            .await
            .unwrap()
    }

    async fn version(&self, n: u32, sha: &str) -> Value {
        self.eng
            .page_version("team", PAGE, n, sha, &person())
            .await
            .unwrap()
    }

    async fn read(&self, id: &str, who: &ReflectionCaller) -> Value {
        read(&self.eng, id, who).await.unwrap()
    }

    /// The calls to GitHub this history made: lists and files.
    fn calls(&self) -> (usize, usize) {
        (
            self.mock.file_commits_calls().len(),
            self.mock.read_file_calls().len(),
        )
    }

    /// Accounts with these roles, and nobody else.
    pub(super) async fn accounts(&self, people: &[(&str, &str, Role)]) -> Arc<AuthStore> {
        let auth = Arc::new(
            AuthStore::open(&self.tmp.path().join("web-auth.db"))
                .await
                .unwrap(),
        );
        for (name, display, role) in people {
            auth.add_user(name, display, None, *role, "pw12345678")
                .await
                .unwrap();
        }
        self.eng
            .set_domain_access(Arc::new(DomainAccess::new(auth.clone())));
        auth
    }
}

async fn read(eng: &Engine, id: &str, who: &ReflectionCaller) -> Result<Value, EngineError> {
    let p = ReadParams {
        identifier: id.into(),
        domain: Some("team".into()),
        share_link: None,
        include_images: None,
    };
    eng.read_engram_stored(&p, &who.scope).await
}

fn commits(answer: &Value) -> Vec<&str> {
    answer["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["commit"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn the_page_asks_nothing_the_list_once_and_a_second_reader_nothing() {
    let (team, shas) = three_versions().await;
    let before = team.calls();
    team.read("alpha", &person()).await;
    assert_eq!(team.calls(), before, "opening the page");
    let first = team.history(1).await;
    assert_eq!(
        first["versions"][0],
        json!({
            "commit": shas[2],
            "at": "2026-12-01T10:00:00Z",
            "authors": ["Ada L"],
            "server_backup": false,
            "message": format!("Edit {}", shas[2]),
            "url": first["versions"][0]["url"],
        })
    );
    assert_eq!(commits(&first), [&shas[2], &shas[1], &shas[0]]);
    assert_eq!(first["connected"], true);
    assert_eq!(first["more"], false);
    assert_eq!(first["newer_here"], false);
    assert!(first.get("held").is_none(), "{first}");
    assert_eq!(team.calls(), (before.0 + 1, before.1));
    assert_eq!(
        team.mock.file_commits_calls().last().unwrap(),
        &(shas[2].clone(), ALPHA.to_string(), 1, 20)
    );
    assert_eq!(team.history(1).await, first);
    assert_eq!(team.calls(), (before.0 + 1, before.1), "a second reader");

    // The branch moved and the domain took it: one new question.
    let next = commit(&team.mock, ALPHA, engram("Alpha", "alpha", "four"));
    team.mock.set_branch("main", &next);
    list(&team.mock, ALPHA, &[&next, &shas[2], &shas[1], &shas[0]]);
    team.eng
        .origin_update(Some("team"), &Scope::Unrestricted)
        .await
        .unwrap();
    let lists = team.calls().0;
    assert_eq!(commits(&team.history(1).await).len(), 4);
    assert_eq!(team.calls().0, lists + 1);
}

#[tokio::test]
async fn a_version_costs_two_reads_and_the_next_reader_none() {
    let (team, shas) = three_versions().await;
    team.history(1).await;
    let before = team.calls();
    let version = team.version(1, &shas[1]).await;
    assert_eq!(team.calls(), (before.0, before.1 + 2));
    assert_eq!(
        version,
        json!({
            "commit": shas[1],
            "text": String::from_utf8(engram("Alpha", "alpha", "one\ntwo")).unwrap(),
            "before": String::from_utf8(engram("Alpha", "alpha", "one")).unwrap(),
            "added": 1,
            "removed": 0,
            "writer": null,
            "restorable": true,
        })
    );
    assert_eq!(team.version(1, &shas[1]).await, version);
    assert_eq!(team.calls(), (before.0, before.1 + 2), "kept");
    // Its neighbour needs one more file, the first version none.
    let newest = team.version(1, &shas[2]).await;
    assert_eq!(
        (&newest["added"], &newest["removed"]),
        (&json!(2), &json!(1))
    );
    assert_eq!(newest["restorable"], false, "the text the page has now");
    assert_eq!(team.calls().1, before.1 + 3);
    let first = team.version(1, &shas[0]).await;
    assert_eq!(first["before"], Value::Null);
    assert_eq!(first["removed"], 0);
    assert_eq!(team.calls().1, before.1 + 3);
}

#[tokio::test]
async fn the_writer_of_a_version_is_the_one_its_text_names() {
    let mock = Arc::new(MockProvider::new());
    let text = String::from_utf8(engram("Alpha", "alpha", "one"))
        .unwrap()
        .replace(
            "recorded_at: 2026-01-01\n",
            "recorded_at: 2026-01-01\ngenerated: { by: human:ada, at: 2026-08-29T09:00:00+00:00 }\n",
        );
    let sha = commit(&mock, ALPHA, text.into_bytes());
    list(&mock, ALPHA, &[&sha]);
    let team = connect(mock, &sha, None).await;
    assert_eq!(team.version(1, &sha).await["writer"], "human:ada");
}

/// The right to read is asked each time, before anything that is kept.
#[tokio::test]
async fn a_warm_cache_answers_nobody_who_may_not_read_the_page() {
    let (team, shas) = three_versions().await;
    let auth = team
        .accounts(&[("ada", "Ada", Role::Editor), ("bob", "Bob", Role::Editor)])
        .await;
    let bob = account("bob");
    for who in [&account("ada"), &bob] {
        team.eng.page_history("team", PAGE, 1, who).await.unwrap();
        team.eng
            .page_version("team", PAGE, 1, &shas[1], who)
            .await
            .unwrap();
    }
    auth.set_domain_visibility("team", true, "ada")
        .await
        .unwrap();
    let calls = team.calls();
    let unread = read(&team.eng, "alpha", &bob)
        .await
        .unwrap_err()
        .to_string();
    let list = team.eng.page_history("team", PAGE, 1, &bob).await;
    let version = team.eng.page_version("team", PAGE, 1, &shas[1], &bob).await;
    let restore = team
        .eng
        .restore_page_version("team", PAGE, 1, &shas[1], "x", &bob)
        .await;
    for refused in [list, version, restore] {
        assert_eq!(refused.unwrap_err().to_string(), unread);
    }
    assert_eq!(team.calls(), calls);
    // Reading again, bob is answered again; reading only, without a restore.
    auth.upsert_domain_member("team", "bob", MemberLevel::Viewer, None, "ada")
        .await
        .unwrap();
    let version = team
        .eng
        .page_version("team", PAGE, 1, &shas[1], &bob)
        .await
        .unwrap();
    assert_eq!(version["restorable"], false);
    let refused = team
        .eng
        .restore_page_version("team", PAGE, 1, &shas[1], "x", &bob)
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Forbidden(_)), "{refused:?}");
}

#[tokio::test]
async fn only_people_who_are_signed_in_see_a_history() {
    let (team, shas) = three_versions().await;
    let calls = team.calls();
    let open_tier = ReflectionCaller {
        scope: Scope::Anonymous,
        author: Author {
            name: "someone".into(),
            agent: false,
        },
        open_tier: true,
        reaches_mounts: false,
    };
    let mut texts = std::collections::BTreeSet::new();
    assert!(team.eng.offers_history("team", &person()));
    assert!(team.eng.offers_history("team", &account("ada")));
    assert!(!team.eng.offers_history("nope", &person()));
    for who in [
        ReflectionCaller::person(Scope::Anonymous, "anonymous"),
        open_tier,
        ReflectionCaller::agent(Scope::Unrestricted, "claude-code", false),
        ReflectionCaller::agent(Scope::Unrestricted, "claude-code", true),
    ] {
        assert!(!team.eng.offers_history("team", &who), "{who:?}");
        // The same words for a page, a page that is not there and a domain
        // that is not there.
        for (domain, page) in [("team", "alpha"), ("team", "nope"), ("nope", "alpha")] {
            let page = HistoryPage::Engram(page);
            for refused in [
                team.eng.page_history(domain, page, 1, &who).await,
                team.eng.page_version(domain, page, 1, &shas[1], &who).await,
                team.eng
                    .restore_page_version(domain, page, 1, &shas[1], "x", &who)
                    .await,
            ] {
                let refused = refused.unwrap_err();
                assert!(matches!(refused, EngineError::Forbidden(_)), "{refused:?}");
                texts.insert(refused.to_string());
            }
        }
    }
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert_eq!(team.calls(), calls);
}

/// Only what is in the list of this page is ever read.
#[tokio::test]
async fn a_commit_of_another_page_or_branch_is_not_read() {
    let (team, shas) = three_versions().await;
    let open = commit(&team.mock, ALPHA, engram("Alpha", "alpha", "a secret plan"));
    team.mock.set_branch("crystalline/share-1", &open);
    team.history(1).await;
    let checksum = team.read("alpha", &person()).await["checksum"].clone();
    let checksum = checksum.as_str().unwrap();
    let calls = team.calls();
    for foreign in [
        open.as_str(),
        "crystalline/share-1",
        "main",
        "",
        &shas[1][..shas[1].len() - 1],
    ] {
        let refused = team
            .eng
            .page_version("team", PAGE, 1, foreign, &person())
            .await
            .unwrap_err();
        assert!(matches!(refused, EngineError::NotFound(_)), "{refused:?}");
        let refused = team
            .eng
            .restore_page_version("team", PAGE, 1, foreign, checksum, &person())
            .await
            .unwrap_err();
        assert!(matches!(refused, EngineError::NotFound(_)), "{refused:?}");
    }
    assert_eq!(team.calls(), calls, "refused without a question");
}

#[tokio::test]
async fn a_version_without_a_text_to_show_answers_a_sentence() {
    let mock = Arc::new(MockProvider::new());
    let gone = mock.add_commit(commit_files(&[("MANIFEST.md", manifest())]));
    let binary = commit(&mock, ALPHA, vec![0xff, 0xfe, 0x00]);
    let large = commit(&mock, ALPHA, vec![b'a'; 5 * 1024 * 1024 + 1]);
    let now = commit(&mock, ALPHA, engram("Alpha", "alpha", "now"));
    let old = commit(&mock, ALPHA, engram("Alpha", "alpha", "old"));
    list(&mock, ALPHA, &[&now, &binary, &large, &gone, &old]);
    let team = connect(mock, &now, None).await;
    for (sha, word) in [
        (&binary, "UTF-8"),
        (&large, "large"),
        (&gone, "not on GitHub"),
    ] {
        let version = team.version(1, sha).await;
        assert_eq!(version["text"], Value::Null, "{version}");
        assert!(
            version["note"].as_str().unwrap().contains(word),
            "{version}"
        );
        assert_eq!(version["restorable"], false);
        assert_eq!(version["added"], Value::Null);
        let refused = team
            .eng
            .restore_page_version(
                "team",
                PAGE,
                1,
                sha,
                team.read("alpha", &person()).await["checksum"]
                    .as_str()
                    .unwrap(),
                &person(),
            )
            .await
            .unwrap_err();
        assert!(matches!(refused, EngineError::Refused(_)), "{refused:?}");
    }
    // A text beside one that cannot be shown is shown without counts.
    let newest = team.version(1, &now).await;
    assert!(newest["text"].is_string());
    assert_eq!(newest["added"], Value::Null);
    assert!(newest["note"].is_string(), "{newest}");
    // The commit that took the file away is known now and leaves the list,
    // and the version after it starts from nothing.
    assert_eq!(
        commits(&team.history(1).await),
        [&now, &binary, &large, &old]
    );
    let again = team.version(1, &gone).await;
    assert_eq!(again["text"], Value::Null);
}

#[tokio::test]
async fn a_version_after_a_deletion_starts_from_nothing() {
    let mock = Arc::new(MockProvider::new());
    let old = commit(&mock, ALPHA, engram("Alpha", "alpha", "old"));
    let gone = mock.add_commit(commit_files(&[("MANIFEST.md", manifest())]));
    let back = commit(&mock, ALPHA, engram("Alpha", "alpha", "back"));
    list(&mock, ALPHA, &[&back, &gone, &old]);
    let team = connect(mock, &back, None).await;
    let version = team.version(1, &back).await;
    assert_eq!(version["before"], Value::Null);
    assert_eq!(version["removed"], 0);
    assert_eq!(commits(&team.history(1).await), [&back, &old]);
}

/// The page was deleted on GitHub and is here again, not shared yet. The
/// newest commit is the deletion, and nothing about it is said or read.
#[tokio::test]
async fn a_deletion_the_domain_knows_of_is_no_version() {
    let mock = Arc::new(MockProvider::new());
    let old = commit(&mock, ALPHA, engram("Alpha", "alpha", "old"));
    let gone = mock.add_commit(commit_files(&[("MANIFEST.md", manifest())]));
    list(&mock, ALPHA, &[&gone, &old]);
    let team = connect(mock, &gone, None).await;
    std::fs::create_dir_all(team.root.join("notes")).unwrap();
    std::fs::write(
        team.root.join(ALPHA),
        engram("Alpha", "alpha", "written again"),
    )
    .unwrap();
    team.eng.sync(Some("team")).await.unwrap();
    let answer = team.history(1).await;
    assert_eq!(commits(&answer), [&old]);
    assert_eq!(answer["newer_here"], true);
    let calls = team.calls();
    let refused = team
        .eng
        .page_version("team", PAGE, 1, &gone, &person())
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::NotFound(_)), "{refused:?}");
    assert_eq!(team.calls(), calls);
    assert_eq!(team.version(1, &old).await["restorable"], true);
}

#[tokio::test]
async fn a_long_history_goes_page_by_page() {
    let mock = Arc::new(MockProvider::new());
    // Newest first.
    let shas: Vec<String> = (0..45)
        .map(|n| commit(&mock, ALPHA, engram("Alpha", "alpha", &format!("v{n}"))))
        .collect();
    let refs: Vec<&str> = shas.iter().map(String::as_str).collect();
    list(&mock, ALPHA, &refs);
    let team = connect(mock, &shas[0], None).await;
    let first = team.history(1).await;
    assert_eq!(commits(&first), refs[..20]);
    assert_eq!(first["more"], true);
    let last = team.history(3).await;
    assert_eq!(commits(&last), refs[40..]);
    assert_eq!(last["more"], false);
    let lists = team.calls().0;
    // The last row of a page: the version before it is on the next one.
    let version = team.version(1, refs[19]).await;
    assert!(version["before"].is_string());
    assert_eq!(team.calls().0, lists + 1);
    // Shown on page 1 before the branch moved, on page 2 now.
    team.version(1, refs[21]).await;
    assert_eq!(team.calls().0, lists + 1);
    // Two pages on is not looked for.
    let refused = team
        .eng
        .page_version("team", PAGE, 1, refs[41], &person())
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::NotFound(_)), "{refused:?}");
    assert_eq!(team.calls().0, lists + 1);
}

#[tokio::test]
async fn a_domain_in_a_subfolder_shows_no_messages_and_joins_its_path() {
    let mock = Arc::new(MockProvider::new());
    let path = "teams/a/notes/alpha.md";
    let sha = mock.add_commit(commit_files(&[
        ("teams/a/MANIFEST.md", manifest()),
        (path, engram("Alpha", "alpha", "one")),
    ]));
    list(&mock, path, &[&sha]);
    let team = connect(mock, &sha, Some("teams/a")).await;
    let answer = team.history(1).await;
    assert_eq!(commits(&answer), [&sha]);
    assert_eq!(answer["versions"][0]["message"], Value::Null);
    assert!(team.version(1, &sha).await["text"].is_string());
    assert_eq!(team.mock.read_file_calls().last().unwrap().1, path);
}

/// Whether messages are shown is asked for the connection there is now, also
/// where the page, the repository and the commit are the same as before.
#[tokio::test]
async fn a_list_kept_for_the_whole_repository_is_not_the_one_of_a_subfolder() {
    let mock = Arc::new(MockProvider::new());
    let path = "teams/a/notes/alpha.md";
    let sha = mock.add_commit(commit_files(&[
        ("MANIFEST.md", manifest()),
        ("teams/a/MANIFEST.md", manifest()),
        (path, engram("Alpha", "alpha", "one")),
    ]));
    list(&mock, path, &[&sha]);
    let team = connect(mock, &sha, None).await;
    let message = json!(format!("Edit {sha}"));
    assert_eq!(team.history(1).await["versions"][0]["message"], message);
    for (folder, subpath, message) in [
        ("again", Some("teams/a"), Value::Null),
        ("whole", None, message),
    ] {
        team.eng.domain_remove("team").await.unwrap();
        let folder = team.tmp.path().join(folder);
        team.eng
            .origin_add(
                "acme/brand-knowledge",
                Some("team"),
                subpath,
                None,
                Some(folder.to_str().unwrap()),
                None,
            )
            .await
            .unwrap();
        let answer = team.history(1).await;
        assert_eq!(commits(&answer), [&sha]);
        assert_eq!(answer["versions"][0]["message"], message);
    }
}

/// The provider encodes a path once, so it must get it as it is.
#[tokio::test]
async fn a_path_with_spaces_and_letters_of_other_alphabets_goes_out_as_it_is() {
    let mock = Arc::new(MockProvider::new());
    let path = "notes/Größe 100% нет.md";
    let sha = commit(&mock, path, engram("Alpha", "alpha", "one"));
    list(&mock, path, &[&sha]);
    let team = connect(mock, &sha, None).await;
    assert_eq!(commits(&team.history(1).await), [&sha]);
    assert!(team.version(1, &sha).await["text"].is_string());
    assert_eq!(team.mock.file_commits_calls().last().unwrap().1, path);
    assert_eq!(team.mock.read_file_calls().last().unwrap().1, path);
}

#[tokio::test]
async fn an_author_is_the_name_git_has() {
    let (team, shas) = three_versions().await;
    // No name is compared with the accounts here.
    team.accounts(&[
        ("u4711", "u4711", Role::Editor),
        ("ada", "Ada Lovelace", Role::Editor),
        ("kim", "kim@corp.example", Role::Editor),
    ])
    .await;
    let from = |name: Option<&str>| FileCommit {
        author_name: name.map(Into::into),
        ..row(&shas[0], "", "m")
    };
    for (n, (name, shown)) in [
        (Some("Ada Lovelace"), "Ada Lovelace"),
        // The login of an account here.
        (Some("ada"), "ada"),
        (Some("@ADA"), "@ADA"),
        (Some("U4711"), "U4711"),
        (Some("kim"), "kim"),
        // Nobody here.
        (Some("octo"), "octo"),
        (Some("ada@corp.example"), "Someone"),
        (Some("Eve\nBob, Cy"), "Eve Bob Cy"),
        (Some("  "), "Someone"),
        (None, "Someone"),
    ]
    .into_iter()
    .enumerate()
    {
        // Another reference each time, so nothing kept answers.
        let head = commit(
            &team.mock,
            ALPHA,
            engram("Alpha", "alpha", &format!("h{n}")),
        );
        team.mock.set_branch("main", &head);
        team.eng
            .origin_update(Some("team"), &Scope::Unrestricted)
            .await
            .unwrap();
        team.mock.set_file_commits(ALPHA, vec![from(name)]);
        assert_eq!(
            team.history(1).await["versions"][0]["authors"],
            json!([shown]),
            "{name:?}"
        );
    }
}

#[tokio::test]
async fn when_github_does_not_answer_the_reader_gets_one_sentence() {
    let (team, shas) = three_versions().await;
    let me = person();
    let history = || team.eng.page_history("team", PAGE, 1, &me);
    // Nothing about the repository, whatever GitHub says.
    team.mock
        .fail_file_commits(Some(|| RemoteError::RepoNotFound {
            repo: "acme/brand-knowledge".into(),
            answer: None,
        }));
    let refused = history().await.unwrap_err();
    assert!(matches!(refused, EngineError::Refused(_)), "{refused:?}");
    assert_eq!(
        refused.to_string(),
        "The history of this page cannot be read from GitHub. The page itself is not \
         affected. An admin finds the reason in the server's log."
    );
    team.mock
        .fail_file_commits(Some(|| RemoteError::offline("api.github.com", "refused")));
    let refused = history().await.unwrap_err();
    assert!(matches!(refused, EngineError::Busy(_)), "{refused:?}");
    assert_eq!(
        refused.to_string(),
        "GitHub does not answer right now, so the history of this page cannot be shown; try \
         again in a few minutes. The page itself is not affected."
    );
    // A failure is not kept.
    team.mock.fail_file_commits(None);
    team.history(1).await;
    team.mock.fail_read_file();
    let refused = team
        .eng
        .page_version("team", PAGE, 1, &shas[1], &person())
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Busy(_)), "{refused:?}");
}

#[tokio::test]
async fn a_rate_limit_stops_the_questions_and_not_what_is_kept() {
    let (team, shas) = three_versions().await;
    team.history(1).await;
    team.version(1, &shas[1]).await;
    team.mock
        .fail_file_commits(Some(|| RemoteError::RateLimited {
            reset: Some(crystalline_core::time::now() + crystalline_core::time::hours(1)),
            answer: None,
        }));
    let me = person();
    let second = || team.eng.page_history("team", PAGE, 2, &me);
    let limited = |e: EngineError| {
        assert!(
            matches!(e, EngineError::Remote(RemoteError::RateLimited { .. })),
            "{e:?}"
        );
    };
    limited(second().await.unwrap_err());
    let calls = team.calls();
    limited(second().await.unwrap_err());
    limited(
        team.eng
            .page_version("team", PAGE, 1, &shas[2], &person())
            .await
            .unwrap_err(),
    );
    assert_eq!(team.calls(), calls, "the pause holds without a call");
    team.history(1).await;
    team.version(1, &shas[1]).await;
}

#[tokio::test]
async fn a_domain_without_github_has_no_history() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockProvider::new());
    let eng = engine_with(
        &tmp.path().join("config.yaml"),
        &tmp.path().join("origins"),
        mock.clone(),
        true,
        false,
    )
    .await;
    let root = tmp.path().join("team");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("MANIFEST.md"),
        crystalline_core::manifest_template("team", "2026-01-01"),
    )
    .unwrap();
    std::fs::write(root.join("alpha.md"), engram("Alpha", "alpha", "one")).unwrap();
    eng.domain_add_local(Some("team"), Some(root.to_str().unwrap()))
        .await
        .unwrap();
    eng.sync(None).await.unwrap();
    assert_eq!(
        eng.page_history("team", PAGE, 1, &person()).await.unwrap(),
        json!({ "connected": false, "versions": [], "more": false })
    );
    for refused in [
        eng.page_version("team", PAGE, 1, "abc", &person()).await,
        eng.restore_page_version("team", PAGE, 1, "abc", "x", &person())
            .await,
    ] {
        let refused = refused.unwrap_err();
        assert!(matches!(refused, EngineError::NotFound(_)), "{refused:?}");
    }
    let missing = eng
        .page_history("team", HistoryPage::Engram("nope"), 1, &person())
        .await
        .unwrap_err();
    assert!(matches!(missing, EngineError::NotFound(_)), "{missing:?}");
    assert!(mock.file_commits_calls().is_empty());
}

#[tokio::test]
async fn a_restore_writes_the_old_text_at_todays_address() {
    let mock = Arc::new(MockProvider::new());
    let old = commit(&mock, ALPHA, engram("Alpha", "old-address", "old"));
    let now = commit(&mock, ALPHA, engram("Alpha", "alpha", "now"));
    list(&mock, ALPHA, &[&now, &old]);
    let team = connect(mock, &now, None).await;
    let page = team.read("alpha", &person()).await;
    let restore = |sha: String, checksum: String| {
        let team = &team;
        async move {
            team.eng
                .restore_page_version("team", PAGE, 1, &sha, &checksum, &person())
                .await
        }
    };
    let checksum = page["checksum"].as_str().unwrap().to_string();
    // The text the page has already.
    let same = restore(now.clone(), checksum.clone()).await.unwrap_err();
    assert!(matches!(same, EngineError::Refused(_)), "{same:?}");
    // The page changed while the question was open.
    std::fs::write(team.root.join(ALPHA), engram("Alpha", "alpha", "newer")).unwrap();
    team.eng.sync(Some("team")).await.unwrap();
    let stale = restore(old.clone(), checksum).await.unwrap_err();
    assert!(
        matches!(&stale, EngineError::Conflict(m) if m.starts_with("stale edit")),
        "{stale:?}"
    );
    let file = || std::fs::read(team.root.join(ALPHA)).unwrap();
    assert_eq!(file(), engram("Alpha", "alpha", "newer"));

    let page = team.read("alpha", &person()).await;
    let checksum = page["checksum"].as_str().unwrap().to_string();
    let since = seconds_ago();
    let receipt = restore(old.clone(), checksum).await.unwrap();
    assert_eq!(receipt["permalink"], "alpha", "{receipt}");
    let saved = String::from_utf8(file()).unwrap();
    assert_restored(
        &saved,
        &engram("Alpha", "alpha", "old"),
        "human:jordi",
        since,
    );
    assert_eq!(
        receipt["checksum"],
        sha256_hex(saved.as_bytes()),
        "{receipt}"
    );
    let after = team.read("alpha", &person()).await;
    assert!(after["content"].as_str().unwrap().contains("old"));
    assert_eq!(team.history(1).await["newer_here"], true);
    assert_eq!(team.version(1, &old).await["restorable"], false);
}

/// The stamp of the old text goes, in whatever shape it was written, and the
/// restored version has nothing left to restore.
#[tokio::test]
async fn a_restored_engram_names_who_restored_it() {
    let plain = String::from_utf8(engram("Alpha", "alpha", "old")).unwrap();
    for stamp in [
        "generated: { by: claude-code/2.1, model: claude-opus-5, at: 2026-08-29T09:00:00+00:00 }\n",
        "generated:\n  by: human:ada\n  at: 2026-08-29T09:00:00+00:00\n",
        "timestamp: 2026-08-29T09:00:00+00:00\n",
    ] {
        let was = plain.replace(
            "recorded_at: 2026-01-01\n",
            &format!("recorded_at: 2026-01-01\n{stamp}"),
        );
        assert_ne!(was, plain);
        let mock = Arc::new(MockProvider::new());
        let old = commit(&mock, ALPHA, was.into_bytes());
        let now = commit(&mock, ALPHA, engram("Alpha", "alpha", "now"));
        list(&mock, ALPHA, &[&now, &old]);
        let team = connect(mock, &now, None).await;
        let checksum = team.read("alpha", &person()).await["checksum"].clone();
        let since = seconds_ago();
        team.eng
            .restore_page_version(
                "team",
                PAGE,
                1,
                &old,
                checksum.as_str().unwrap(),
                &ReflectionCaller::person(Scope::Unrestricted, "bob"),
            )
            .await
            .unwrap();
        let text = std::fs::read_to_string(team.root.join(ALPHA)).unwrap();
        assert_restored(&text, plain.as_bytes(), "human:bob", since);
        assert_eq!(team.version(1, &old).await["restorable"], false, "{stamp}");
    }
}

#[tokio::test]
async fn where_changes_are_reviewed_a_restore_is_a_draft() {
    let (team, shas) = three_versions().await;
    team.eng
        .set_review_mode(
            "team",
            Some(crystalline_core::config::ReviewMode::Overlay),
            crystalline_service::ReviewModeConfirm::Confirmed { folds: Vec::new() },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    team.accounts(&[("ada", "Ada", Role::Editor), ("bob", "Bob", Role::Editor)])
        .await;
    let (ada, bob) = (account("ada"), account("bob"));
    let checksum = team.read("alpha", &ada).await["checksum"]
        .as_str()
        .unwrap()
        .to_string();
    let since = seconds_ago();
    team.eng
        .restore_page_version("team", PAGE, 1, &shas[0], &checksum, &ada)
        .await
        .unwrap();
    let hers = team.read("alpha", &ada).await;
    assert_eq!(hers["draft"], true, "{hers}");
    assert_restored(
        hers["content"].as_str().unwrap(),
        &engram("Alpha", "alpha", "one"),
        "human:ada",
        since,
    );
    let page = team.read("alpha", &bob).await;
    assert!(page["content"].as_str().unwrap().contains("three"));
    assert_eq!(
        std::fs::read(team.root.join(ALPHA)).unwrap(),
        engram("Alpha", "alpha", "one\n2\nthree")
    );
    // The hint and the restorable versions are each reader's own.
    let hint = |who: ReflectionCaller| {
        let team = &team;
        async move {
            let answer = team.eng.page_history("team", PAGE, 1, &who).await.unwrap();
            answer["newer_here"].clone()
        }
    };
    assert_eq!(hint(ada.clone()).await, true);
    assert_eq!(hint(bob).await, false);
}

/// A page that is only somebody's draft is nobody else's, whether its history
/// was asked for before or not.
#[tokio::test]
async fn the_history_of_anothers_new_draft_says_there_is_no_page() {
    let (team, shas) = three_versions().await;
    team.eng
        .set_review_mode(
            "team",
            Some(crystalline_core::config::ReviewMode::Overlay),
            crystalline_service::ReviewModeConfirm::Confirmed { folds: Vec::new() },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    team.accounts(&[("ada", "Ada", Role::Editor), ("bob", "Bob", Role::Editor)])
        .await;
    let (ada, bob) = (account("ada"), account("bob"));
    let p: WriteParams = serde_json::from_value(json!({
        "domain": "team",
        "title": "Secret plan",
        "content": "Nobody knows.\n",
        "folder": "notes",
    }))
    .unwrap();
    let receipt = team
        .eng
        .write_engram_as(&p, None, &ada.scope)
        .await
        .unwrap();
    let id = receipt["permalink"].as_str().unwrap().to_string();
    let hers = team.read(&id, &ada).await;
    assert_eq!(hers["draft"], true, "{hers}");
    let path = hers["path"].as_str().unwrap();
    // A page of this path was on the branch once, so there is a list.
    list(&team.mock, path, &[&shas[1], &shas[0]]);
    let checksum = hers["checksum"].as_str().unwrap();
    let page = HistoryPage::Engram(&id);
    let unread = read(&team.eng, &id, &bob).await.unwrap_err();
    assert!(matches!(unread, EngineError::NotFound(_)), "{unread:?}");
    for warm in [false, true] {
        if warm {
            let answer = team.eng.page_history("team", page, 1, &ada).await;
            assert_eq!(answer.unwrap()["newer_here"], true);
        }
        let calls = team.calls();
        let list = team.eng.page_history("team", page, 1, &bob).await;
        let version = team.eng.page_version("team", page, 1, &shas[0], &bob).await;
        let restore = team
            .eng
            .restore_page_version("team", page, 1, &shas[0], checksum, &bob)
            .await;
        for refused in [list, version, restore] {
            assert_eq!(refused.unwrap_err().to_string(), unread.to_string());
        }
        assert_eq!(team.calls(), calls, "warm: {warm}");
    }
}

#[tokio::test]
async fn the_manifest_shows_its_history_and_is_not_restored() {
    let mock = Arc::new(MockProvider::new());
    let old = commit(&mock, ALPHA, engram("Alpha", "alpha", "one"));
    let now = mock.add_commit(commit_files(&[("MANIFEST.md", manifest_sharing_direct())]));
    list(&mock, "MANIFEST.md", &[&now, &old]);
    let team = connect(mock, &now, None).await;
    let page = HistoryPage::Engram("manifest");
    let who = person();
    let version = team
        .eng
        .page_version("team", page, 1, &old, &who)
        .await
        .unwrap();
    assert!(version["text"].is_string());
    assert_eq!(version["restorable"], false);
    let checksum = team.read("manifest", &who).await["checksum"].clone();
    let refused = team
        .eng
        .restore_page_version("team", page, 1, &old, checksum.as_str().unwrap(), &who)
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Refused(_)), "{refused:?}");
    assert_eq!(
        std::fs::read(team.root.join("MANIFEST.md")).unwrap(),
        manifest_sharing_direct()
    );
}

#[tokio::test]
async fn a_read_only_server_and_a_retired_engram_offer_no_restore() {
    let mock = Arc::new(MockProvider::new());
    let old = commit(&mock, ALPHA, engram("Alpha", "alpha", "old"));
    let retired = String::from_utf8(engram("Alpha", "alpha", "now"))
        .unwrap()
        .replace("status: current", "status: superseded");
    let now = commit(&mock, ALPHA, retired.into_bytes());
    list(&mock, ALPHA, &[&now, &old]);
    let team = connect(mock, &now, None).await;
    assert_eq!(team.version(1, &old).await["restorable"], false);
    let checksum = team.read("alpha", &person()).await["checksum"].clone();
    let refused = team
        .eng
        .restore_page_version("team", PAGE, 1, &old, checksum.as_str().unwrap(), &person())
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Refused(_)), "{refused:?}");

    let mock = Arc::new(MockProvider::new());
    let old = commit(&mock, ALPHA, engram("Alpha", "alpha", "old"));
    let now = commit(&mock, ALPHA, engram("Alpha", "alpha", "now"));
    list(&mock, ALPHA, &[&now, &old]);
    let team = connect_with(mock, &now, None, true).await;
    assert_eq!(team.version(1, &old).await["restorable"], false);
    let refused = team
        .eng
        .restore_page_version("team", PAGE, 1, &old, "x", &person())
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::ReadOnly), "{refused:?}");
}

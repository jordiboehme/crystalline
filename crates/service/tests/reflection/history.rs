//! The history of a Reflection page, read from its backups: who is named, who
//! sees which source, and what a restore keeps.

use std::collections::BTreeMap;
use std::sync::Arc;

use crystalline_core::reflection::read_provenance;
use crystalline_remote::provider::FileCommit;
use crystalline_remote::reflections_backup::BACKUP_BRANCH;
use crystalline_service::engine::EngineError;
use crystalline_service::rest::{AuthStore, ReflectionLevel, Role};
use crystalline_service::{HistoryPage, ReflectionCaller, Scope};
use serde_json::{Value, json};

use crate::backup::{
    ANNA, JORDI, NAMELESS, backed_up, citing_harbor, edit, home, home_beside_harbor,
    home_with_names, main_commit, names, signed_in_owner,
};
use crate::docs::{agent, reflecting, write};
use crate::fixture::Fx;
use crate::support::MockProvider;

/// Back `fx` up and answer the commit.
pub(crate) async fn commit(fx: &Fx, mock: &MockProvider) -> String {
    backed_up(fx, mock).await;
    mock.branch_commit(BACKUP_BRANCH).unwrap()
}

/// The list GitHub has of the page `inner`: `shas`, newest first, each with
/// the message its backup has.
pub(crate) fn listed(mock: &MockProvider, inner: &str, shas: &[&String]) {
    let rows = shas
        .iter()
        .map(|sha| FileCommit {
            sha: sha.to_string(),
            at: "2026-12-01T10:00:00Z".into(),
            author_name: Some("the token's owner".into()),
            author_login: Some("octocat".into()),
            message: mock.commit_message(sha).unwrap(),
        })
        .collect();
    mock.set_file_commits(&format!("reflections/{inner}"), rows);
}

fn account(name: &str) -> ReflectionCaller {
    let scope = Scope::User {
        account: name.into(),
        admin: false,
    };
    ReflectionCaller::person(scope, name)
}

fn owner() -> ReflectionCaller {
    signed_in_owner(ANNA)
}

async fn list(fx: &Fx, path: &str, who: &ReflectionCaller) -> Result<Value, EngineError> {
    let page = HistoryPage::Reflection(path);
    fx.engine.page_history("eng", page, 1, who).await
}

async fn version(
    fx: &Fx,
    path: &str,
    sha: &str,
    who: &ReflectionCaller,
) -> Result<Value, EngineError> {
    let page = HistoryPage::Reflection(path);
    fx.engine.page_version("eng", page, 1, sha, who).await
}

async fn restore(
    fx: &Fx,
    path: &str,
    sha: &str,
    checksum: &str,
    who: &ReflectionCaller,
) -> Result<Value, EngineError> {
    let page = HistoryPage::Reflection(path);
    fx.engine
        .restore_page_version("eng", page, 1, sha, checksum, who)
        .await
}

async fn checksum(fx: &Fx, path: &str) -> String {
    let page = fx.engine.read_reflection("eng", path, &owner()).await;
    page.unwrap()["checksum"].as_str().unwrap().to_string()
}

fn file(fx: &Fx, path: &str) -> String {
    std::fs::read_to_string(fx.root.join("reflections").join(path)).unwrap()
}

fn calls(mock: &MockProvider) -> (usize, usize) {
    (
        mock.file_commits_calls().len(),
        mock.read_file_calls().len(),
    )
}

async fn add(auth: &AuthStore, name: &str, role: Role) {
    auth.add_user(name, name, None, role, "pw12345678")
        .await
        .unwrap();
}

/// Nothing of a page's record is anywhere in `answer`.
fn assert_no_record(answer: &Value) {
    let text = answer.to_string();
    for part in [
        ANNA,
        NAMELESS,
        JORDI,
        "claude-code",
        "changed_",
        "reflected",
        "reflection:",
        "sources",
        "harbor",
    ] {
        assert!(!text.contains(part), "{part}: {text}");
    }
}

#[tokio::test]
async fn a_backup_names_the_editors_of_this_page_and_never_shows_its_message() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    edit(&fx, "a.md", "one", &agent()).await;
    fx.engine
        .write_reflection(&write("wide open.md", "# Other\n"), &signed_in_owner(JORDI))
        .await
        .unwrap();
    let first = commit(&fx, &mock).await;
    edit(&fx, "a.md", "two", &signed_in_owner(ANNA)).await;
    edit(&fx, "a.md", "three", &signed_in_owner(NAMELESS)).await;
    let second = commit(&fx, &mock).await;
    listed(&mock, "a.md", &[&second, &first]);
    let before = calls(&mock);
    let answer = list(&fx, "a.md", &owner()).await.unwrap();
    assert_eq!(calls(&mock), (before.0 + 1, before.1));
    assert_eq!(
        mock.file_commits_calls().last().unwrap(),
        &(second.clone(), "reflections/a.md".to_string(), 1, 20)
    );
    let versions = answer["versions"].as_array().unwrap();
    assert_eq!(versions[0]["authors"], json!(["Anna A", "Someone"]));
    assert_eq!(versions[0]["server_backup"], false);
    assert_eq!(versions[0]["message"], Value::Null);
    let text = answer.to_string();
    for hidden in [ANNA, NAMELESS, "wide open", "Jordi B", "Back up", "octocat"] {
        assert!(!text.contains(hidden), "{hidden}: {text}");
    }
    // The same question again, by somebody else, asks nobody.
    list(&fx, "a.md", &signed_in_owner(JORDI)).await.unwrap();
    assert_eq!(calls(&mock), (before.0 + 1, before.1));
    // A version costs its text and the one before it, once.
    let two = version(&fx, "a.md", &second, &owner()).await.unwrap();
    // One line was edited. Who did it, and when, is in the list by name and
    // nowhere in the text.
    assert_eq!((&two["added"], &two["removed"]), (&json!(1), &json!(1)));
    assert_eq!(two["text"], "# Page\n\nthree\n");
    assert_eq!(two["before"], "# Page\n\none\n");
    assert_no_record(&two);
    assert_eq!(two["writer"], Value::Null);
    assert_eq!(two["restorable"], false, "the text the page has now");
    assert_eq!(calls(&mock), (before.0 + 1, before.1 + 2));
    version(&fx, "a.md", &second, &owner()).await.unwrap();
    let one = version(&fx, "a.md", &first, &owner()).await.unwrap();
    assert_eq!(one["before"], Value::Null);
    assert_eq!(one["restorable"], true);
    assert_eq!(calls(&mock), (before.0 + 1, before.1 + 2));
}

/// A backup from before the names, and one whose message was written by
/// somebody who can push: text, cleaned, and never a login's look-up.
#[tokio::test]
async fn a_backup_without_names_is_the_servers_and_a_forged_one_stays_text() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    edit(&fx, "a.md", "one", &owner()).await;
    let sha = commit(&fx, &mock).await;
    let row = |sha: &str, message: &str| FileCommit {
        sha: sha.into(),
        at: String::new(),
        author_name: None,
        author_login: None,
        message: message.into(),
    };
    mock.set_file_commits(
        "reflections/a.md",
        vec![
            row(&sha, "Back up the Reflection of eng"),
            row(
                "forged",
                "x\n\nEdited by:\nreflections/a.md: u4711@corp.example, \u{202e}Eve",
            ),
        ],
    );
    let answer = list(&fx, "a.md", &owner()).await.unwrap();
    assert_eq!(answer["versions"][0]["authors"], json!([]));
    assert_eq!(answer["versions"][0]["server_backup"], true);
    assert_eq!(answer["versions"][1]["authors"], json!(["Someone", "Eve"]));
}

/// A name somebody chose cannot end its line or speak for another page.
#[tokio::test]
async fn a_hostile_name_names_nobody_on_another_page() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let fx = home(mock.clone()).await;
    let hostile = "Eve, Bob\nreflections/b.md: Mallory";
    let mut names = names();
    names.known.insert(ANNA.into(), hostile.into());
    fx.engine.set_display_names(Arc::new(names));
    edit(&fx, "a.md", "one", &signed_in_owner(ANNA)).await;
    edit(&fx, "b.md", "one", &signed_in_owner(JORDI)).await;
    let sha = commit(&fx, &mock).await;
    for (path, authors) in [
        ("a.md", json!(["Eve Bob reflections/b.md Mallory"])),
        ("b.md", json!(["Jordi B"])),
    ] {
        listed(&mock, path, &[&sha]);
        let answer = list(&fx, path, &owner()).await.unwrap();
        assert_eq!(answer["versions"][0]["authors"], authors);
    }
}

/// The record of a page (who changed it, when, from which sources) is in no
/// version, whoever reads. The page itself still answers it as before.
#[tokio::test]
async fn nobody_gets_the_pages_record_from_its_history() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, auth) = home_beside_harbor(mock.clone(), true).await;
    let plain = write(
        "wide.md",
        "---\ntitle: Wide open\nfreshness: 7 days\n---\n# Wide\n\nFor people.\n\n## Team\n\nFive people.\n",
    );
    fx.engine.write_reflection(&plain, &owner()).await.unwrap();
    let first = commit(&fx, &mock).await;
    let mut sourced = citing_harbor("wide.md");
    // The page's own text, so the sources are the only change.
    sourced.markdown = None;
    fx.engine
        .write_reflection(&sourced, &agent())
        .await
        .unwrap();
    let second = commit(&fx, &mock).await;
    listed(&mock, "wide.md", &[&second, &first]);
    auth.set_domain_visibility("harbor", true, "keeper")
        .await
        .unwrap();
    add(&auth, "vera", Role::Viewer).await;
    add(&auth, "carl", Role::Editor).await;
    add(&auth, "nora", Role::None).await;
    auth.set_reflection_level("nora", ReflectionLevel::Contributor)
        .await
        .unwrap();
    let mut answers = Vec::new();
    for who in [owner(), account("carl"), account("vera"), account("nora")] {
        // Only the record changed: a version all the same, with no change.
        let rows = list(&fx, "wide.md", &who).await.unwrap();
        assert_eq!(rows["versions"].as_array().unwrap().len(), 2);
        let mut shown = version(&fx, "wide.md", &second, &who).await.unwrap();
        assert_no_record(&shown);
        assert_eq!((&shown["added"], &shown["removed"]), (&json!(0), &json!(0)));
        assert_eq!(shown["text"], shown["before"]);
        let text = shown["text"].as_str().unwrap();
        assert!(
            text.starts_with("---\ntitle: Wide open\nfreshness: 7 days\n---\n"),
            "the other keys stay: {text}"
        );
        // The first one says what the page says now, so there is nothing to
        // restore for anybody.
        let old = version(&fx, "wide.md", &first, &who).await.unwrap();
        assert_no_record(&old);
        assert_eq!(old["restorable"], false);
        shown["restorable"] = Value::Null;
        answers.push(shown);
    }
    answers.dedup();
    assert_eq!(answers.len(), 1, "{answers:?}");
    let page = fx.engine.read_reflection("eng", "wide.md", &owner()).await;
    let page = page.unwrap()["markdown"].as_str().unwrap().to_string();
    assert!(page.contains("harbor") && page.contains(ANNA), "{page}");

    // Somebody who reads no engrams here gets no link to the repository.
    let rows = list(&fx, "wide.md", &account("nora")).await.unwrap();
    assert_eq!(rows["versions"][0]["url"], Value::Null, "{rows}");
    auth.set_domain_visibility("eng", true, "keeper")
        .await
        .unwrap();

    // Out of the domain, a warm cache answers vera as the page does.
    let vera = account("vera");
    let read = fx.engine.read_reflection("eng", "wide.md", &vera).await;
    let read = read.unwrap_err().to_string();
    let before = calls(&mock);
    for refused in [
        list(&fx, "wide.md", &vera).await,
        version(&fx, "wide.md", &second, &vera).await,
        restore(&fx, "wide.md", &first, "x", &vera).await,
    ] {
        assert_eq!(refused.unwrap_err().to_string(), read);
    }
    assert_eq!(calls(&mock), before);
}

/// The record is cut out as a key of the frontmatter. Where the frontmatter
/// does not read, nobody can tell what in it is the record, so the version
/// answers a sentence.
#[tokio::test]
async fn a_version_whose_record_cannot_be_cut_out_is_not_shown() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    edit(&fx, "a.md", "now", &owner()).await;
    let now = commit(&fx, &mock).await;
    let record = format!(
        "reflection:\n  _top:\n    changed_at: 2026-12-22T08:22:22Z\n    changed_by:\n    - {ANNA}\n"
    );
    let flow = |open: &str| format!("{open}reflection: {{_top: {{changed_by: [{ANNA}]}}}}}}\n");
    let words = "# Page\n\nold\n";
    let seed = |text: String| {
        mock.add_commit(BTreeMap::from([(
            "reflections/a.md".to_string(),
            text.into_bytes(),
        )]))
    };
    let readable = [
        // Only the record, with either line end.
        (format!("---\n{record}---\n\n{words}"), words.to_string()),
        (
            format!("---\n{record}---\n\n{words}").replace('\n', "\r\n"),
            words.to_string(),
        ),
        (words.to_string(), words.to_string()),
        (
            format!("---\ntitle: T\n{record}status: current\n---\n{words}"),
            format!("---\ntitle: T\nstatus: current\n---\n{words}"),
        ),
        // Twice, as a bad merge leaves it.
        (
            format!("---\n{record}{record}---\n\n{words}"),
            words.to_string(),
        ),
        // Words that begin with a rule are words.
        (
            format!("---\n{record}---\n\n---\n\n{words}"),
            format!("---\n\n{words}"),
        ),
        // A page may open with a list.
        (
            format!("---\n{record}---\n\n- one\n- two\n"),
            "- one\n- two\n".to_string(),
        ),
    ];
    // A record cut in two at its last key, and what is left of it below.
    let cut_at_key = |rest: &str| {
        format!("---\nreflection:\n  _top:\n    changed_by:\n---\n{rest}- {ANNA}\n---\n{words}")
    };
    // One line to the parser, many to a reader.
    let with_ends = |end: &str| format!("---\n{record}---\n\n{words}").replace('\n', end);
    let broken = [
        // Never closed.
        format!("---\n{record}\n{words}"),
        // Something before the opening line.
        format!("\u{feff}---\n{record}---\n\n{words}"),
        format!("\n---\n{record}---\n\n{words}"),
        // No YAML, a flow map, a line that is no key.
        format!("---\ntitle: \"open\n{record}---\n\n{words}"),
        format!("---\n{{reflection: {{_top: {{changed_by: [{ANNA}]}}}}}}\n---\n\n{words}"),
        format!("---\n<<<<<<< ours\n{record}---\n\n{words}"),
        // The record lost its indent, so its lines are keys of their own.
        format!("---\nreflection:\nchanged_by:\n- {ANNA}\n---\n\n{words}"),
        // A second one below the first: whole, never closed, no YAML, flow.
        format!("---\n{record}---\n---\n{record}---\n\n{words}"),
        format!("---\n{record}---\n---\n{record}\n{words}"),
        format!("---\n{record}---\n---\ntitle: \"open\n{record}---\n\n{words}"),
        format!("---\ntitle: T\n---\n{}---\n\n{words}", flow("{")),
        format!("---\ntitle: T\n---\n{}---\n\n{words}", flow("{\n  ")),
        format!("---\ntitle: T\n---\n{}---\n\n{words}", flow("{title: T, ")),
        // The first one closes early, before the record and inside it.
        format!("---\ntitle: T\n---\n{record}---\n\n{words}"),
        format!("---\nreflection:\n  _top:\n---\n    changed_by:\n    - {ANNA}\n---\n{words}"),
        format!("---\nreflection:\n  _top:\n    changed_by:\n---\n    - {ANNA}\n---\n{words}"),
        // Something else than the opening line.
        format!("<<<<<<< ours\n---\n{record}---\n\n{words}"),
        format!("----\n{record}---\n\n{words}"),
        format!("\u{200b}---\n{record}---\n\n{words}"),
        format!("---\n{record}---\n\n{words}").replace('\n', "\r"),
        format!("{words}\n\"reflection\" :\n  _top: {{changed_by: [{ANNA}]}}\n"),
        // Lines of the record moved out of it, or commented out.
        format!("---\ntitle: T\nchanged_by:\n- {ANNA}\n---\n\n{words}"),
        format!("---\ntitle: T\nchanged_at: 2026-12-22T08:22:22Z\n---\n\n{words}"),
        format!("---\ntitle: T\n_page:\n  owner: {ANNA}\n---\n\n{words}"),
        format!("---\ntitle: T\n# changed_by: {ANNA}\n---\n\n{words}"),
        // Code that never ends hides nothing.
        format!("{words}\n```\n\n---\n{record}---\n"),
        // The names below a closing line put into the record.
        cut_at_key("\n    "),
        cut_at_key(""),
        cut_at_key("\n"),
        cut_at_key("<<<<<<< ours\n    "),
        cut_at_key("\n<<<<<<< ours\n"),
        cut_at_key("=======\n>>>>>>> theirs\n\n"),
        cut_at_key("\u{2028}    "),
        // More than one closing line put there.
        cut_at_key("---\n"),
        cut_at_key("---\n---\n"),
        cut_at_key("\n---\n\n---\n    "),
        // Other line ends.
        with_ends("\u{85}"),
        with_ends("\u{2028}"),
        with_ends("\u{2029}"),
        with_ends("\u{b}"),
        with_ends("\u{c}"),
        format!("{words}\nan end\u{2028}changed_by:\u{2028}- {ANNA}\n"),
    ];
    let readable = readable.map(|(text, shown)| (seed(text.clone()), text, shown));
    let broken = broken.map(|text| (seed(text.clone()), text));
    let mut shas = vec![&now];
    shas.extend(broken.iter().map(|(sha, _)| sha));
    shas.extend(readable.iter().map(|(sha, _, _)| sha));
    let path = "a.md";
    listed(&mock, path, &shas);
    // More versions than one page of the list holds.
    let at = |sha: &String| shas.iter().position(|there| *there == sha).unwrap() as u32 / 20 + 1;
    let page = HistoryPage::Reflection(path);
    let who = owner();
    for (sha, text, shown) in &readable {
        let answer = fx.engine.page_version("eng", page, at(sha), sha, &who);
        let answer = answer.await.unwrap();
        assert_eq!(answer["text"], json!(shown), "{text}");
        assert_eq!(answer["restorable"], true, "{text}");
        assert_no_record(&answer);
    }
    for (sha, text) in &broken {
        let answer = fx.engine.page_version("eng", page, at(sha), sha, &who);
        let answer = answer.await.unwrap();
        assert_eq!(answer["text"], Value::Null, "{text}");
        assert!(answer["note"].is_string(), "{answer}");
        assert_eq!(answer["added"], Value::Null);
        assert_eq!(answer["removed"], Value::Null);
        assert_eq!(answer["before"], Value::Null);
        assert_eq!(answer["restorable"], false, "{text}");
        assert_no_record(&answer);
        let sum = checksum(&fx, path).await;
        let refused = fx
            .engine
            .restore_page_version("eng", page, at(sha), sha, &sum, &who)
            .await
            .unwrap_err();
        assert!(matches!(refused, EngineError::Refused(_)), "{refused:?}");
        assert!(!refused.to_string().contains(ANNA), "{refused}");
    }
    // The version after a broken one has nothing to compare with.
    let newest = version(&fx, path, &now, &owner()).await.unwrap();
    assert_eq!(newest["text"], "# Page\n\nnow\n");
    assert_eq!(newest["before"], Value::Null);
    assert_eq!(newest["added"], Value::Null);
    assert!(newest["note"].is_string(), "{newest}");
    assert_no_record(&newest);
}

/// The words of a page may speak of the record.
#[tokio::test]
async fn a_page_that_writes_about_the_record_is_shown() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    let words = "# Pages\n\nThe record is under `reflection:`, and reflection: is one key.\n\n- reflection: what a page keeps\n- others are title, changed_by: and more\n- `changed_by:` names who changed it\n\n```yaml\n---\nreflection:\n  _top:\n    changed_by:\n    - someone\n---\n```\n\n~~~\nchanged_at: today\n~~~\n\nThe end.\n";
    edit(&fx, "a.md", "now", &owner()).await;
    let now = commit(&fx, &mock).await;
    let record = format!("---\nreflection:\n  _top:\n    changed_by:\n    - {ANNA}\n---\n\n");
    let old = mock.add_commit(BTreeMap::from([(
        "reflections/a.md".to_string(),
        format!("{record}{words}").into_bytes(),
    )]));
    listed(&mock, "a.md", &[&now, &old]);
    let answer = version(&fx, "a.md", &old, &owner()).await.unwrap();
    assert_eq!(answer["text"], words, "{answer}");
    assert_eq!(answer["restorable"], true);
    let newest = version(&fx, "a.md", &now, &owner()).await.unwrap();
    assert_eq!(newest["before"], words, "{newest}");
}

/// A page somebody deletes while GitHub is asked stays deleted.
#[tokio::test]
async fn a_page_deleted_during_a_restore_does_not_come_back() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    edit(&fx, "a.md", "one", &owner()).await;
    let first = commit(&fx, &mock).await;
    edit(&fx, "a.md", "two", &owner()).await;
    let second = commit(&fx, &mock).await;
    listed(&mock, "a.md", &[&second, &first]);
    let sum = checksum(&fx, "a.md").await;
    let path = fx.root.join("reflections/a.md");
    let gone = path.clone();
    mock.before_next("read_file", move |_| std::fs::remove_file(&gone).unwrap());
    let refused = restore(&fx, "a.md", &first, &sum, &owner()).await;
    assert!(!path.exists(), "{refused:?}");
    let missing = fx.engine.read_reflection("eng", "a.md", &owner()).await;
    let refused = refused.unwrap_err();
    assert!(matches!(refused, EngineError::NotFound(_)), "{refused:?}");
    assert_eq!(refused.to_string(), missing.unwrap_err().to_string());
}

/// A page that is held back is off the branch: its newest commit is the
/// removal. A curator learns why, a reader learns nothing.
#[tokio::test]
async fn only_a_curator_learns_that_a_page_is_held_back() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, auth) = home_beside_harbor(mock.clone(), true).await;
    fx.engine
        .write_reflection(&citing_harbor("wide.md"), &agent())
        .await
        .unwrap();
    let first = commit(&fx, &mock).await;
    auth.set_domain_visibility("harbor", true, "keeper")
        .await
        .unwrap();
    let removed = commit(&fx, &mock).await;
    assert_eq!(fx.engine.reflection_backup_held_back("eng"), ["wide.md"]);
    listed(&mock, "wide.md", &[&removed, &first]);
    add(&auth, "vera", Role::Viewer).await;
    add(&auth, "carl", Role::Editor).await;
    for (who, curates) in [(account("carl"), true), (account("vera"), false)] {
        let answer = list(&fx, "wide.md", &who).await.unwrap();
        let versions = answer["versions"].as_array().unwrap();
        assert_eq!(versions.len(), 1, "{answer}");
        assert_eq!(versions[0]["commit"], json!(first));
        assert_eq!(answer.get("newer_here").is_some(), curates, "{answer}");
        assert_eq!(answer.get("held").is_some(), curates, "{answer}");
        assert!(!answer.to_string().contains("harbor"), "{answer}");
        let gone = version(&fx, "wide.md", &removed, &who).await.unwrap_err();
        assert!(matches!(gone, EngineError::NotFound(_)), "{gone:?}");
        assert!(!gone.to_string().contains("held"), "{gone}");
    }
    let curator = list(&fx, "wide.md", &account("carl")).await.unwrap();
    assert_eq!(curator["newer_here"], true);
    let held = curator["held"].as_str().unwrap();
    assert!(held.contains("sources"), "{held}");
}

/// A page is held back too when nobody can tell what it cites. Settling its
/// sources would not help then, so the sentence names the other reason.
#[tokio::test]
async fn a_page_held_for_a_frontmatter_nobody_can_read_says_so() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, auth) = home_beside_harbor(mock.clone(), true).await;
    edit(&fx, "a.md", "one", &owner()).await;
    let first = commit(&fx, &mock).await;
    let healthy = file(&fx, "a.md");
    add(&auth, "carl", Role::Editor).await;
    add(&auth, "vera", Role::Viewer).await;
    for broken in [
        "---\ntitle: A\n\n# A\n\nnever closed\n",
        "---\nreflection: gone\n---\n\n# A\n",
    ] {
        std::fs::write(fx.root.join("reflections/a.md"), broken).unwrap();
        let (logs, guard) = crate::support::capture_logs();
        let removed = commit(&fx, &mock).await;
        drop(guard);
        let lines = logs.lines();
        let line = lines.iter().find(|l| l.contains("held back a.md")).unwrap();
        assert!(
            line.starts_with("WARN") && line.contains("cannot be read in full"),
            "{line}"
        );
        assert_eq!(fx.engine.reflection_backup_held_back("eng"), ["a.md"]);
        listed(&mock, "a.md", &[&removed, &first]);
        let answer = list(&fx, "a.md", &account("carl")).await.unwrap();
        let held = answer["held"].as_str().unwrap();
        assert!(
            held.contains("frontmatter") && !held.contains("fewer people"),
            "{held}"
        );
        let reader = list(&fx, "a.md", &account("vera")).await.unwrap();
        assert!(reader.get("held").is_none(), "{reader}");
        std::fs::write(fx.root.join("reflections/a.md"), &healthy).unwrap();
        commit(&fx, &mock).await;
        let answer = list(&fx, "a.md", &account("carl")).await.unwrap();
        assert_eq!(answer["held"], Value::Null, "{answer}");
    }
}

#[tokio::test]
async fn a_curator_sees_that_the_page_changed_since_its_backup() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let fx = home(mock.clone()).await;
    edit(&fx, "a.md", "one", &owner()).await;
    // Before the first backup there is nothing to ask GitHub for.
    let answer = list(&fx, "a.md", &owner()).await.unwrap();
    assert_eq!(
        answer,
        json!({
            "connected": true, "versions": [], "more": false,
            "newer_here": true, "held": null,
        })
    );
    assert_eq!(calls(&mock).0, 0);
    let sha = commit(&fx, &mock).await;
    listed(&mock, "a.md", &[&sha]);
    let answer = list(&fx, "a.md", &owner()).await.unwrap();
    assert_eq!(answer["newer_here"], false);
    edit(&fx, "a.md", "two", &owner()).await;
    let answer = list(&fx, "a.md", &owner()).await.unwrap();
    assert_eq!(answer["newer_here"], true);
    assert_eq!(calls(&mock).0, 1);
}

/// The old words come back; what the page says about itself, and the sources
/// its sections have today, stay.
#[tokio::test]
async fn a_restore_keeps_todays_settings_and_sources() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    let old = "---\nfreshness: 1 day\n---\n# Deploy\n\n## Night\n\nOld words.\n";
    fx.engine
        .write_reflection(&write("a.md", old), &owner())
        .await
        .unwrap();
    let first = commit(&fx, &mock).await;
    let text = file(&fx, "a.md");
    let id = read_provenance(&text)
        .keys()
        .find(|id| text.contains(&format!("r:{id}")))
        .unwrap()
        .clone();
    let mut now = write(
        "a.md",
        &format!(
            "---\nfreshness: 7 days\n---\n# Deploy\n\n## Night\n<!-- r:{id} -->\n\nNew words.\n"
        ),
    );
    now.sources = BTreeMap::from([("Night".to_string(), vec!["runbooks/deploy".to_string()])]);
    fx.engine.write_reflection(&now, &agent()).await.unwrap();
    let second = commit(&fx, &mock).await;
    listed(&mock, "a.md", &[&second, &first]);

    let stale = restore(&fx, "a.md", &first, "not it", &owner())
        .await
        .unwrap_err();
    assert!(
        matches!(&stale, EngineError::Conflict(m) if m.starts_with("stale edit")),
        "{stale:?}"
    );
    assert!(file(&fx, "a.md").contains("New words."));

    let sum = checksum(&fx, "a.md").await;
    let same = restore(&fx, "a.md", &second, &sum, &owner())
        .await
        .unwrap_err();
    assert!(matches!(same, EngineError::Refused(_)), "{same:?}");
    let before = crystalline_core::time::now().rfc3339_secs_z();
    restore(&fx, "a.md", &first, &sum, &signed_in_owner(JORDI))
        .await
        .unwrap();
    let text = file(&fx, "a.md");
    assert!(text.contains("Old words.") && !text.contains("New words."));
    assert!(
        text.contains("freshness: 7 days") && !text.contains("1 day\n"),
        "{text}"
    );
    let record = &read_provenance(&text)[&id];
    assert_eq!(record.sources.len(), 1, "{text}");
    assert!(record.changed_by.contains(&JORDI.to_string()), "{text}");
    assert!(record.changed_at.as_ref() >= Some(&before), "{text}");
    // The next backup names who restored it.
    let message = backed_up(&fx, &mock).await;
    assert!(message.ends_with("reflections/a.md: Jordi B"), "{message}");
}

#[tokio::test]
async fn who_may_not_edit_the_page_is_offered_no_restore() {
    let mock = Arc::new(MockProvider::new());
    main_commit(&mock);
    let (fx, auth) = home_beside_harbor(mock.clone(), true).await;
    edit(&fx, "a.md", "one", &owner()).await;
    fx.engine
        .write_reflection(&write("PACT.md", "# Pact\n\n## Rules\n\nOne.\n"), &agent())
        .await
        .unwrap();
    let first = commit(&fx, &mock).await;
    edit(&fx, "a.md", "two", &owner()).await;
    fx.engine
        .write_reflection(&write("PACT.md", "# Pact\n\n## Rules\n\nTwo.\n"), &agent())
        .await
        .unwrap();
    let second = commit(&fx, &mock).await;
    listed(&mock, "a.md", &[&second, &first]);
    listed(&mock, "PACT.md", &[&second, &first]);
    add(&auth, "vera", Role::Viewer).await;
    add(&auth, "nora", Role::None).await;
    auth.set_reflection_level("nora", ReflectionLevel::Contributor)
        .await
        .unwrap();
    for (who, path, may) in [
        ("vera", "a.md", false),
        ("vera", "PACT.md", false),
        ("nora", "a.md", true),
        // The pact is a curator's.
        ("nora", "PACT.md", false),
    ] {
        let who = account(who);
        let shown = version(&fx, path, &first, &who).await.unwrap();
        assert_eq!(shown["restorable"], may, "{path} {who:?}");
        let sum = checksum(&fx, path).await;
        let before = file(&fx, path);
        let done = restore(&fx, path, &first, &sum, &who).await;
        if may {
            done.unwrap();
        } else {
            let refused = done.unwrap_err();
            assert!(matches!(refused, EngineError::Forbidden(_)), "{refused:?}");
            assert_eq!(file(&fx, path), before);
        }
    }
}

#[tokio::test]
async fn a_retired_page_is_not_restored() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    edit(&fx, "a.md", "one", &owner()).await;
    let first = commit(&fx, &mock).await;
    edit(&fx, "a.md", "two", &owner()).await;
    let mut retire = write("a.md", "");
    retire.action = Some("retire".into());
    retire.markdown = None;
    fx.engine.write_reflection(&retire, &owner()).await.unwrap();
    let second = commit(&fx, &mock).await;
    listed(&mock, "a.md", &[&second, &first]);
    let shown = version(&fx, "a.md", &first, &owner()).await.unwrap();
    assert_eq!(shown["restorable"], false);
    let sum = checksum(&fx, "a.md").await;
    let refused = restore(&fx, "a.md", &first, &sum, &owner())
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::Refused(_)), "{refused:?}");
}

#[tokio::test]
async fn visitors_agents_and_commits_of_elsewhere_are_refused_without_a_question() {
    let mock = Arc::new(MockProvider::new());
    let fx = home_with_names(&mock).await;
    edit(&fx, "ä b.md", "one", &owner()).await;
    let sha = commit(&fx, &mock).await;
    listed(&mock, "ä b.md", &[&sha]);
    list(&fx, "ä b.md", &owner()).await.unwrap();
    assert_eq!(
        mock.file_commits_calls().last().unwrap().1,
        "reflections/ä b.md"
    );
    version(&fx, "ä b.md", &sha, &owner()).await.unwrap();
    let before = calls(&mock);
    for who in [
        ReflectionCaller::person(Scope::Anonymous, "anonymous"),
        agent(),
    ] {
        for path in ["ä b.md", "nope.md"] {
            let refused = list(&fx, path, &who).await.unwrap_err();
            assert!(matches!(refused, EngineError::Forbidden(_)), "{refused:?}");
        }
    }
    let main = mock.branch_commit("main").unwrap();
    let other = version(&fx, "ä b.md", &main, &owner()).await.unwrap_err();
    assert!(matches!(other, EngineError::NotFound(_)), "{other:?}");
    let missing = list(&fx, "nope.md", &owner()).await.unwrap_err();
    let read = fx.engine.read_reflection("eng", "nope.md", &owner()).await;
    assert_eq!(missing.to_string(), read.unwrap_err().to_string());
    assert_eq!(calls(&mock), before);
}

#[tokio::test]
async fn a_reflection_without_github_has_no_history() {
    let fx = reflecting().await;
    edit(&fx, "a.md", "one", &owner()).await;
    assert_eq!(
        list(&fx, "a.md", &owner()).await.unwrap(),
        json!({ "connected": false, "versions": [], "more": false })
    );
}

/// What a connected server serves has its history there. The owner of this
/// machine is told so plainly, and nobody else that the domain exists.
#[tokio::test]
async fn a_domain_of_a_connected_server_has_no_history_here() {
    let fx = reflecting().await;
    crate::personal::connect_team(&fx, axum::Router::new()).await;
    for page in [
        HistoryPage::Engram("guides/onboarding"),
        HistoryPage::Reflection("a.md"),
    ] {
        assert_eq!(
            fx.engine
                .page_history("corp", page, 1, &owner())
                .await
                .unwrap(),
            json!({ "connected": false, "versions": [], "more": false })
        );
        // For anybody else it is a domain nobody registered.
        let mut answers = Vec::new();
        for domain in ["corp", "nowhere"] {
            let refused = fx
                .engine
                .page_history(domain, page, 1, &account("ann"))
                .await
                .unwrap_err();
            answers.push(refused.to_string().replace(domain, "-"));
        }
        assert_eq!(answers[0], answers[1]);
    }
}

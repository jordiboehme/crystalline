//! Replacing a Reflection folder from its backup, with the old folder set
//! aside first, against the in-memory forge and a folder on disk.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crystalline_core::reflection::{PROVENANCE_KEY, section_hash, seed_baseline, split_sections};
use crystalline_remote::RemoteError;
use crystalline_remote::provider::OriginSpec;
use crystalline_remote::reflections_backup::{
    BACKUP_BRANCH, BackupOutcome, accept_head, backup_collected, collect_backup,
};
use crystalline_remote::reflections_restore::{
    Fetched, SkippedLarge, begin, difference, fetch, fetch_and_write, finish, put_back, replace,
    set_aside, set_aside_name, set_aside_path,
};

use crate::mock::MockProvider;

const NAME: &str = "20261221T140200Z-0a1b2c3d";
const FIVE_MIB: usize = 5 * 1024 * 1024;

type Tree = BTreeMap<String, Vec<u8>>;

struct Fx {
    tmp: tempfile::TempDir,
    mock: MockProvider,
    spec: OriginSpec,
}

impl Fx {
    /// A folder with `live` in it and a backup branch with `backup`, both by
    /// their paths below `reflections/`.
    fn new(live: &[(&str, &str)], backup: &[(&str, &str)]) -> Fx {
        let fx = Fx {
            tmp: tempfile::tempdir().unwrap(),
            mock: MockProvider::new(),
            spec: OriginSpec {
                repo: "team/knowledge".to_string(),
                subpath: None,
                branch: "main".to_string(),
            },
        };
        std::fs::create_dir_all(fx.root()).unwrap();
        for (inner, text) in live {
            fx.write(inner, text);
        }
        fx.set_backup(
            backup
                .iter()
                .map(|(inner, text)| (format!("reflections/{inner}"), text.as_bytes().to_vec()))
                .collect(),
        );
        begin(&fx.state_dir()).unwrap();
        fx
    }

    fn set_backup(&self, files: Tree) -> String {
        let commit = self.mock.add_commit(files, None);
        self.mock.set_branch(BACKUP_BRANCH, &commit);
        commit
    }

    fn root(&self) -> PathBuf {
        self.tmp.path().join("domain")
    }

    fn folder(&self) -> PathBuf {
        self.root().join("reflections")
    }

    fn state_dir(&self) -> PathBuf {
        self.tmp.path().join("state")
    }

    fn aside(&self) -> PathBuf {
        set_aside_path(&self.state_dir(), NAME)
    }

    fn write(&self, inner: &str, text: &str) {
        write(&self.folder().join(inner), text);
    }

    fn live(&self) -> Tree {
        tree(&self.folder())
    }

    async fn fetched(&self) -> Fetched {
        fetch(&self.mock, &self.spec).await.unwrap()
    }

    fn set_aside(&self) -> Result<(), RemoteError> {
        set_aside(&self.root(), &self.state_dir(), NAME)
    }

    async fn replace(&self, keep: &[&str]) -> Result<(), RemoteError> {
        let keep: BTreeSet<String> = keep.iter().map(|k| k.to_string()).collect();
        replace(
            &self.spec,
            &self.root(),
            &self.state_dir(),
            NAME,
            &self.fetched().await,
            &keep,
        )
    }

    fn put_back(&self) -> Result<(), RemoteError> {
        put_back(&self.root(), &self.state_dir(), NAME)
    }
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// Every file under `folder`, hidden ones included.
fn tree(folder: &Path) -> Tree {
    fn walk(base: &Path, dir: &Path, out: &mut Tree) {
        for entry in std::fs::read_dir(dir).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                let rel = path.strip_prefix(base).unwrap().to_str().unwrap();
                out.insert(rel.replace('\\', "/"), std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = Tree::new();
    walk(folder, folder, &mut out);
    out
}

fn expected(files: &[(&str, &str)]) -> Tree {
    files
        .iter()
        .map(|(inner, text)| (inner.to_string(), text.as_bytes().to_vec()))
        .collect()
}

/// A page whose one section reads as last reflected, so a baseline is
/// seeded for it.
fn reflected_page(text: &str) -> String {
    let body = format!("# Page\n\n## Part\n<!-- r:aaaa1111 -->\n\n{text}\n");
    let section = split_sections(&body)
        .into_iter()
        .find(|s| s.id.as_deref() == Some("aaaa1111"))
        .unwrap();
    let page = format!(
        "---\n{PROVENANCE_KEY}:\n  aaaa1111:\n    reflected: {}\n---\n{body}",
        section_hash(&section.text)
    );
    assert!(!seed_baseline(&page).is_empty(), "{page}");
    page
}

const LIVE: [(&str, &str); 7] = [
    ("same.md", "# Same\n"),
    (".reflected/same.md", "the old baseline of same"),
    ("roadmap.md", "# Roadmap, edited here\n"),
    (".reflected/roadmap.md", "the old baseline of roadmap"),
    ("deep/draft.md", "# Draft\n"),
    ("deep/draft.threads.md", "threads"),
    (".reflected/deep/draft.md", "the old baseline of draft"),
];

const BACKUP: [(&str, &str); 3] = [
    ("same.md", "# Same\n"),
    ("roadmap.md", "# Roadmap\n"),
    ("new/page.md", "# New\n"),
];

/// [`LIVE`] after a replace with [`BACKUP`].
fn replaced() -> Tree {
    expected(&[
        ("same.md", "# Same\n"),
        (".reflected/same.md", "the old baseline of same"),
        ("roadmap.md", "# Roadmap\n"),
        ("new/page.md", "# New\n"),
    ])
}

#[tokio::test]
async fn the_folder_reads_as_the_backup_afterwards() {
    let fx = Fx::new(&LIVE, &BACKUP);
    fx.set_aside().unwrap();
    fx.replace(&[]).await.unwrap();
    assert_eq!(fx.live(), replaced());
    assert!(!fx.folder().join("deep").exists(), "no empty folder stays");

    // Repeated, it changes nothing.
    fx.replace(&[]).await.unwrap();
    assert_eq!(fx.live(), replaced());

    let fetched = fx.fetched().await;
    finish(&fx.spec, &fx.root(), &fx.state_dir(), fetched).unwrap();
    assert_eq!(collect_backup(&fx.spec, &fx.root()).unwrap().len(), 3);
}

#[tokio::test]
async fn a_changed_page_gets_the_baseline_of_the_new_page() {
    let page = reflected_page("From the backup.");
    let fx = Fx::new(
        &[
            ("a.md", "# Old\n"),
            (".reflected/a.md", "old baseline"),
            ("PACT.md", "# Old pact\n"),
            (".reflected/PACT.md", "old pact baseline"),
        ],
        &[("a.md", &page), ("PACT.md", "# Pact\n")],
    );
    fx.set_aside().unwrap();
    fx.replace(&[]).await.unwrap();
    assert_eq!(
        fx.live(),
        expected(&[
            ("a.md", &page),
            (".reflected/a.md", &seed_baseline(&page)),
            ("PACT.md", "# Pact\n"),
        ])
    );
}

#[tokio::test]
async fn held_pages_stay_as_they_are() {
    let mut live = LIVE.to_vec();
    live.push(("assets/held.png", "picture"));
    let fx = Fx::new(&live, &BACKUP);
    fx.set_aside().unwrap();
    // roadmap.md is on the branch from before it was held.
    fx.replace(&[
        "deep/draft.md",
        "deep/draft.threads.md",
        "assets/held.png",
        "roadmap.md",
        "new/page.md",
    ])
    .await
    .unwrap();
    let mut want = expected(&live);
    want.extend(expected(&[("new/page.md", "# New\n")]));
    assert_eq!(fx.live(), want, "a held page that is missing still comes");
}

#[tokio::test]
async fn a_too_large_file_keeps_its_local_copy() {
    let fx = Fx::new(&[("assets/demo.png", "the local copy")], &[]);
    let large = vec![b'x'; FIVE_MIB + 1];
    fx.set_backup(BTreeMap::from([
        ("reflections/a.md".to_string(), b"# A\n".to_vec()),
        ("reflections/assets/demo.png".to_string(), large),
    ]));
    let too_large = vec![SkippedLarge {
        path: "assets/demo.png".to_string(),
        bytes: FIVE_MIB as u64 + 1,
    }];
    let diff = difference(&fx.spec, &fx.root(), &fx.fetched().await).unwrap();
    assert_eq!(diff.too_large, too_large);
    assert!(diff.only_here.is_empty(), "{diff:?}");
    fx.set_aside().unwrap();
    fx.replace(&[]).await.unwrap();
    assert_eq!(
        fx.live(),
        expected(&[("a.md", "# A\n"), ("assets/demo.png", "the local copy")])
    );
}

#[tokio::test]
async fn an_empty_or_missing_backup_changes_nothing() {
    let fx = Fx::new(&LIVE, &[]);
    fx.set_aside().unwrap();
    assert!(fx.fetched().await.is_empty());
    let refused = fx.replace(&[]).await.unwrap_err();
    assert!(matches!(refused, RemoteError::Refused(_)), "{refused}");
    assert!(refused.to_string().contains("holds nothing"), "{refused}");
    assert_eq!(fx.live(), expected(&LIVE));

    fx.mock.delete_branch_by_hand(BACKUP_BRANCH);
    assert_eq!(fx.fetched().await.commit(), None);
    fx.replace(&[]).await.unwrap_err();
    assert_eq!(fx.live(), expected(&LIVE));
}

#[tokio::test]
async fn only_this_domains_files_count() {
    let mut fx = Fx::new(&LIVE, &[]);
    fx.spec.subpath = Some("kb/eng".to_string());
    fx.set_backup(BTreeMap::from([(
        "kb/ops/reflections/a.md".to_string(),
        b"# Ops\n".to_vec(),
    )]));
    fx.set_aside().unwrap();
    fx.replace(&[]).await.unwrap_err();
    assert_eq!(fx.live(), expected(&LIVE), "another domain is no backup");

    let commit = fx.set_backup(BTreeMap::from([
        ("kb/ops/reflections/a.md".to_string(), b"# Ops\n".to_vec()),
        ("kb/eng/reflections/b.md".to_string(), b"# Eng\n".to_vec()),
    ]));
    let diff = difference(&fx.spec, &fx.root(), &fx.fetched().await).unwrap();
    assert_eq!((diff.files, diff.commit), (1, Some(commit)));
    fx.replace(&[]).await.unwrap();
    assert_eq!(fx.live(), expected(&[("b.md", "# Eng\n")]));
}

#[tokio::test]
async fn the_difference_names_what_the_backup_would_change() {
    let mut live = LIVE.to_vec();
    live.push(("stray.txt", "no part of a Reflection"));
    let fx = Fx::new(&live, &BACKUP);
    let diff = difference(&fx.spec, &fx.root(), &fx.fetched().await).unwrap();
    assert_eq!(diff.only_here, ["deep/draft.md", "deep/draft.threads.md"]);
    assert_eq!(diff.differs, ["roadmap.md"]);
    assert_eq!(diff.files, 3);
    assert_eq!(diff.commit, fx.mock.branch_commit(BACKUP_BRANCH));
    assert_eq!(fx.live(), expected(&live), "nothing is written");
}

#[tokio::test]
async fn nothing_is_replaced_before_the_old_folder_is_set_aside() {
    let fx = Fx::new(&LIVE, &BACKUP);
    fx.replace(&[]).await.unwrap_err();
    assert_eq!(fx.live(), expected(&LIVE));
    // Nor without the marker that keeps the Reflection closed.
    fx.set_aside().unwrap();
    crystalline_remote::reflections_restore::take_back(&fx.state_dir()).unwrap();
    fx.replace(&[]).await.unwrap_err();
    assert_eq!(fx.live(), expected(&LIVE));
}

#[test]
fn setting_aside_twice_gives_two_copies() {
    let fx = Fx::new(&LIVE, &[]);
    let (first, second) = (set_aside_name(), set_aside_name());
    assert_ne!(first, second, "two in the same second");
    assert!(
        first[..16].ends_with('Z') && first.starts_with("20"),
        "{first}"
    );
    set_aside(&fx.root(), &fx.state_dir(), &first).unwrap();
    fx.write("same.md", "# Changed\n");
    set_aside(&fx.root(), &fx.state_dir(), &second).unwrap();
    let copy = |name: &str| tree(&set_aside_path(&fx.state_dir(), name).join("reflections"));
    assert_eq!(copy(&first), expected(&LIVE), "baselines included");
    assert_eq!(copy(&second)["same.md"], b"# Changed\n");
    assert_eq!(copy(&second).len(), LIVE.len());
}

#[test]
fn a_name_that_leaves_the_folder_is_refused() {
    let fx = Fx::new(&LIVE, &[]);
    for name in ["", "..", "../x", "a/b", "/abs", "a\\b", "C:x", "."] {
        set_aside(&fx.root(), &fx.state_dir(), name).unwrap_err();
        put_back(&fx.root(), &fx.state_dir(), name).unwrap_err();
    }
    assert_eq!(fx.live(), expected(&LIVE));
}

#[tokio::test]
async fn an_unfinished_copy_is_completed_and_never_taken_for_finished() {
    let fx = Fx::new(&LIVE, &BACKUP);
    // A crash left one file whole, one of an older state, one half written.
    let copy = fx.aside().join("reflections");
    write(&copy.join("same.md"), "# Same\n");
    write(&copy.join("roadmap.md"), "# Roadmap, an older state\n");
    write(&copy.join(".draft.md.restore.tmp"), "# Dr");
    fx.replace(&[]).await.unwrap_err();
    fx.put_back().unwrap();
    assert_eq!(fx.live(), expected(&LIVE), "it is not put back either");

    fx.set_aside().unwrap();
    assert_eq!(tree(&copy), expected(&LIVE));
    fx.replace(&[]).await.unwrap();
    fx.put_back().unwrap();
    assert_eq!(fx.live(), expected(&LIVE));
}

#[tokio::test]
async fn a_finished_copy_is_not_taken_again() {
    let fx = Fx::new(&LIVE, &BACKUP);
    fx.set_aside().unwrap();
    let copy = tree(&fx.aside());
    // The replace stopped half way.
    fx.write("roadmap.md", "# Roadmap\n");
    std::fs::remove_file(fx.folder().join("deep/draft.md")).unwrap();
    fx.set_aside().unwrap();
    assert_eq!(tree(&fx.aside()), copy);
}

#[tokio::test]
async fn a_failed_write_deletes_nothing_and_the_next_try_finishes() {
    let fx = Fx::new(&LIVE, &BACKUP);
    fx.set_aside().unwrap();
    // The last file of the backup cannot be written.
    let blocked = fx.folder().join(".same.md.restore.tmp");
    std::fs::create_dir_all(&blocked).unwrap();
    fx.write("same.md", "# Same, edited\n");
    fx.replace(&[]).await.unwrap_err();
    let half = fx.live();
    assert_eq!(half["roadmap.md"], b"# Roadmap\n", "it had begun");
    assert!(half.contains_key("deep/draft.md"), "nothing is deleted yet");
    assert!(half.contains_key(".reflected/deep/draft.md"));

    std::fs::remove_dir(&blocked).unwrap();
    fx.set_aside().unwrap();
    fx.replace(&[]).await.unwrap();
    let mut want = replaced();
    want.remove(".reflected/same.md");
    assert_eq!(fx.live(), want);
}

/// Each state a crash can leave between two file operations, continued.
#[tokio::test]
async fn a_crash_between_two_files_ends_in_the_same_folder() {
    let page = reflected_page("From the backup.");
    let live = [
        ("a.md", "# Old\n"),
        (".reflected/a.md", "old baseline"),
        ("b.md", "# Gone\n"),
        (".reflected/b.md", "gone baseline"),
    ];
    let seeded = seed_baseline(&page);
    let want = expected(&[("a.md", page.as_str()), (".reflected/a.md", &seeded)]);
    let states: [&[(&str, &str)]; 4] = [
        // The new baseline is there, the page is not.
        &[
            ("a.md", "# Old\n"),
            (".reflected/a.md", &seeded),
            ("b.md", "# Gone\n"),
            (".reflected/b.md", "gone baseline"),
        ],
        // The page is there, nothing is deleted.
        &[
            ("a.md", &page),
            (".reflected/a.md", &seeded),
            ("b.md", "# Gone\n"),
            (".reflected/b.md", "gone baseline"),
        ],
        // The page is deleted, its baseline is not.
        &[
            ("a.md", &page),
            (".reflected/a.md", &seeded),
            (".reflected/b.md", "gone baseline"),
        ],
        // A temp file of a write that never ended.
        &[
            ("a.md", &page),
            (".reflected/a.md", &seeded),
            (".a.md.restore.tmp", "# Pa"),
        ],
    ];
    for state in states {
        let fx = Fx::new(&live, &[("a.md", &page)]);
        fx.set_aside().unwrap();
        std::fs::remove_dir_all(fx.folder()).unwrap();
        for (inner, text) in state {
            fx.write(inner, text);
        }
        fx.set_aside().unwrap();
        fx.replace(&[]).await.unwrap();
        assert_eq!(fx.live(), want, "from {state:?}");
        fx.put_back().unwrap();
        assert_eq!(fx.live(), expected(&live), "from {state:?}");
    }
}

#[tokio::test]
async fn put_back_gives_the_exact_old_folder_and_keeps_the_copy() {
    let fx = Fx::new(&LIVE, &BACKUP);
    fx.set_aside().unwrap();
    let copy = tree(&fx.aside().join("reflections"));
    fx.replace(&[]).await.unwrap();
    fx.put_back().unwrap();
    assert_eq!(fx.live(), expected(&LIVE));
    assert!(!fx.folder().join("new").exists());
    assert_eq!(tree(&fx.aside().join("reflections")), copy);
    fx.put_back().unwrap();
    assert_eq!(fx.live(), expected(&LIVE));
}

#[tokio::test]
async fn without_a_folder_put_back_removes_what_the_backup_brought() {
    let fx = Fx::new(&[], &BACKUP);
    fx.set_aside().unwrap();
    fx.replace(&[]).await.unwrap();
    assert_eq!(fx.live().len(), 3);
    fx.put_back().unwrap();
    assert_eq!(fx.live(), Tree::new());
}

#[tokio::test]
async fn a_damaged_copy_is_not_put_back() {
    let fx = Fx::new(&LIVE, &BACKUP);
    fx.set_aside().unwrap();
    fx.replace(&[]).await.unwrap();
    write(&fx.aside().join("reflections/same.md"), "damaged");
    fx.put_back().unwrap_err();
    assert_eq!(fx.live(), replaced(), "nothing is touched");
}

/// Taking it for an unfinished copy would copy a half replaced folder over
/// the old one.
#[tokio::test]
async fn a_listing_that_cannot_be_read_stops_every_step() {
    let fx = Fx::new(&LIVE, &BACKUP);
    fx.set_aside().unwrap();
    write(&fx.aside().join("complete.json"), "{ half");
    let copy = tree(&fx.aside());
    fx.write("same.md", "# Changed\n");
    let live = fx.live();
    fx.set_aside().unwrap_err();
    fx.replace(&[]).await.unwrap_err();
    fx.put_back().unwrap_err();
    assert_eq!((tree(&fx.aside()), fx.live()), (copy, live));
}

/// A page changed on disk between the copy and the replace, as when the
/// server was down in between, has no copy in the set-aside folder.
#[tokio::test]
async fn an_edit_made_after_the_copy_is_kept_beside_it() {
    let fx = Fx::new(&LIVE, &BACKUP);
    fx.set_aside().unwrap();
    fx.write("roadmap.md", "# Roadmap, edited late\n");
    fx.write("deep/late.md", "# Late\n");
    fx.set_aside().unwrap();
    fx.replace(&[]).await.unwrap();
    assert_eq!(fx.live(), replaced());
    let later = expected(&[
        ("roadmap.md", "# Roadmap, edited late\n"),
        ("deep/late.md", "# Late\n"),
    ]);
    assert_eq!(tree(&fx.aside().join("later")), later);

    // The same for a page written before the folder is put back.
    fx.write("new/page.md", "# New, edited\n");
    fx.write("roadmap.md", "# Roadmap, edited again\n");
    fx.put_back().unwrap();
    assert_eq!(fx.live(), expected(&LIVE));
    let kept = tree(&fx.aside());
    for text in ["# New, edited\n", "# Roadmap, edited again\n", "# Late\n"] {
        assert!(kept.values().any(|b| b == text.as_bytes()), "{text}");
    }
}

/// A name that differs only in case is one file on macOS and Windows. The
/// page the backup brought must not go with the old name.
#[tokio::test]
async fn a_page_spelled_in_another_case_is_not_lost() {
    let live = [("Guides/Plan.md", "# Old\n")];
    let fx = Fx::new(&live, &[("guides/plan.md", "# Plan\n")]);
    fx.set_aside().unwrap();
    fx.replace(&[]).await.unwrap();
    assert_eq!(fx.live(), expected(&[("guides/plan.md", "# Plan\n")]));
    fx.put_back().unwrap();
    assert_eq!(fx.live(), expected(&live));
}

/// Two pages of the backup whose names differ only in case cannot both be
/// restored on such a disk: nothing may be deleted then.
#[tokio::test]
async fn two_names_for_one_file_delete_nothing() {
    let fx = Fx::new(&LIVE, &[("a.md", "# Small\n"), ("A.md", "# Capital\n")]);
    fx.set_aside().unwrap();
    write(&fx.tmp.path().join("probe"), "");
    let folds = fx.tmp.path().join("PROBE").exists();
    let result = fx.replace(&[]).await;
    if folds {
        result.unwrap_err();
        assert!(fx.live().contains_key("deep/draft.md"));
        fx.put_back().unwrap();
        assert_eq!(fx.live(), expected(&LIVE));
    } else {
        result.unwrap();
        assert_eq!(fx.live().len(), 2);
    }
}

#[tokio::test]
async fn a_backup_with_two_folders_of_the_name_is_refused() {
    let fx = Fx::new(&LIVE, &[]);
    fx.set_backup(BTreeMap::from([
        ("reflections/a.md".to_string(), b"# A\n".to_vec()),
        ("Reflections/a.md".to_string(), b"# Other\n".to_vec()),
    ]));
    fx.set_aside().unwrap();
    fx.replace(&[]).await.unwrap_err();
    assert_eq!(fx.live(), expected(&LIVE));
}

#[tokio::test]
async fn a_stray_file_stays_and_is_set_aside_too() {
    let mut live = LIVE.to_vec();
    live.push(("stray.txt", "no part of a Reflection"));
    let fx = Fx::new(&live, &BACKUP);
    fx.set_aside().unwrap();
    fx.replace(&[]).await.unwrap();
    assert!(fx.live().contains_key("stray.txt"));
    assert!(fx.aside().join("reflections/stray.txt").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_is_never_followed() {
    use std::os::unix::fs::symlink;
    let backup = [("a.md", "# A\n"), ("linked/page.md", "# From the backup\n")];

    // A folder inside the Reflection.
    let fx = Fx::new(&LIVE, &backup);
    let outside = fx.tmp.path().join("outside");
    write(&outside.join("page.md"), "outside");
    write(&outside.join("extra.md"), "outside");
    symlink(&outside, fx.folder().join("linked")).unwrap();
    fx.set_aside().unwrap();
    let refused = fx.replace(&[]).await.unwrap_err();
    assert!(refused.to_string().contains("link"), "{refused}");
    assert!(!fx.folder().join("a.md").exists(), "refused before a write");

    // One the backup does not name stays as it is, with its baseline.
    symlink(outside.join("page.md"), fx.folder().join("own.md")).unwrap();
    fx.write(".reflected/own.md", "its baseline");
    fx.set_backup(BTreeMap::from([(
        "reflections/a.md".to_string(),
        b"# A\n".to_vec(),
    )]));
    fx.replace(&[]).await.unwrap();
    assert!(fx.folder().join(".reflected/own.md").exists());
    fx.put_back().unwrap();
    assert_eq!(
        tree(&outside),
        expected(&[("page.md", "outside"), ("extra.md", "outside")])
    );

    // The file itself.
    std::fs::remove_file(fx.folder().join("linked")).unwrap();
    symlink(outside.join("page.md"), fx.folder().join("a.md")).unwrap();
    fx.replace(&[]).await.unwrap_err();

    // The Reflection folder.
    let fx = Fx::new(&[], &backup);
    symlink(&outside, fx.folder()).unwrap();
    fx.set_aside().unwrap_err();
    difference(&fx.spec, &fx.root(), &fx.fetched().await).unwrap_err();
    assert_eq!(tree(&outside).len(), 2);
}

/// The live folder and the backup spell the folder's name differently, which
/// a disk that keeps case takes for two folders.
#[tokio::test]
async fn a_folder_in_another_case_leaves_one_folder_on_the_branch() {
    let fx = Fx::new(&[], &[("a.md", "# A\n"), ("b.md", "# B\n")]);
    write(&fx.root().join("Reflections/a.md"), "# Old\n");
    fx.set_aside().unwrap();
    fx.replace(&[]).await.unwrap();
    let fetched = fx.fetched().await;
    finish(&fx.spec, &fx.root(), &fx.state_dir(), fetched).unwrap();

    // b.md is deleted here, so the next backup takes it off the branch.
    std::fs::remove_file(fx.root().join("Reflections/b.md")).unwrap();
    backup_collected(
        &fx.mock,
        &fx.spec,
        &fx.state_dir(),
        "Back up",
        collect_backup(&fx.spec, &fx.root()).unwrap(),
        &BTreeSet::new(),
        true,
    )
    .await
    .unwrap();
    let head = fx.mock.branch_commit(BACKUP_BRANCH).unwrap();
    let paths: Vec<String> = fx.mock.commit_tree(&head).unwrap().into_keys().collect();
    assert_eq!(paths, ["Reflections/a.md"]);

    begin(&fx.state_dir()).unwrap();
    fx.replace(&[]).await.unwrap();
    assert_eq!(
        tree(&fx.root().join("Reflections")),
        expected(&[("a.md", "# A\n")])
    );
}

/// The same for the automatic restore into an empty folder.
#[tokio::test]
async fn an_automatic_restore_records_the_paths_of_the_branch() {
    let fx = Fx::new(&[], &[("a.md", "# A\n")]);
    std::fs::create_dir_all(fx.root().join("Reflections")).unwrap();
    let (root, state) = (fx.root(), fx.state_dir());
    let fetched = fetch_and_write(&fx.mock, &fx.spec, &root, &state, &|_, _| false)
        .await
        .unwrap();
    finish(&fx.spec, &root, &state, fetched).unwrap();
    let files = collect_backup(&fx.spec, &root).unwrap();
    backup_collected(
        &fx.mock,
        &fx.spec,
        &state,
        "Back up",
        files,
        &BTreeSet::new(),
        true,
    )
    .await
    .unwrap();
    let head = fx.mock.branch_commit(BACKUP_BRANCH).unwrap();
    let paths: Vec<String> = fx.mock.commit_tree(&head).unwrap().into_keys().collect();
    assert_eq!(paths, ["Reflections/a.md"]);
}

/// Nothing on the branch says which of two folders is the current one, and
/// the other may hold pages that were deleted since.
#[tokio::test]
async fn two_folders_on_the_branch_restore_nothing() {
    let fx = Fx::new(&LIVE, &[]);
    fx.set_backup(BTreeMap::from([
        ("Reflections/a.md".to_string(), b"# A\n".to_vec()),
        (
            "reflections/deleted.md".to_string(),
            b"# Deleted\n".to_vec(),
        ),
    ]));
    fx.set_aside().unwrap();
    fx.replace(&[]).await.unwrap_err();
    difference(&fx.spec, &fx.root(), &fx.fetched().await).unwrap_err();
    assert_eq!(fx.live(), expected(&LIVE));

    std::fs::remove_dir_all(fx.folder()).unwrap();
    let refused = fetch_and_write(&fx.mock, &fx.spec, &fx.root(), &fx.state_dir(), &|_, _| {
        false
    })
    .await
    .unwrap_err();
    assert!(refused.to_string().contains("two folders"), "{refused}");
    assert!(!fx.folder().exists(), "refused before a write");
}

/// An unmounted volume is no domain without a Reflection.
#[tokio::test]
async fn a_missing_domain_folder_is_refused() {
    let fx = Fx::new(&LIVE, &BACKUP);
    std::fs::rename(fx.root(), fx.tmp.path().join("away")).unwrap();
    fx.set_aside().unwrap_err();
    difference(&fx.spec, &fx.root(), &fx.fetched().await).unwrap_err();
    std::fs::rename(fx.tmp.path().join("away"), fx.root()).unwrap();
    fx.set_aside().unwrap();
    std::fs::rename(fx.root(), fx.tmp.path().join("away")).unwrap();
    fx.replace(&[]).await.unwrap_err();
    fx.put_back().unwrap_err();
    assert!(!fx.root().exists());
}

#[tokio::test]
async fn a_page_spelled_in_another_case_leaves_no_empty_baseline() {
    let live = [
        ("Guides/Plan.md", "# Old\n"),
        (".reflected/Guides/Plan.md", "old baseline"),
    ];
    let fx = Fx::new(&live, &[("guides/plan.md", "# Plan\n")]);
    fx.set_aside().unwrap();
    fx.replace(&[]).await.unwrap();
    assert_eq!(fx.live(), expected(&[("guides/plan.md", "# Plan\n")]));
    fx.put_back().unwrap();
    assert_eq!(fx.live(), expected(&live));
}

#[tokio::test]
async fn a_second_folder_with_only_a_too_large_file_is_refused() {
    let fx = Fx::new(&[("a.md", "old\n")], &[]);
    fx.set_backup(BTreeMap::from([
        ("reflections/a.md".to_string(), b"new\n".to_vec()),
        (
            "Reflections/assets/demo.pdf".to_string(),
            vec![7; FIVE_MIB + 1],
        ),
    ]));
    let refused = fetch(&fx.mock, &fx.spec).await.unwrap_err().to_string();
    assert!(
        refused.contains("'Reflections' and 'reflections'"),
        "{refused}"
    );
    assert_eq!(fx.live(), expected(&[("a.md", "old\n")]));
}

/// A leftover temp file can be a hard link to the page it was placed as.
#[cfg(unix)]
#[test]
fn a_leftover_temp_file_never_writes_through_to_a_page() {
    let fx = Fx::new(&[("a.md", "the only copy\n")], &[]);
    let page = fx.folder().join("a.md");
    let leftover = fx
        .state_dir()
        .join(".reflections-restore.pending.restore.tmp");
    std::fs::hard_link(&page, leftover).unwrap();
    begin(&fx.state_dir()).unwrap();
    assert_eq!(std::fs::read_to_string(&page).unwrap(), "the only copy\n");
}

/// The branch holds a page, a file too large to restore and nothing else.
fn with_large(fx: &Fx) {
    fx.set_backup(BTreeMap::from([
        ("reflections/a.md".to_string(), b"new\n".to_vec()),
        (
            "reflections/assets/demo.pdf".to_string(),
            vec![7; FIVE_MIB + 1],
        ),
    ]));
}

fn on_branch(fx: &Fx) -> Vec<String> {
    let head = fx.mock.branch_commit(BACKUP_BRANCH).unwrap();
    fx.mock.commit_tree(&head).unwrap().into_keys().collect()
}

async fn back_up(fx: &Fx, guard: bool) {
    let files = collect_backup(&fx.spec, &fx.root()).unwrap();
    let outcome = backup_collected(
        &fx.mock,
        &fx.spec,
        &fx.state_dir(),
        "Back up",
        files,
        &BTreeSet::new(),
        guard,
    )
    .await
    .unwrap();
    assert!(
        matches!(outcome, BackupOutcome::Committed { .. }),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn a_file_too_large_to_restore_stays_on_the_branch_for_good() {
    const BOTH: [&str; 2] = ["reflections/a.md", "reflections/assets/demo.pdf"];
    let fx = Fx::new(&[("a.md", "old\n")], &[]);
    with_large(&fx);
    fx.set_aside().unwrap();
    fx.replace(&[]).await.unwrap();
    finish(&fx.spec, &fx.root(), &fx.state_dir(), fx.fetched().await).unwrap();
    fx.write("a.md", "edited\n");
    back_up(&fx, true).await;
    assert_eq!(on_branch(&fx), BOTH);

    // The state file is lost: the backup lists the branch to clean it.
    std::fs::remove_file(fx.state_dir().join("reflections-backup.json")).unwrap();
    fx.write("a.md", "edited again\n");
    back_up(&fx, false).await;
    assert_eq!(on_branch(&fx), BOTH);

    // The whole state folder is lost.
    std::fs::remove_dir_all(fx.state_dir()).unwrap();
    fx.write("a.md", "edited once more\n");
    back_up(&fx, false).await;
    assert_eq!(on_branch(&fx), BOTH);

    // An admin keeps this server's files over a foreign head.
    let head = fx.mock.branch_commit(BACKUP_BRANCH).unwrap();
    let mut files = fx.mock.commit_tree(&head).unwrap();
    files.insert("reflections/theirs.md".to_string(), b"x\n".to_vec());
    let foreign = fx.mock.add_commit(files, Some(&head));
    fx.mock.set_branch(BACKUP_BRANCH, &foreign);
    accept_head(&fx.state_dir(), &foreign).unwrap();
    back_up(&fx, true).await;
    assert_eq!(on_branch(&fx), BOTH);
}

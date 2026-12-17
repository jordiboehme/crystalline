//! The Postgres text search column (v39): the one `ec.search LIKE` a
//! default-mode word is finds exactly the rows the three `lower(...) LIKE`
//! it replaced found, and the triggers keep the column current on every
//! write. Behind `CRYSTALLINE_TEST_POSTGRES_URL`, like the parity suite.

use std::collections::BTreeSet;

use crystalline_index::{PostgresStore, ReadStore, SearchQuery};
use sqlx::Connection;

/// The `LIKE` pattern the store builds for a word (`rank::like_pattern`):
/// lowercased, `%`, `_` and `\` escaped, `%` on both sides.
fn pattern(word: &str) -> String {
    let mut s = String::from("%");
    for c in word.chars() {
        if c == '%' || c == '_' || c == '\\' {
            s.push('\\');
        }
        s.extend(c.to_lowercase());
    }
    s.push('%');
    s
}

/// A raw connection to the scratch schema.
async fn raw(url: &str, schema: &str) -> sqlx::PgConnection {
    let mut conn = sqlx::PgConnection::connect(url).await.unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "SET search_path TO \"{schema}\", public"
    )))
    .execute(&mut conn)
    .await
    .unwrap();
    conn
}

/// The permalinks one predicate over `$1` matches, every actor's rows.
async fn matched(conn: &mut sqlx::PgConnection, predicate: &str, word: &str) -> BTreeSet<String> {
    let sql = format!(
        "SELECT e.permalink || '@' || e.actor FROM engram e \
         LEFT JOIN engram_content ec ON ec.engram_id = e.id WHERE {predicate}"
    );
    sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql))
        .bind(pattern(word))
        .fetch_all(conn)
        .await
        .unwrap()
        .into_iter()
        .collect()
}

/// The three-column form a default-mode word was before v39.
const OLD: &str = "(lower(e.title) LIKE $1 ESCAPE '\\' OR lower(e.description) LIKE $1 ESCAPE '\\' \
     OR lower(ec.content) LIKE $1 ESCAPE '\\')";

/// The fixture: a word in the title only, the description only, the body
/// only, two fields whose ends would make a word if they were joined, mixed
/// case, non-ASCII, the three `LIKE` metacharacters, an engram whose body
/// was never written, and a draft (an overlay row) beside its base row.
async fn seed(conn: &mut sqlx::PgConnection) {
    sqlx::raw_sql(
        "INSERT INTO domain (name, path) VALUES ('d', '/tmp/d'); \
         INSERT INTO engram (domain_id, path, permalink, title, description, actor) \
         SELECT id, v.path, v.permalink, v.title, v.description, v.actor FROM domain, (VALUES \
           ('t.md', 't', 'Titleword Kilo', NULL, ''), \
           ('s.md', 's', 'Plain', 'Descword Meter', ''), \
           ('b.md', 'b', 'Plain', 'Plain', ''), \
           ('u.md', 'u', 'ÄRGER Straße', 'École normale', ''), \
           ('m.md', 'm', 'Plain', 'Plain', ''), \
           ('n.md', 'n', 'Unwritten Nobody', 'Bodiless', ''), \
           ('o.md', 'o', 'Overlay base', 'Plain', ''), \
           ('o.md', 'o', 'Overlay draft', 'Plain', 'alice') \
         ) AS v(path, permalink, title, description, actor) WHERE domain.name = 'd'; \
         INSERT INTO engram_content (engram_id, content) \
         SELECT e.id, v.content FROM engram e JOIN (VALUES \
           ('t', '', 'kilo'), \
           ('s', '', 'meter'), \
           ('b', '', 'Bodyword MIXEDcase'), \
           ('u', '', 'GROSSE Füße'), \
           ('m', '', '100% a_b back\\slash'), \
           ('o', '', 'basebody'), \
           ('o', 'alice', 'draftbody') \
         ) AS v(permalink, actor, content) ON v.permalink = e.permalink AND v.actor = e.actor \
         ON CONFLICT (engram_id) DO UPDATE SET content = EXCLUDED.content;",
    )
    .execute(conn)
    .await
    .unwrap();
}

/// The words the fixture is searched with, and the permalinks (`@actor`)
/// each must find; an empty list is a word that must find nothing.
fn cases() -> Vec<(&'static str, Vec<&'static str>)> {
    vec![
        ("titleword", vec!["t@"]),
        ("descword", vec!["s@"]),
        ("bodyword", vec!["b@"]),
        ("mixedcase", vec!["b@"]),
        ("MIXEDCASE", vec!["b@"]),
        ("kilo", vec!["t@"]),
        // Title `... Kilo`, body `kilo`: joined they would hold `kilokilo`
        // only across the boundary.
        ("kilokilo", vec![]),
        // Description `Descword Meter`, body `meter`.
        ("metermeter", vec![]),
        ("meter\u{1f}meter", vec![]),
        ("\u{1f}", vec![]),
        ("ärger", vec!["u@"]),
        ("ÄRGER", vec!["u@"]),
        ("straße", vec!["u@"]),
        ("école", vec!["u@"]),
        ("füße", vec!["u@"]),
        ("100%", vec!["m@"]),
        ("0%", vec!["m@"]),
        ("%", vec!["m@"]),
        ("a_b", vec!["m@"]),
        ("_", vec!["m@"]),
        ("ab", vec![]),
        ("back\\slash", vec!["m@"]),
        ("\\", vec!["m@"]),
        ("nobody", vec!["n@"]),
        ("bodiless", vec!["n@"]),
        ("overlay", vec!["o@", "o@alice"]),
        ("draftbody", vec!["o@alice"]),
        ("basebody", vec!["o@"]),
    ]
}

/// The search column and the three columns it replaced match the same rows,
/// word for word, and the store's own search finds the same engrams for the
/// base reader and for the draft's author.
#[tokio::test]
async fn the_search_column_matches_the_rows_the_three_columns_matched() {
    let Some(scratch) = crate::pg::scratch("tsearch") else {
        return;
    };
    let store = PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    let mut conn = raw(scratch.url(), scratch.name()).await;
    seed(&mut conn).await;

    let (rows, bodies): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM engram), (SELECT count(*) FROM engram_content)",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(
        rows, bodies,
        "every engram has its body row, a never written one too"
    );

    let new = crystalline_index::postgres::search_term_clause(1);
    for (word, want) in cases() {
        let old = matched(&mut conn, OLD, word).await;
        let now = matched(&mut conn, &new, word).await;
        let want: BTreeSet<String> = want.into_iter().map(str::to_string).collect();
        assert_eq!(old, want, "the old form for {word:?}");
        if word.contains('\u{1f}') {
            // The store keeps the three-column form for such a word; the
            // column alone would match across a boundary.
            continue;
        }
        assert_eq!(now, old, "the search column for {word:?}");
    }

    for actor in [None, Some("alice")] {
        for (word, want) in cases() {
            let query = SearchQuery {
                text: Some(word.to_string()),
                actor: actor.map(str::to_string),
                limit: 50,
                page: 1,
                ..SearchQuery::default()
            };
            let found: BTreeSet<String> = store
                .search(&query)
                .await
                .unwrap()
                .items
                .into_iter()
                .map(|hit| hit.permalink)
                .collect();
            // What this reader sees: the base rows, with alice's draft in
            // place of its base row for alice.
            let want: BTreeSet<String> = want
                .iter()
                .filter_map(|w| {
                    let (permalink, owner) = w.split_once('@').unwrap();
                    let visible = match actor {
                        None => owner.is_empty(),
                        Some(a) => owner == a || (owner.is_empty() && permalink != "o"),
                    };
                    visible.then(|| permalink.to_string())
                })
                .collect();
            assert_eq!(found, want, "store search for {word:?} as {actor:?}");
        }
    }
    conn.close().await.unwrap();
}

/// The triggers keep the column current: after a title edit, a description
/// edit and a body edit the column holds the new text and not the old, and
/// the store's search follows.
#[tokio::test]
async fn the_search_column_follows_every_edit() {
    let Some(scratch) = crate::pg::scratch("tsearch") else {
        return;
    };
    let store = PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    let mut conn = raw(scratch.url(), scratch.name()).await;
    seed(&mut conn).await;
    let column = async |conn: &mut sqlx::PgConnection| -> String {
        sqlx::query_scalar(
            "SELECT ec.search FROM engram_content ec JOIN engram e ON e.id = ec.engram_id \
             WHERE e.permalink = 'b' AND e.actor = ''",
        )
        .fetch_one(conn)
        .await
        .unwrap()
    };
    let finds = async |word: &str| -> bool {
        store
            .search(&SearchQuery::text(word))
            .await
            .unwrap()
            .items
            .iter()
            .any(|hit| hit.permalink == "b")
    };
    assert_eq!(
        column(&mut conn).await,
        "plain\u{1f}plain\u{1f}bodyword mixedcase"
    );

    for (edit, want) in [
        (
            "UPDATE engram SET title = 'Newtitle' WHERE permalink = 'b' AND actor = ''",
            "newtitle\u{1f}plain\u{1f}bodyword mixedcase",
        ),
        (
            "UPDATE engram SET description = 'Newdesc' WHERE permalink = 'b' AND actor = ''",
            "newtitle\u{1f}newdesc\u{1f}bodyword mixedcase",
        ),
        (
            "UPDATE engram SET description = NULL WHERE permalink = 'b' AND actor = ''",
            "newtitle\u{1f}\u{1f}bodyword mixedcase",
        ),
        (
            "UPDATE engram_content SET content = 'Newbody' \
             WHERE engram_id = (SELECT id FROM engram WHERE permalink = 'b' AND actor = '')",
            "newtitle\u{1f}\u{1f}newbody",
        ),
    ] {
        sqlx::raw_sql(sqlx::AssertSqlSafe(edit))
            .execute(&mut conn)
            .await
            .unwrap();
        assert_eq!(column(&mut conn).await, want, "after {edit}");
    }
    assert!(finds("newtitle").await);
    assert!(finds("newbody").await);
    assert!(
        !finds("bodyword").await,
        "the old body is gone from the column"
    );
    assert!(!finds("newdesc").await, "and so is the old description");
    conn.close().await.unwrap();
}

/// The store's own write path keeps the column: an engram written, then
/// rewritten with a new title and body through `sync_domain`,
/// is found by its new words only.
#[tokio::test]
async fn the_store_write_path_keeps_the_search_column() {
    let Some(scratch) = crate::pg::scratch("tsearch") else {
        return;
    };
    let store = PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.md");
    let write = |title: &str, body: &str| {
        std::fs::write(
            &file,
            format!("---\ntype: note\ntitle: {title}\nstatus: current\n---\n\n{body}\n"),
        )
        .unwrap();
    };
    let finds = async |word: &str| -> bool {
        store.search(&SearchQuery::text(word)).await.unwrap().total > 0
    };
    write("Firsttitle", "Firstbody");
    crystalline_index::sync_domain(&store, "w", dir.path())
        .await
        .unwrap();
    assert!(finds("firsttitle").await && finds("firstbody").await);
    write("Secondtitle", "Secondbody");
    crystalline_index::sync_domain(&store, "w", dir.path())
        .await
        .unwrap();
    assert!(finds("secondtitle").await && finds("secondbody").await);
    assert!(!finds("firsttitle").await && !finds("firstbody").await);
}

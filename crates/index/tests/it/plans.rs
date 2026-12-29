//! The hot statements and the plans they are entitled to.
//!
//! One place, one entry per statement, each named by the function that
//! issues it, so a rewrite that drops an index fails with the function's name
//! rather than with a diff. Every entry obtains its SQL the way the code
//! obtains it - a shared builder, a named constant or the same `format!` the
//! method calls - because a registry holding a second copy of a statement is a
//! registry that can be right about SQL nobody runs.
//!
//! The turso leg asserts `EXPLAIN QUERY PLAN`. The postgres leg asserts
//! `EXPLAIN (FORMAT JSON)` with `enable_seqscan` off, behind
//! `CRYSTALLINE_TEST_POSTGRES_URL`, like the parity suite. Neither is a timing
//! test: the scale run stays the timing check.
//!
//! **What the turso spike settled** (step 1 of the task that wrote this file,
//! run against turso_core 0.7.2 on a synced domain; recorded here rather than
//! in a report because two of the four answers are load bearing for the code
//! below).
//!
//! (a) Every shape in the registry produces plan rows. A compound `UNION ALL`
//! select comes back as `COMPOUND QUERY` / `LEFT-MOST SUBQUERY` / `UNION ALL`
//! markers with each arm's own rows between them, and an `UPDATE` comes back as
//! one row per table it reads.
//!
//! (b) The spellings these statements actually produce are `SEARCH <alias>
//! USING INDEX <name> (<cols>)`, `SEARCH <alias> USING COVERING INDEX <name>
//! (<cols>)` (turso 0.8.0 names a seek that a covering index answers this way;
//! 0.7.2 always said `USING INDEX`), `SEARCH <alias> USING INTEGER PRIMARY KEY
//! (rowid=?)`, `SCAN <table> AS <alias> USING INDEX <name>`, `MULTI-INDEX OR
//! <alias> (<idx>, <idx>)` and, once the indexes are dropped, a bare `SCAN
//! <table>`; plus the markers that read no table - `USE SORTER FOR ORDER BY`,
//! `USE SORTER FOR GROUP BY`, `USE HASH TABLE FOR DISTINCT`, `HASH JOIN
//! <table AS alias>`, `MATERIALIZE hash build input for <table>`, `CORRELATED
//! SCALAR SUBQUERY <n>`, `COMPOUND QUERY`, `LEFT-MOST SUBQUERY`, `UNION ALL`
//! and `SCAN CONSTANT ROW`, and a ` LEFT-JOIN` suffix on a join line. A hash
//! join's build input shows its own `SCAN` line, so a hash join over a guarded
//! table is still caught by that line.
//!
//! Two of those decided [`read_of`], which is why it is not a substring test on
//! `USING INDEX`. `SCAN <table> USING INDEX <name>` is a FULL pass that happens
//! to walk an index, not a seek into one, so it counts as a scan and needs a
//! reason. And with every engram index dropped an aliased join came back as
//! `SEARCH e USING INDEX ephemeral_engram_t1 (domain_id=? AND actor=?)`: an
//! ephemeral index is one turso BUILT for the query by reading the whole table,
//! so counting it would make the red-first leg green on a schema with no indexes
//! at all.
//!
//! (c) `DROP INDEX` is accepted on an open store, unique indexes included, so
//! the red-first leg takes indexes away for real rather than stopping a
//! migration list early.
//!
//! (d) The output is byte-stable across consecutive runs of the same fixture.
//!
//! The decision, on that evidence: plan assertions, not the index inventory the
//! spec named as a fallback.

use crystalline_index::SearchOrder;
use crystalline_index::{
    ChunkParams, ChunkTable, ContradictionRow, DomainId, DomainKind, EmbeddingRow,
    ObservationVector, ReflectionRow, ScoredPair, Store, TursoStore, sync_domain,
};

// --- the registry ------------------------------------------------------------

/// One statement this project cannot afford to have planned as a table scan.
pub struct HotStatement {
    /// `module::function`, spelled as the source spells it. This is what a
    /// failure names.
    pub issued_by: &'static str,
    /// The turso text, obtained the same way the turso code obtains it.
    pub turso: fn() -> String,
    /// The postgres text, obtained the same way the postgres code obtains it.
    #[cfg(feature = "postgres")]
    pub postgres: fn() -> String,
    /// SQL literals for `?1`/`$1` onward, in order.
    ///
    /// The plan asserted is the custom plan for representative literals, which
    /// is the plan postgres builds for the first executions of a prepared
    /// statement and so the plan a real read gets; a generic plan can differ and
    /// this file does not speak about it. The literals match the fixture: the
    /// seeded domain id, a permalink that exists, the model that embedded.
    pub literals: &'static [&'static str],
    /// A postgres override for `literals`, `None` where the two dialects spell
    /// the same value the same way, or where the two statements bind a
    /// different number of values. The semantic query vector is a blob in
    /// turso and a `vector` literal in postgres; the three line vector
    /// statements name one hash on turso and a hash list on postgres.
    #[cfg(feature = "postgres")]
    pub literals_pg: Option<&'static [&'static str]>,
    /// Tables whose full pass IS the intended plan on TURSO, each with the
    /// reason. Empty for all but one; a non-empty one is a claim a reviewer has
    /// to read, and the reason is written from an observed plan, never guessed.
    pub scan_expected: &'static [(&'static str, &'static str)],
    /// The same for POSTGRES, and `None` where the two backends are entitled to
    /// the same permissions.
    ///
    /// A permission has to name its backend, because a permission a backend
    /// does not spend is a blanket one. Entry 6 is the case: turso genuinely
    /// cannot do better than a full pass over `chunk`, and postgres reaches the
    /// same rows through `idx_chunk_model`. Sharing one list would mean that a
    /// migration dropping or narrowing that index turned every semantic search
    /// on postgres into a sequential scan of the chunk table with this test
    /// still green - the statement the registry most wants to watch would be
    /// the one it stopped watching.
    #[cfg(feature = "postgres")]
    pub scan_expected_pg: Option<&'static [(&'static str, &'static str)]>,
    /// Indexes the turso plan must name in full, where the entry's claim is
    /// about WHICH index serves it rather than merely that one does.
    pub turso_must_seek: &'static [&'static str],
    /// The same for postgres, and deliberately not the same list.
    ///
    /// The two planners do not pick the same index for the same statement, and
    /// measured on this fixture they mostly do not: postgres reaches the folder
    /// derivation through `idx_engram_domain` rather than `idx_engram_path_actor`,
    /// and the two dangling arms through `idx_relation_to` / `idx_link_to`
    /// rather than the partial unresolved pair. Those are the turso design's
    /// claims, so they are asserted where they are claims; copying them here
    /// would pin a planner's mood as if it were a design. What IS a claim on
    /// postgres is the index that stands between entry 6 and a sequential scan
    /// of `chunk`, which is the other half of the fix for the same finding.
    #[cfg(feature = "postgres")]
    pub postgres_must_seek: &'static [&'static str],
}

/// The tables a scan of is a performance bug unless `scan_expected` says
/// otherwise.
///
/// `domain` is deliberately not here: it holds one row per registered domain,
/// it is reached through a unique index anyway, and guarding it would turn every
/// fixture into a question about a backend's small-table heuristics rather than
/// about our indexes.
///
/// `engram_content` IS here. It is the table the body moved into, reached by
/// primary key from the three statements that project one, and a full pass over
/// it would carry every body in the index into exactly the read the move took
/// them out of.
///
/// `engram_meta_value` IS here too. A full pass over it is a pass over every
/// frontmatter value in the index, which is the read the side table exists to
/// avoid.
pub const GUARDED_TABLES: &[&str] = &[
    "engram",
    "engram_content",
    "engram_meta_value",
    "chunk",
    "relation",
    "link",
    "contradiction",
    "contradiction_pair",
    "observation_vector",
    "reflection_chunk",
];

/// Which table each alias in these statements stands for.
///
/// Turso names the ALIAS in a plan line (`SEARCH e USING ...`), not the table,
/// so without this a guarded table would hide behind every one-letter alias in
/// the codebase. One map for every entry, because the aliases are used
/// consistently across both backends; a name absent here stands for itself.
const ALIASES: &[(&str, &str)] = &[
    ("e", "engram"),
    ("ec", "engram_content"),
    ("src", "engram"),
    ("dst", "engram"),
    ("tgt", "engram"),
    ("c", "chunk"),
    ("rc", "reflection_chunk"),
    ("r", "relation"),
    ("l", "link"),
    ("d", "domain"),
    ("cn", "contradiction"),
    ("cp", "contradiction_pair"),
    ("ov", "observation_vector"),
    ("m", "engram_meta_value"),
];

fn table_of(name: &str) -> &str {
    ALIASES
        .iter()
        .find(|(alias, _)| *alias == name)
        .map(|(_, table)| *table)
        .unwrap_or(name)
}

/// Substitute an entry's literals for its bind placeholders, both dialects.
///
/// Descending by index, which is the whole trick: ascending, the pass for `?1`
/// rewrites the `?1` inside `?10` and every placeholder above nine is
/// corrupted. The two spellings are replaced in one pass each because a
/// statement is in one dialect or the other, never both, and replacing the
/// absent spelling is a no-op.
fn bind_literals(sql: &str, literals: &[&str]) -> String {
    let mut out = sql.to_string();
    for (i, literal) in literals.iter().enumerate().rev() {
        let n = i + 1;
        out = out.replace(&format!("?{n}"), literal);
        out = out.replace(&format!("${n}"), literal);
    }
    out
}

/// The base screen every entry passes where the code passes a composed one.
///
/// The actor arm of a composed screen is bounded by one actor's own row count,
/// which is what an overlay is; the base arm is the one that has to be a seek.
const BASE_SCREEN: &str = "e.actor = ''";

/// How turso spells a seek of `observation_vector` on its whole primary key.
/// A plan that seeks `(model=?)` alone and filters the hash inside that range
/// does not contain it, so the three line vector point statements go red on
/// exactly that fallback. The autoindex name is turso's own, stable for a
/// table's first unnamed key.
const OV_FULL_KEY_SEEK: &str = "sqlite_autoindex_observation_vector_1 (model=? AND hash=?)";

/// The semantic query vector, one spelling per dialect. Eight components, the
/// width the fixture embeds at: a postgres `vector` literal of any other width
/// fails the statement on a type error rather than on a plan, which would be a
/// green this file has no business giving.
const QVEC_TURSO: &str = "x'00'";
#[cfg(feature = "postgres")]
const QVEC_PG: &str = "'[0,0,0,0,0,0,0,0]'::vector";

/// The side table's index, which the four `$contains` entries name in full.
const META_VALUE_INDEX: &str = "idx_engram_meta_value_key_value";

/// The anchor every tenth fixture engram cites (see [`engram_file`]): 20 of
/// the 200 in each domain, so the planner sees a selective `(key, value)`.
const SHARED_ANCHOR: &str = "'\"notedown://jordi/shared#b3\"'";

/// One engram's own anchor, for the second value of `$contains_any`.
const OWN_ANCHOR: &str = "'\"notedown://jordi/n1#b0\"'";

/// One filter-only page, once per order a reader can ask for: the listing the
/// domain page and every folder view page through, scoped to one domain. Every
/// order sorts, bounded by the `LIMIT` in the same statement, and reaches
/// `engram` through the domain filter rather than by walking the table.
///
/// A macro rather than a table of `(label, order)` read by one constructor
/// because `HotStatement` holds plain `fn() -> String` pointers: a closure that
/// read its order out of a table would capture it and stop coercing to one,
/// while an order pasted in here is a path expression and the closure stays
/// non-capturing. So this is that one table, with the four rows at the call
/// site and the single shape here.
macro_rules! filter_only_entry {
    ($label:expr, $order:expr) => {
        HotStatement {
            issued_by: $label,
            turso: || {
                crystalline_index::turso::filter_only_sql(
                    BASE_SCREEN,
                    "AND d.name IN (?1)",
                    $order,
                    50,
                    0,
                )
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::postgres::filter_only_sql(
                    BASE_SCREEN,
                    "AND d.name IN ($1)",
                    $order,
                    50,
                    0,
                )
            },
            literals: &["'d'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        }
    };
}

/// The scope and the one term clause `scored_lexical` builds for a scoped
/// one-word search in the default mode: `build_scalar_filters` puts the domain
/// first, then each term is one `lower(column) LIKE` per column, ORed. A search
/// always carries a term (`run_lexical` and the hybrid path send a search
/// without one to `filter_only`), so the term is part of the statement's shape:
/// without it half of a two-domain table matches, and walking `engram_pkey`
/// until the `LIMIT` fills is the cheapest plan for a statement no search sends.
const LEXICAL_SCOPE_AND_TERM_TURSO: &str = "AND d.name IN (?1) AND (lower(e.title) LIKE ?2 ESCAPE '\\' \
     OR lower(e.description) LIKE ?3 ESCAPE '\\' OR lower(ec.content) LIKE ?4 ESCAPE '\\')";

/// [`LEXICAL_SCOPE_AND_TERM_TURSO`] on postgres, where a default-mode word is
/// one test of the search column (v39) through the store's own builder.
#[cfg(feature = "postgres")]
fn lexical_scope_and_terms_pg(words: usize) -> String {
    let mut out = "AND d.name IN ($1)".to_string();
    for n in 2..2 + words {
        out.push_str(" AND ");
        out.push_str(&crystalline_index::postgres::search_term_clause(n));
    }
    out
}

pub fn registry() -> Vec<HotStatement> {
    vec![
        HotStatement {
            // Every complete walk's apply on a shared database, and every
            // Reflection queue, reads the domain's host move.
            issued_by: "Store::host_move",
            turso: || crystalline_index::turso::HOST_MOVE_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::HOST_MOVE_SQL.to_string(),
            literals: &["1"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            // Every apply that changed its domain stamps the domain's last sync.
            issued_by: "Store::record_sync",
            turso: || crystalline_index::turso::RECORD_SYNC_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::RECORD_SYNC_SQL.to_string(),
            literals: &[
                "'2026-10-15T00:00:00+00:00'",
                "1",
                "1",
                "'2026-10-14T23:00:00+00:00'",
            ],
            #[cfg(feature = "postgres")]
            literals_pg: Some(&[
                "'2026-10-15T00:00:00+00:00'",
                "1",
                "true",
                "'2026-10-14T23:00:00+00:00'",
            ]),
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            issued_by: "Store::file_stamps",
            turso: || crystalline_index::turso::FILE_STAMPS_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::FILE_STAMPS_SQL.to_string(),
            literals: &["1"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            issued_by: "Store::engram_paths",
            turso: || crystalline_index::turso::ENGRAM_PATHS_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::ENGRAM_PATHS_SQL.to_string(),
            literals: &["1"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            // Every Reflection gate asks this (R82): the base rows under the
            // folder in any letter case, within one domain.
            issued_by: "Store::engram_rows_under_reflections",
            turso: || crystalline_index::turso::ENGRAM_ROWS_UNDER_REFLECTIONS_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::ENGRAM_ROWS_UNDER_REFLECTIONS_SQL.to_string(),
            literals: &["1", "64"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            // The expression index, not merely an index: a walk of
            // `idx_engram_domain` is a search too, and it reads every row of
            // the domain on an effective Reflection, where the LIMIT is never
            // reached.
            turso_must_seek: &["idx_engram_reflection_head"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_engram_reflection_head"],
        },
        HotStatement {
            // The gate's second question, asked when no row lies under the
            // folder: does the index hold any row of the domain at all.
            issued_by: "Store::has_engram_rows",
            turso: || crystalline_index::turso::HAS_ENGRAM_ROWS_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::HAS_ENGRAM_ROWS_SQL.to_string(),
            literals: &["1"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            // Whether a domain holds a skill engram at all, asked per domain
            // by the `provision` tool's gate: stopped at the first row.
            issued_by: "Store::has_engram_of_type",
            turso: || crystalline_index::turso::HAS_ENGRAM_OF_TYPE_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::HAS_ENGRAM_OF_TYPE_SQL.to_string(),
            literals: &["'d'", "'skill'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            // Asked with every domain listing of the JSON API: one seek per
            // domain, never a pass over the engrams.
            issued_by: "Store::domains_with_manifest",
            turso: || crystalline_index::DOMAINS_WITH_MANIFEST_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::DOMAINS_WITH_MANIFEST_SQL.to_string(),
            literals: &[],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            // Asked after every change under `reflections/`, by the check
            // that the rows follow the Reflection's mode: one seek of the
            // domain's reflection rows, stopped at the first.
            issued_by: "Store::has_reflection_rows (pages)",
            turso: || crystalline_index::turso::HAS_REFLECTION_PAGE_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::HAS_REFLECTION_PAGE_SQL.to_string(),
            literals: &["1"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            // The same check's second half, over the Reflection's files.
            issued_by: "Store::has_reflection_rows (files)",
            turso: || crystalline_index::turso::HAS_REFLECTION_ASSET_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::HAS_REFLECTION_ASSET_SQL.to_string(),
            literals: &["1"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            // A browse level asks this once per path a reader drafts or
            // tombstones under a folder: one full-key seek of the unique
            // (domain_id, path, actor), never a body.
            issued_by: "Store::base_paths",
            turso: || crystalline_index::turso::BASE_PATH_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::BASE_PATH_SQL.to_string(),
            literals: &["1", "'p0'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_engram_path_actor (domain_id=? AND path=? AND actor=?)"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_engram_path_actor"],
        },
        HotStatement {
            // A cited page's read asks this once per cited permalink: one
            // full-key seek of the unique (domain_id, permalink, actor), so
            // the read costs the page's sources, never the domain's rows.
            issued_by: "Store::cited_engrams",
            turso: || crystalline_index::turso::CITED_ENGRAM_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::CITED_ENGRAM_SQL.to_string(),
            literals: &["1", "'p0'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[
                "idx_engram_permalink_actor (domain_id=? AND permalink=? AND actor=?)",
            ],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_engram_permalink_actor"],
        },
        HotStatement {
            // The sync's stat prefilter and the move screens: one domain's
            // reflection rows, through the table's unique (domain_id, path).
            issued_by: "Store::list_reflection_stamps",
            turso: || crystalline_index::turso::REFLECTION_STAMPS_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::REFLECTION_STAMPS_SQL.to_string(),
            literals: &["1"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            // The close-folder hint asks this on every write that may have
            // started a folder: is anything else already under it. A byte
            // range over `path`, which turso seeks on `idx_engram_path_actor`;
            // on postgres the default-collation index cannot serve the
            // `COLLATE "C"` range, so v19 adds `idx_engram_base_path_c`.
            issued_by: "Store::folder_holds_other",
            turso: || crystalline_index::turso::FOLDER_HOLDS_OTHER_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::FOLDER_HOLDS_OTHER_SQL.to_string(),
            literals: &["1", "'notes/'", "'notes0'", "'notes/x.md'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_engram_path_actor"],
            // Not named here: on this fixture's 200 rows a domain postgres
            // walks `idx_engram_domain` and stops at the first row, which is
            // still no scan. The claim that the C-collated index serves the
            // range at scale is pinned where the index is made, in the v19
            // migration test, over 4,400 rows.
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            // Every upsert asks this before it writes, so a walk here is paid
            // once per engram: quadratic in a first index, twice that in a
            // full reindex (10 to 12 minutes at 50,000 engrams before it
            // seeked, 2026-10-10). The claim is that each arm is a full-key
            // seek of its own unique index, so both are named in full on turso,
            // where an `OR` over the two collapsed into a walk of
            // `idx_engram_domain` that still reads as a SEARCH.
            issued_by: "Store::upsert_engram (probe)",
            turso: || crystalline_index::turso::UPSERT_PROBE_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::UPSERT_PROBE_SQL.to_string(),
            literals: &["1", "'notes/e1.md'", "'p1'", "''"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[
                "idx_engram_path_actor (domain_id=? AND path=? AND actor=?)",
                "idx_engram_permalink_actor (domain_id=? AND permalink=? AND actor=?)",
            ],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_engram_path_actor", "idx_engram_permalink_actor"],
        },
        HotStatement {
            // The one entry whose tie-break differs from `reference_match`'s:
            // this ties by path (`COLLATE "C"` on postgres) where the resolve
            // pass ties by `e.id`, so where two engrams in a domain share a
            // title the oldest answers a reference and the byte-first answers a
            // lookup. Deliberate, and left as it is: making them one key would
            // cost this lookup the index its path ordering is served from.
            issued_by: "Store::find_engram",
            turso: || crystalline_index::turso::FIND_ENGRAM_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::FIND_ENGRAM_SQL.to_string(),
            literals: &["'d'", "'p0'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            issued_by: "Store::list_engrams",
            turso: || crystalline_index::turso::list_engrams_sql("d.name=?1"),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::list_engrams_sql("d.name=$1"),
            literals: &["'d'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            // The folder derivation, which used to be guarded by a hand-copied
            // literal in `turso_only.rs`. `idx_engram_path_actor` is named in
            // full and not as a substring: `idx_engram_path` was the v1 index
            // this one replaced, a substring test passes on either, and the
            // distinction between them is the whole claim. The claim itself is
            // on `browse_level`: no body is read to learn a folder exists,
            // which holds exactly while that index covers this on its
            // `(domain_id, path)` prefix.
            issued_by: "Store::browse_level (folder derivation)",
            turso: || crystalline_index::turso::folder_level_sql("substr(e.path, 1)", "d.name=?1"),
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::postgres::folder_level_sql("substr(e.path, 1)", "d.name=$1")
            },
            literals: &["'d'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_engram_path_actor"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            // A scoped one-word search: the statement `scored_lexical` sends.
            // The term is in 21 of the 200 seed engrams of each domain (titles
            // and bodies of engram 7, 70 to 79 and 170 to 179) and in none of
            // the grown fixture's bulk rows, so it is selective at scale, the
            // case where a walk in id order reads the whole table. On postgres
            // the word is one test of the search column (v39), which the
            // trigram index answers; `engram` is then reached by primary key.
            issued_by: "search::scored_lexical",
            turso: || {
                crystalline_index::turso::lexical_candidate_sql(
                    BASE_SCREEN,
                    LEXICAL_SCOPE_AND_TERM_TURSO,
                    500,
                )
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::postgres::lexical_candidate_sql(
                    BASE_SCREEN,
                    &lexical_scope_and_terms_pg(1),
                    500,
                )
            },
            literals: &["'d'", "'%engram 7%'", "'%engram 7%'", "'%engram 7%'"],
            #[cfg(feature = "postgres")]
            literals_pg: Some(&["'d'", "'%engram 7%'"]),
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[crystalline_index::postgres::SEARCH_INDEX],
        },
        filter_only_entry!(
            "search::filter_only (recorded, newest first)",
            SearchOrder::RecordedDesc
        ),
        filter_only_entry!(
            "search::filter_only (recorded, oldest first)",
            SearchOrder::RecordedAsc
        ),
        filter_only_entry!("search::filter_only (path, A to Z)", SearchOrder::PathAsc),
        filter_only_entry!("search::filter_only (path, Z to A)", SearchOrder::PathDesc),
        HotStatement {
            issued_by: "search::semantic_phase1_sql",
            turso: || {
                crystalline_index::turso::semantic_phase1_sql(BASE_SCREEN, "AND c.model = ?2")
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::postgres::semantic_phase1_sql(BASE_SCREEN, "AND c.model = $2")
            },
            literals: &[QVEC_TURSO, "'fake'"],
            #[cfg(feature = "postgres")]
            literals_pg: Some(&[QVEC_PG, "'fake'"]),
            // The only permission in the registry, written from the plans as
            // observed rather than guessed, and granted on turso ALONE. This is
            // the exact distance scan - one row per engram by min(distance)
            // over every chunk - and an exact GROUP BY cannot read a
            // nearest-neighbour index: the HNSW index postgres carries is
            // present for a future top-k rewrite, and turso has no vector index
            // at all. So turso spends it (`SCAN chunk AS c USING INDEX
            // idx_chunk_engram`, a full pass).
            //
            // Postgres spends its permission on the OTHER table, which is
            // exactly why the two lists cannot be one. With the model predicate
            // to work from it reaches `chunk` through a bitmap scan of
            // `idx_chunk_model` - the only thing standing between every
            // semantic search and a sequential pass over the whole chunk table,
            // so `chunk` is NOT permitted there and that index is named in full
            // below. What postgres does pass over is `engram`: an unscoped
            // semantic query filters `engram` on nothing at all, so there is
            // nothing there to seek and every chunk of the model has to meet
            // its parent row. Postgres walks `idx_engram_domain` and applies
            // the actor screen as a filter; turso reaches the same rows from
            // the other end, one primary-key seek per chunk. A full pass by
            // construction rather than by a missing index, and bounded by the
            // engram count rather than the chunk count.
            //
            // The top-k rewrite the first paragraph anticipates would likely
            // replace `idx_chunk_model` with a composite - and then this entry
            // is where that is said out loud, which is the point of naming an
            // index rather than settling for "some index".
            scan_expected: &[(
                "chunk",
                "the exact distance scan, which no nearest-neighbour index can serve",
            )],
            #[cfg(feature = "postgres")]
            scan_expected_pg: Some(&[(
                "engram",
                "an unscoped semantic query filters `engram` on nothing, so every chunk \
                 of the model meets its parent row; bounded by the engram count",
            )]),
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_chunk_model"],
        },
        HotStatement {
            issued_by: "Store::reflection_vector_hits",
            // The vector half of a reflection search, the exact distance scan
            // over one domain's sections. Observed on this fixture, both
            // planners seek `idx_reflection_chunk_domain_model` on the domain,
            // the model and the width (turso: `SEARCH rc USING INDEX
            // idx_reflection_chunk_domain_model (domain_id=? AND model=? AND
            // dims=?)`, then the group and order sorters), so a search reads
            // its own domain's chunks. Before v23 both reached the rows through
            // `idx_reflection_chunk_model` and tested the domain on each row of
            // the model, every domain's chunks for one domain's search (v23
            // drops that index, which served nothing else). No full
            // pass on either, so no permission; the domain index is named
            // because it is what keeps the read to one domain.
            turso: || crystalline_index::turso::REFLECTION_VECTOR_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::REFLECTION_VECTOR_SQL.to_string(),
            literals: &[QVEC_TURSO, "1", "'fake'", "8"],
            #[cfg(feature = "postgres")]
            literals_pg: Some(&[QVEC_PG, "1", "'fake'", "8"]),
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_reflection_chunk_domain_model"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_reflection_chunk_domain_model"],
        },
        HotStatement {
            issued_by: "Store::embedding_coverage_in (reflection)",
            // The coverage a reflection search's mode decision and staleness
            // gate read, one domain's chunks grouped by model and width. Both
            // planners seek the domain in `idx_reflection_chunk_domain_model`,
            // whose next two columns are the group keys; a table-wide pass
            // here would cost every search every domain's chunks.
            turso: || crystalline_index::turso::REFLECTION_COVERAGE_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::REFLECTION_COVERAGE_SQL.to_string(),
            literals: &["1"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_reflection_chunk_domain_model"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_reflection_chunk_domain_model"],
        },
        HotStatement {
            issued_by: "Store::embedding_coverage_in (engram)",
            // The coverage a search that names domains decides its mode and
            // gates staleness on: the named domain's chunks, reached through
            // the engram rows of that domain (`idx_engram_domain`) and then
            // the chunks of each (`idx_chunk_engram`). A table-wide pass over
            // `chunk` would cost every named search every domain's chunks.
            turso: || crystalline_index::turso::ENGRAM_COVERAGE_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::ENGRAM_COVERAGE_SQL.to_string(),
            literals: &["1"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_engram_domain", "idx_chunk_engram"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_engram_domain"],
        },
        HotStatement {
            issued_by: "Store::embedding_coverage_in (engram, whole table)",
            // The cached table-wide count behind a search that names no domain,
            // `status` and the backlog. Every chunk is grouped by model and
            // width, so a full pass is the plan on purpose; the cache and the
            // mutators' invalidation keep it to one pass per change.
            turso: || crystalline_index::turso::ENGRAM_COVERAGE_ALL_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::ENGRAM_COVERAGE_ALL_SQL.to_string(),
            literals: &[],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[(
                "chunk",
                "the whole-table count, cached until a chunk changes",
            )],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            issued_by: "Store::embedding_coverage_in (reflection, whole table)",
            // The same for the reflection chunks.
            turso: || crystalline_index::turso::REFLECTION_COVERAGE_ALL_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::REFLECTION_COVERAGE_ALL_SQL.to_string(),
            literals: &[],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[(
                "reflection_chunk",
                "the whole-table count, cached until a chunk changes",
            )],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            issued_by: "search::semantic_hydrate_sql",
            turso: || crystalline_index::turso::semantic_hydrate_sql(BASE_SCREEN, "1,2,3"),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::semantic_hydrate_sql(BASE_SCREEN, "1,2,3"),
            literals: &[],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            issued_by: "Store::lead_vectors",
            turso: || crystalline_index::turso::lead_vectors_sql(BASE_SCREEN),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::lead_vectors_sql(BASE_SCREEN),
            literals: &["1", "'fake'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            issued_by: "Store::resolve_pending_relations",
            turso: || {
                crystalline_index::resolve_pending_sql(
                    "relation",
                    "?1",
                    crystalline_index::turso::REFERENCE_BASE_SCREEN,
                )
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::resolve_pending_sql(
                    "relation",
                    "$1",
                    crystalline_index::postgres::REFERENCE_BASE_SCREEN,
                )
            },
            literals: &["1"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            // The driving index only: this pins that the pass itself stays
            // bounded by the partial unresolved index. Which index each of the
            // six COALESCE arms seeks is asked by name in
            // `the_reference_resolve_pass_seeks_the_title_index`
            // (`src/turso/mod.rs`), which reads this same builder: a statement
            // can lose the title index to a rewrite that still has it seeking
            // something, and only that guard notices.
            turso_must_seek: &["idx_relation_unresolved"],
            // Each reference's domain spelling is looked up by its key, per
            // row of the pass: a scan of `domain_spelling` there would be a
            // full pass per reference.
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["domain_spelling_pkey"],
        },
        HotStatement {
            issued_by: "Store::resolve_pending_links",
            turso: || {
                crystalline_index::resolve_pending_sql(
                    "link",
                    "?1",
                    crystalline_index::turso::REFERENCE_BASE_SCREEN,
                )
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::resolve_pending_sql(
                    "link",
                    "$1",
                    crystalline_index::postgres::REFERENCE_BASE_SCREEN,
                )
            },
            literals: &["1"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_link_unresolved"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["domain_spelling_pkey"],
        },
        HotStatement {
            // The read turso runs before the relation resolve pass, on every sync.
            issued_by: "TursoStore::resolve_pending_due (relation)",
            turso: || {
                crystalline_index::resolve_pending_probe_sql(
                    "relation",
                    "?1",
                    crystalline_index::turso::REFERENCE_BASE_SCREEN,
                )
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::resolve_pending_probe_sql(
                    "relation",
                    "$1",
                    crystalline_index::postgres::REFERENCE_BASE_SCREEN,
                )
            },
            literals: &["1"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_relation_unresolved"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["domain_spelling_pkey"],
        },
        HotStatement {
            // The read turso runs before the link resolve pass, on every sync.
            issued_by: "TursoStore::resolve_pending_due (link)",
            turso: || {
                crystalline_index::resolve_pending_probe_sql(
                    "link",
                    "?1",
                    crystalline_index::turso::REFERENCE_BASE_SCREEN,
                )
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::resolve_pending_probe_sql(
                    "link",
                    "$1",
                    crystalline_index::postgres::REFERENCE_BASE_SCREEN,
                )
            },
            literals: &["1"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_link_unresolved"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["domain_spelling_pkey"],
        },
        HotStatement {
            issued_by: "Store::unresolved_refs",
            turso: || {
                crystalline_index::turso::unresolved_refs_sql(
                    BASE_SCREEN,
                    "r.to_id IS NULL",
                    "l.to_id IS NULL",
                )
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::postgres::unresolved_refs_sql(
                    BASE_SCREEN,
                    "r.to_id IS NULL",
                    "l.to_id IS NULL",
                )
            },
            literals: &["1"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            // The pair of partial indexes exists for exactly these two arms, so
            // this entry names both rather than settling for any index at all.
            turso_must_seek: &["idx_relation_unresolved", "idx_link_unresolved"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            issued_by: "search::neighbors (relation frontier)",
            turso: || {
                crystalline_index::relation_frontier_sql(
                    "1,2",
                    "src.actor = ''",
                    "dst.actor = ''",
                    "",
                )
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::relation_frontier_sql(
                    "1,2",
                    "src.actor = ''",
                    "dst.actor = ''",
                    "",
                )
            },
            literals: &[],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            issued_by: "search::neighbors (link frontier)",
            turso: || {
                crystalline_index::link_frontier_sql("1,2", "src.actor = ''", "dst.actor = ''", "")
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::link_frontier_sql("1,2", "src.actor = ''", "dst.actor = ''", "")
            },
            literals: &[],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            issued_by: "search::neighbors (node hydrate)",
            turso: || crystalline_index::turso::node_hydrate_sql(BASE_SCREEN, "1,2"),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::node_hydrate_sql(BASE_SCREEN, "1,2"),
            literals: &[],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            // The sweep's local-spelling read, run per domain on every sweep.
            // Both reference tables are reached through their partial
            // `to_domain` index, so it reads only rows that carry a prefix.
            issued_by: "Store::spelled_references",
            turso: || crystalline_index::spelled_references_sql("?1", "?2"),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::spelled_references_sql("$1", "$2"),
            literals: &["1", "'d'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_relation_to_domain", "idx_link_to_domain"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_relation_to_domain", "idx_link_to_domain"],
        },
        HotStatement {
            // Only a rename asks this, across every domain; the partial
            // `to_domain` indexes keep it to the rows that carry a prefix.
            issued_by: "Store::engrams_referencing_domains (edge half)",
            turso: || crystalline_index::referencing_domains_sql("?1"),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::referencing_domains_sql("$1"),
            literals: &["'d'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_relation_to_domain", "idx_link_to_domain"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_relation_to_domain", "idx_link_to_domain"],
        },
        HotStatement {
            issued_by: "Store::reset_references_to_spellings (relation)",
            turso: || crystalline_index::reset_spelled_references_sql("relation", "?1"),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::reset_spelled_references_sql("relation", "$1"),
            literals: &["'d'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_relation_to_domain"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_relation_to_domain"],
        },
        HotStatement {
            issued_by: "Store::reset_references_to_spellings (link)",
            turso: || crystalline_index::reset_spelled_references_sql("link", "?1"),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::reset_spelled_references_sql("link", "$1"),
            literals: &["'d'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_link_to_domain"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_link_to_domain"],
        },
        HotStatement {
            // The pass after a registration: only the pending rows spelled with
            // the new domain's names, reached through the partial index.
            issued_by: "Store::resolve_references_to_spellings (relation)",
            turso: || {
                crystalline_index::resolve_spelled_references_sql(
                    "relation",
                    "?1",
                    crystalline_index::turso::REFERENCE_BASE_SCREEN,
                )
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::resolve_spelled_references_sql(
                    "relation",
                    "$1",
                    crystalline_index::postgres::REFERENCE_BASE_SCREEN,
                )
            },
            literals: &["'d'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_relation_to_domain"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_relation_to_domain"],
        },
        HotStatement {
            issued_by: "Store::resolve_references_to_spellings (link)",
            turso: || {
                crystalline_index::resolve_spelled_references_sql(
                    "link",
                    "?1",
                    crystalline_index::turso::REFERENCE_BASE_SCREEN,
                )
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::resolve_spelled_references_sql(
                    "link",
                    "$1",
                    crystalline_index::postgres::REFERENCE_BASE_SCREEN,
                )
            },
            literals: &["'d'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_link_to_domain"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_link_to_domain"],
        },
        HotStatement {
            // The bind after a base write: only the pending rows elsewhere
            // spelled with the written domain's names and naming its engram.
            issued_by: "Store::resolve_references_to (relation)",
            turso: || {
                crystalline_index::resolve_references_to_sql(
                    "relation",
                    "?1",
                    "?2",
                    "lower(?3)",
                    crystalline_index::turso::REFERENCE_BASE_SCREEN,
                )
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::resolve_references_to_sql(
                    "relation",
                    "$1",
                    "$2",
                    "lower($3)",
                    crystalline_index::postgres::REFERENCE_BASE_SCREEN,
                )
            },
            literals: &["1", "'d'", "'runbook'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            issued_by: "Store::resolve_references_to (link)",
            turso: || {
                crystalline_index::resolve_references_to_sql(
                    "link",
                    "?1",
                    "?2",
                    "lower(?3)",
                    crystalline_index::turso::REFERENCE_BASE_SCREEN,
                )
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::resolve_references_to_sql(
                    "link",
                    "$1",
                    "$2",
                    "lower($3)",
                    crystalline_index::postgres::REFERENCE_BASE_SCREEN,
                )
            },
            literals: &["1", "'d'", "'runbook'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            // The count that goes with it, over the same rows.
            issued_by: "Store::resolve_references_to (relation count)",
            turso: || {
                crystalline_index::count_references_to_sql(
                    "relation",
                    "?1",
                    "?2",
                    "lower(?3)",
                    crystalline_index::turso::REFERENCE_BASE_SCREEN,
                )
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::count_references_to_sql(
                    "relation",
                    "$1",
                    "$2",
                    "lower($3)",
                    crystalline_index::postgres::REFERENCE_BASE_SCREEN,
                )
            },
            literals: &["1", "'d'", "'runbook'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            issued_by: "Store::resolve_references_to (link count)",
            turso: || {
                crystalline_index::count_references_to_sql(
                    "link",
                    "?1",
                    "?2",
                    "lower(?3)",
                    crystalline_index::turso::REFERENCE_BASE_SCREEN,
                )
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::count_references_to_sql(
                    "link",
                    "$1",
                    "$2",
                    "lower($3)",
                    crystalline_index::postgres::REFERENCE_BASE_SCREEN,
                )
            },
            literals: &["1", "'d'", "'runbook'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            issued_by: "Store::contradiction_pairs_scored",
            turso: || crystalline_index::turso::CONTRADICTION_PAIRS_SCORED_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::CONTRADICTION_PAIRS_SCORED_SQL.to_string(),
            literals: &["1", "'m'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_contradiction_pair_domain"],
            // Postgres costs `idx_contradiction_pair_domain` and
            // `idx_contradiction_pair_model` plus a Sort within a fraction of a
            // point on this fixture, and a concurrent workspace run tips it
            // either way. Both seek; the postgres guard names them.
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            issued_by: "Store::scored_pair_count",
            turso: || crystalline_index::turso::SCORED_PAIR_COUNT_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::SCORED_PAIR_COUNT_SQL.to_string(),
            literals: &["'m'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_contradiction_pair_model"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_contradiction_pair_model"],
        },
        HotStatement {
            issued_by: "Store::contradictions",
            turso: || crystalline_index::turso::CONTRADICTIONS_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::CONTRADICTIONS_SQL.to_string(),
            literals: &["1", "'m'", "0.5"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_contradiction_domain"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_contradiction_domain"],
        },
        // The pair write: both `EXISTS` probes seek the engram primary key,
        // so a delete racing a scoring batch never costs an engram scan.
        HotStatement {
            issued_by: "Store::replace_contradictions (contradiction_pair)",
            turso: || crystalline_index::turso::INSERT_CONTRADICTION_PAIR_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::INSERT_CONTRADICTION_PAIR_SQL.to_string(),
            literals: &["1", "5", "6", "'ca'", "'cb'", "0.9", "'m'", "'t'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        // The two per-pair deletes of a rescore and of an expired engram's
        // pair: the primary key `(engram_a, engram_b, model)` serves both.
        HotStatement {
            issued_by: "Store::replace_contradictions and Store::delete_contradiction_pair (contradiction)",
            turso: || crystalline_index::turso::DELETE_PAIR_CONTRADICTIONS_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::DELETE_PAIR_CONTRADICTIONS_SQL.to_string(),
            literals: &["5", "6", "'m'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            issued_by: "Store::replace_contradictions and Store::delete_contradiction_pair (contradiction_pair)",
            turso: || crystalline_index::turso::DELETE_CONTRADICTION_PAIR_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::DELETE_CONTRADICTION_PAIR_SQL.to_string(),
            literals: &["5", "6", "'m'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        // The two per-engram deletes: the primary key serves `engram_a`, the
        // `engram_b` index the other half of the OR, so neither half scans.
        HotStatement {
            issued_by: "Store::delete_engram (contradiction)",
            turso: || crystalline_index::turso::DELETE_ENGRAM_CONTRADICTIONS_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::DELETE_ENGRAM_CONTRADICTIONS_SQL.to_string(),
            literals: &["5"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_contradiction_engram_b"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_contradiction_engram_b"],
        },
        HotStatement {
            issued_by: "Store::delete_engram (contradiction_pair)",
            turso: || crystalline_index::turso::DELETE_ENGRAM_CONTRADICTION_PAIRS_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::postgres::DELETE_ENGRAM_CONTRADICTION_PAIRS_SQL.to_string()
            },
            literals: &["5"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_contradiction_pair_engram_b"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_contradiction_pair_engram_b"],
        },
        // Unbinding the references into a deleted engram: one seek per table
        // through its `to_id` index, never a pass over every link.
        HotStatement {
            issued_by: "Store::delete_engram (inbound links)",
            turso: || crystalline_index::turso::UNBIND_INBOUND_LINKS_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::UNBIND_INBOUND_LINKS_SQL.to_string(),
            literals: &["5"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_link_to"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_link_to"],
        },
        HotStatement {
            issued_by: "Store::delete_engram (inbound relations)",
            turso: || crystalline_index::turso::UNBIND_INBOUND_RELATIONS_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::UNBIND_INBOUND_RELATIONS_SQL.to_string(),
            literals: &["5"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_relation_to"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_relation_to"],
        },
        // Unbinding the references into a domain being cleared: the engram
        // ids through the domain index, then one `to_id` seek per id, on both
        // backends.
        HotStatement {
            issued_by: "Store::clear_domain (inbound links)",
            turso: || crystalline_index::turso::CLEAR_DOMAIN_UNBIND_INBOUND_LINKS_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::postgres::CLEAR_DOMAIN_UNBIND_INBOUND_LINKS_SQL.to_string()
            },
            literals: &["1"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_link_to"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_link_to"],
        },
        HotStatement {
            issued_by: "Store::clear_domain (inbound relations)",
            turso: || {
                crystalline_index::turso::CLEAR_DOMAIN_UNBIND_INBOUND_RELATIONS_SQL.to_string()
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::postgres::CLEAR_DOMAIN_UNBIND_INBOUND_RELATIONS_SQL.to_string()
            },
            literals: &["1"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_relation_to"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_relation_to"],
        },
        // The contradiction check's per-domain off switch: each delete seeks
        // the domain index of its table, as `clear_domain`'s do.
        HotStatement {
            issued_by: "Store::clear_contradictions (contradiction)",
            turso: || crystalline_index::turso::CLEAR_DOMAIN_CONTRADICTIONS_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::CLEAR_DOMAIN_CONTRADICTIONS_SQL.to_string(),
            literals: &["1"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_contradiction_domain"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_contradiction_domain"],
        },
        HotStatement {
            issued_by: "Store::clear_contradictions (contradiction_pair)",
            turso: || crystalline_index::turso::CLEAR_DOMAIN_CONTRADICTION_PAIRS_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::postgres::CLEAR_DOMAIN_CONTRADICTION_PAIRS_SQL.to_string()
            },
            literals: &["1"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &["idx_contradiction_pair_domain"],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["idx_contradiction_pair_domain"],
        },
        // The same off switch over every domain: whole-table deletes by design.
        HotStatement {
            issued_by: "Store::clear_contradictions (every contradiction)",
            turso: || crystalline_index::turso::CLEAR_ALL_CONTRADICTIONS_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::CLEAR_ALL_CONTRADICTIONS_SQL.to_string(),
            literals: &[],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[(
                "contradiction",
                "every row, the contradiction check's off switch",
            )],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            issued_by: "Store::clear_contradictions (every contradiction_pair)",
            turso: || crystalline_index::turso::CLEAR_ALL_CONTRADICTION_PAIRS_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::CLEAR_ALL_CONTRADICTION_PAIRS_SQL.to_string(),
            literals: &[],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[(
                "contradiction_pair",
                "every row, the contradiction check's off switch",
            )],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        // The reparse after a parser change reads every engram of a domain
        // with its child rows, a batch at a time: a scan here would be one
        // pass over the table per batch, or per engram on turso.
        derived_rows_read(
            "Store::derived_rows (engram)",
            || crystalline_index::turso::DERIVED_ROWS_SQL[0].to_string(),
            #[cfg(feature = "postgres")]
            || crystalline_index::postgres::DERIVED_ROWS_SQL[0].to_string(),
            true,
        ),
        derived_rows_read(
            "Store::derived_rows (observation)",
            || crystalline_index::turso::DERIVED_ROWS_SQL[1].to_string(),
            #[cfg(feature = "postgres")]
            || crystalline_index::postgres::DERIVED_ROWS_SQL[1].to_string(),
            false,
        ),
        derived_rows_read(
            "Store::derived_rows (observation tag)",
            || crystalline_index::turso::DERIVED_ROWS_SQL[2].to_string(),
            #[cfg(feature = "postgres")]
            || crystalline_index::postgres::DERIVED_ROWS_SQL[2].to_string(),
            false,
        ),
        derived_rows_read(
            "Store::derived_rows (relation)",
            || crystalline_index::turso::DERIVED_ROWS_SQL[3].to_string(),
            #[cfg(feature = "postgres")]
            || crystalline_index::postgres::DERIVED_ROWS_SQL[3].to_string(),
            false,
        ),
        derived_rows_read(
            "Store::derived_rows (link)",
            || crystalline_index::turso::DERIVED_ROWS_SQL[4].to_string(),
            #[cfg(feature = "postgres")]
            || crystalline_index::postgres::DERIVED_ROWS_SQL[4].to_string(),
            false,
        ),
        derived_rows_read(
            "Store::derived_rows (tag)",
            || crystalline_index::turso::DERIVED_ROWS_SQL[5].to_string(),
            #[cfg(feature = "postgres")]
            || crystalline_index::postgres::DERIVED_ROWS_SQL[5].to_string(),
            false,
        ),
        derived_rows_read(
            "Store::derived_rows (meta value)",
            || crystalline_index::turso::DERIVED_ROWS_SQL[6].to_string(),
            #[cfg(feature = "postgres")]
            || crystalline_index::postgres::DERIVED_ROWS_SQL[6].to_string(),
            false,
        ),
        // The line vectors: every read names the model and one hash (turso)
        // or a hash list (postgres), so the primary key (model, hash) serves
        // it. Turso seeks an `IN` list on `model` alone and filters the list
        // inside that range, which is a seek to this guard but a walk over
        // every vector of the model; so turso issues one point statement per
        // hash, and the turso claim is the seek on BOTH key columns, spelled
        // the way its plan spells it. Postgres names the key.
        HotStatement {
            issued_by: "Store::observation_vectors_present",
            turso: || crystalline_index::turso::OBSERVATION_VECTOR_PRESENT_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::observation_vectors_present_sql(3),
            literals: &["'fake'", "'h1'"],
            #[cfg(feature = "postgres")]
            literals_pg: Some(&["'fake'", "'h1'", "'h2'", "'h3'"]),
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[OV_FULL_KEY_SEEK],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["observation_vector_pkey"],
        },
        HotStatement {
            issued_by: "Store::observation_vectors",
            turso: || crystalline_index::turso::OBSERVATION_VECTOR_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::observation_vectors_sql(3),
            literals: &["'fake'", "'h1'"],
            #[cfg(feature = "postgres")]
            literals_pg: Some(&["'fake'", "'h1'", "'h2'", "'h3'"]),
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[OV_FULL_KEY_SEEK],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["observation_vector_pkey"],
        },
        HotStatement {
            issued_by: "Store::observation_vector_hashes",
            turso: || crystalline_index::turso::OBSERVATION_VECTOR_HASHES_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::OBSERVATION_VECTOR_HASHES_SQL.to_string(),
            literals: &["'fake'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["observation_vector_pkey"],
        },
        HotStatement {
            issued_by: "Store::delete_observation_vectors",
            turso: || crystalline_index::turso::DELETE_OBSERVATION_VECTOR_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::delete_observation_vectors_sql(3),
            literals: &["'fake'", "'h1'"],
            #[cfg(feature = "postgres")]
            literals_pg: Some(&["'fake'", "'h1'", "'h2'", "'h3'"]),
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[OV_FULL_KEY_SEEK],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &["observation_vector_pkey"],
        },
        // The two whole-table line vector deletes are full passes by design
        // and not hot: registered so the claim is written down, not implied.
        HotStatement {
            issued_by: "Store::delete_observation_vectors_except",
            turso: || crystalline_index::turso::DELETE_OBSERVATION_VECTORS_EXCEPT_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::postgres::DELETE_OBSERVATION_VECTORS_EXCEPT_SQL.to_string()
            },
            literals: &["'fake'"],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[(
                "observation_vector",
                "every other model's vectors, which `<>` cannot seek; runs once per process",
            )],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        HotStatement {
            issued_by: "Store::clear_observation_vectors",
            turso: || crystalline_index::turso::CLEAR_OBSERVATION_VECTORS_SQL.to_string(),
            #[cfg(feature = "postgres")]
            postgres: || crystalline_index::postgres::CLEAR_OBSERVATION_VECTORS_SQL.to_string(),
            literals: &[],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[(
                "observation_vector",
                "every row, the contradiction check's off switch",
            )],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[],
        },
        // `$contains` and `$contains_any` on a key that is not promoted, built
        // by the same builders that `metadata_clause` calls: `meta_value_union_sql`
        // on turso, `meta_value_match_sql` on postgres. The claim is the side
        // table's index by name, unscoped and scoped. Scoped is the shape to
        // watch: a plan that walks `idx_engram_domain` and probes the side
        // table once per engram reads the whole domain and still passes the
        // scan check above, which is why `the_contains_filter_drives_from_the_side_table`
        // and its postgres twin also check how `engram` is read.
        HotStatement {
            issued_by: "search::metadata_clause ($contains, unscoped)",
            turso: || {
                crystalline_index::turso::filter_only_sql(
                    BASE_SCREEN,
                    &format!(
                        "AND {}",
                        crystalline_index::meta_value_union_sql("?1", &["?2".to_string()])
                    ),
                    SearchOrder::RecordedDesc,
                    50,
                    0,
                )
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::postgres::filter_only_sql(
                    BASE_SCREEN,
                    &format!(
                        "AND {}",
                        crystalline_index::meta_value_match_sql("$1", &["$2".to_string()])
                    ),
                    SearchOrder::RecordedDesc,
                    50,
                    0,
                )
            },
            literals: &["'sources'", SHARED_ANCHOR],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[META_VALUE_INDEX],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[META_VALUE_INDEX],
        },
        HotStatement {
            issued_by: "search::metadata_clause ($contains, scoped)",
            turso: || {
                crystalline_index::turso::filter_only_sql(
                    BASE_SCREEN,
                    &format!(
                        "AND {} AND {}",
                        crystalline_index::turso::domain_scope_sql("?1", true),
                        crystalline_index::meta_value_union_sql("?2", &["?3".to_string()])
                    ),
                    SearchOrder::RecordedDesc,
                    50,
                    0,
                )
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::postgres::filter_only_sql(
                    BASE_SCREEN,
                    &format!(
                        "AND d.name IN ($1) AND {}",
                        crystalline_index::meta_value_match_sql("$2", &["$3".to_string()])
                    ),
                    SearchOrder::RecordedDesc,
                    50,
                    0,
                )
            },
            literals: &["'d'", "'sources'", SHARED_ANCHOR],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[META_VALUE_INDEX],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[META_VALUE_INDEX],
        },
        HotStatement {
            issued_by: "search::metadata_clause ($contains_any, unscoped)",
            turso: || {
                crystalline_index::turso::filter_only_sql(
                    BASE_SCREEN,
                    &format!(
                        "AND {}",
                        crystalline_index::meta_value_union_sql(
                            "?1",
                            &["?2".to_string(), "?3".to_string()]
                        )
                    ),
                    SearchOrder::RecordedDesc,
                    50,
                    0,
                )
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::postgres::filter_only_sql(
                    BASE_SCREEN,
                    &format!(
                        "AND {}",
                        crystalline_index::meta_value_match_sql(
                            "$1",
                            &["$2".to_string(), "$3".to_string()]
                        )
                    ),
                    SearchOrder::RecordedDesc,
                    50,
                    0,
                )
            },
            literals: &["'sources'", SHARED_ANCHOR, OWN_ANCHOR],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[META_VALUE_INDEX],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[META_VALUE_INDEX],
        },
        HotStatement {
            issued_by: "search::metadata_clause ($contains_any, scoped)",
            turso: || {
                crystalline_index::turso::filter_only_sql(
                    BASE_SCREEN,
                    &format!(
                        "AND {} AND {}",
                        crystalline_index::turso::domain_scope_sql("?1", true),
                        crystalline_index::meta_value_union_sql(
                            "?2",
                            &["?3".to_string(), "?4".to_string()]
                        )
                    ),
                    SearchOrder::RecordedDesc,
                    50,
                    0,
                )
            },
            #[cfg(feature = "postgres")]
            postgres: || {
                crystalline_index::postgres::filter_only_sql(
                    BASE_SCREEN,
                    &format!(
                        "AND d.name IN ($1) AND {}",
                        crystalline_index::meta_value_match_sql(
                            "$2",
                            &["$3".to_string(), "$4".to_string()]
                        )
                    ),
                    SearchOrder::RecordedDesc,
                    50,
                    0,
                )
            },
            literals: &["'d'", "'sources'", SHARED_ANCHOR, OWN_ANCHOR],
            #[cfg(feature = "postgres")]
            literals_pg: None,
            scan_expected: &[],
            #[cfg(feature = "postgres")]
            scan_expected_pg: None,
            turso_must_seek: &[META_VALUE_INDEX],
            #[cfg(feature = "postgres")]
            postgres_must_seek: &[META_VALUE_INDEX],
        },
    ]
}

/// One read of a reparse batch: by domain and path for the engram rows, by
/// engram id for the rest, one key on turso and a list on postgres.
fn derived_rows_read(
    issued_by: &'static str,
    turso: fn() -> String,
    #[cfg(feature = "postgres")] postgres: fn() -> String,
    by_path: bool,
) -> HotStatement {
    HotStatement {
        issued_by,
        turso,
        #[cfg(feature = "postgres")]
        postgres,
        literals: if by_path {
            &["1", "'notes/e1.md'"]
        } else {
            &["1"]
        },
        #[cfg(feature = "postgres")]
        literals_pg: Some(if by_path {
            &["1", "ARRAY['notes/e1.md','notes/e2.md']"]
        } else {
            &["ARRAY[1,2,3]::bigint[]"]
        }),
        scan_expected: &[],
        #[cfg(feature = "postgres")]
        scan_expected_pg: None,
        turso_must_seek: if by_path {
            &["idx_engram_path_actor (domain_id=? AND path=? AND actor=?)"]
        } else {
            &[]
        },
        #[cfg(feature = "postgres")]
        postgres_must_seek: if by_path {
            &["idx_engram_path_actor"]
        } else {
            &[]
        },
    }
}

// --- the fixture -------------------------------------------------------------

/// How wide the fixture's embeddings are. See [`QVEC_PG`].
const FIXTURE_DIMS: usize = 8;

/// How many engrams each fixture domain holds.
///
/// A planner that has never seen a row plans everything as a scan, so a
/// statistics-free fixture would make the whole guard vacuous. A few hundred is
/// enough for that: with `enable_seqscan = off` a usable index wins at any table
/// size, so this number buys real statistics rather than a cost threshold, and
/// the postgres leg is run three times.
const FIXTURE_ENGRAMS: usize = 200;

/// How many reflection pages each fixture domain holds, five chunks each.
const FIXTURE_REFLECTION_PAGES: usize = 20;

fn engram_file(i: usize, target: &str) -> String {
    format!(
        "---\ntype: engram\ntitle: Engram {i}\npermalink: p{i}\ntags:\n  - t\nstatus: stable\n\
         recorded_at: 2026-01-01\nsalience: 3\nsources:\n  - notedown://jordi/n{i}#b0\n  \
         - notedown://jordi/shared#b{}\n---\n\n# Engram {i}\n\n\
         body of engram {i}, which points at [[{target}]]\n\n- relates_to [[{target}]]\n",
        i % 10
    )
}

/// Seed two domains of engrams with relations, links and one embedded chunk
/// each, and return the first domain's id.
///
/// Two domains so `d.name` is selective, relations and links so the frontier and
/// the resolve pass have rows, one dangling reference per domain so the
/// unresolved read has rows, and one embedded chunk per engram at `seq=0` so
/// `lead_vectors` and the semantic phase-1 scan have rows. Written through
/// `sync_domain` and the `Store` trait, so one body seeds both backends.
async fn seed(store: &dyn Store) -> DomainId {
    let mut first = None;
    for domain_name in ["d", "other"] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("notes")).unwrap();
        for i in 0..FIXTURE_ENGRAMS {
            // Every engram points at the next one, so every relation and link
            // row resolves and the graph frontier has edges to walk. The last
            // one points at nothing, so the dangling read has a row too.
            let target = if i + 1 == FIXTURE_ENGRAMS {
                "nowhere".to_string()
            } else {
                format!("p{}", i + 1)
            };
            std::fs::write(
                dir.path().join(format!("notes/e{i}.md")),
                engram_file(i, &target),
            )
            .unwrap();
        }
        sync_domain(store, domain_name, dir.path()).await.unwrap();
        let domain = store
            .upsert_domain(
                domain_name,
                Some(&dir.path().to_string_lossy()),
                DomainKind::File,
            )
            .await
            .unwrap();
        if first.is_none() {
            first = Some(domain);
        }
    }

    // One embedding per chunk, at the fixture's width, under the model the
    // registry's literals name. `sync_domain` wrote the chunk rows.
    let jobs = store
        .chunks_needing_embedding("fake", None, FIXTURE_ENGRAMS * 8, None)
        .await
        .unwrap();
    assert!(
        !jobs.is_empty(),
        "the fixture seeded no chunks, so the vector reads would be planned over nothing"
    );
    let batch: Vec<EmbeddingRow> = jobs
        .iter()
        .map(|job| EmbeddingRow {
            chunk_id: job.chunk_id,
            embedding: vec![0.5f32; FIXTURE_DIMS],
            dims: FIXTURE_DIMS,
        })
        .collect();
    store.store_embeddings(&batch, "fake").await.unwrap();

    // Reflection pages in both domains, chunked through the one funnel (R53)
    // and embedded the same way, so the reflection vector read is planned over
    // real rows of two domains.
    for domain_name in ["d", "other"] {
        let domain = store.domain_id(domain_name).await.unwrap().unwrap();
        for page in 0..FIXTURE_REFLECTION_PAGES {
            let content: String = (0..4)
                .map(|s| format!("## Section {s}\n\nbody of section {s} on page {page}\n\n"))
                .collect();
            let row = ReflectionRow {
                path: format!("page{page}.md"),
                title: format!("Page {page}"),
                content: format!("# Page {page}\n\n{content}"),
                sha256: String::new(),
                size: 0,
                modified: String::new(),
            };
            crystalline_index::reflection::index_reflection_row(
                store,
                domain,
                &row,
                &ChunkParams::for_model("fake"),
            )
            .await
            .unwrap();
        }
    }
    let jobs = store
        .chunks_needing_embedding_in(
            ChunkTable::Reflection,
            "fake",
            None,
            FIXTURE_REFLECTION_PAGES * 20,
            None,
        )
        .await
        .unwrap();
    assert!(
        !jobs.is_empty(),
        "the fixture seeded no reflection chunks, so the reflection vector read would be \
         planned over nothing"
    );
    let batch: Vec<EmbeddingRow> = jobs
        .iter()
        .map(|job| EmbeddingRow {
            chunk_id: job.chunk_id,
            embedding: vec![0.5f32; FIXTURE_DIMS],
            dims: FIXTURE_DIMS,
        })
        .collect();
    store
        .store_embeddings_in(ChunkTable::Reflection, &batch, "fake")
        .await
        .unwrap();

    // Scored pairs in both domains under the model the literals name, so the
    // two contradiction reads are planned over real rows.
    for domain_name in ["d", "other"] {
        let descs = store.list_engrams(domain_name, None, None).await.unwrap();
        for w in descs.windows(2) {
            let (a, b) = if w[0].id.0 < w[1].id.0 {
                (w[0].id, w[1].id)
            } else {
                (w[1].id, w[0].id)
            };
            let pair = ScoredPair {
                a,
                b,
                checksum_a: "ca".to_string(),
                checksum_b: "cb".to_string(),
            };
            let rows = [ContradictionRow {
                a,
                b,
                line_a: 12,
                line_b: 12,
                hash_a: format!("h{}", a.0),
                hash_b: format!("h{}", b.0),
                score_ab: 0.9,
                score_ba: 0.6,
                similarity: 0.0,
                period: false,
            }];
            store
                .replace_contradictions(
                    w[0].domain_id,
                    &pair,
                    0.9,
                    "m",
                    "2026-09-27T00:00:00Z",
                    &rows,
                )
                .await
                .unwrap();
        }
    }

    // Line vectors under two models, so the reads that name a model and a
    // hash list are planned over real rows.
    for model in ["fake", "other"] {
        let rows: Vec<ObservationVector> = (0..FIXTURE_ENGRAMS * 2)
            .map(|i| ObservationVector {
                hash: format!("h{i}"),
                vector: vec![0.5f32; FIXTURE_DIMS],
            })
            .collect();
        store.store_observation_vectors(model, &rows).await.unwrap();
    }

    let domain = first.expect("two domains were seeded");
    // The literals say `1`, and a statement planned against a domain with no
    // rows is exactly the vacuous green this file exists to prevent, so the
    // assumption about the id sequence fails here rather than passing in a plan.
    assert_eq!(
        domain.0, 1,
        "the registry's literals name domain 1; this fixture seeded {}",
        domain.0
    );
    domain
}

// --- the turso leg -----------------------------------------------------------

/// What a turso plan line reads, as `(the table or alias, is it a seek)`, and
/// `None` for a line that reads no table at all.
///
/// The three cases the eighteen statements produce, and the reasoning the module
/// doc records the measurement for:
///
/// - `SEARCH <name> USING ...` is a seek, whether it names `USING INDEX` or
///   `USING COVERING INDEX` (turso 0.8.0), unless the index it names is an
///   `ephemeral_` one turso built for this query by reading the whole table.
/// - `MULTI-INDEX OR <name> (<idx>, <idx>)` is a seek through two indexes at
///   once, and carries neither `SEARCH` nor the substring `USING INDEX`, which
///   is why it is a case of its own.
/// - `SCAN <name> ...` is a full pass, and `SCAN <name> USING INDEX <idx>` is
///   still a full pass: it walks every entry of the index rather than seeking
///   into it, so it needs a `scan_expected` reason exactly as a bare scan does.
fn read_of(line: &str) -> Option<(&str, bool)> {
    if let Some(rest) = line.strip_prefix("SEARCH ") {
        let seek = !line.contains("INDEX ephemeral_")
            && (line.contains("USING INDEX")
                || line.contains("USING COVERING INDEX")
                || line.contains("USING INTEGER PRIMARY KEY"));
        return Some((rest.split_whitespace().next()?, seek));
    }
    if let Some(rest) = line.strip_prefix("MULTI-INDEX OR ") {
        return Some((rest.split_whitespace().next()?, true));
    }
    if let Some(rest) = line.strip_prefix("SCAN ") {
        return Some((rest.split_whitespace().next()?, false));
    }
    None
}

async fn turso_fixture() -> TursoStore {
    let store = TursoStore::open_in_memory().await.unwrap();
    seed(&store).await;
    store
}

/// Every hot statement reaches its rows through an index, on turso.
///
/// Any read of a guarded table that is not an index seek - see [`read_of`] - is
/// the failure. See the registry's `scan_expected` for the one entry where the
/// full pass is the design, and `turso_must_seek` for the entries whose claim is
/// about WHICH index serves them.
#[tokio::test]
async fn every_hot_statement_is_index_served_on_turso() {
    let store = turso_fixture().await;

    for entry in registry() {
        let sql = bind_literals(&(entry.turso)(), entry.literals);
        let plan = store.explain_query_plan(&sql).await.unwrap_or_else(|e| {
            panic!("{} did not explain: {e}. Statement: {sql}", entry.issued_by)
        });
        assert!(
            !plan.is_empty(),
            "{} produced no plan rows at all: {sql}",
            entry.issued_by
        );
        for line in &plan {
            let Some((name, seek)) = read_of(line) else {
                continue;
            };
            let table = table_of(name);
            if seek || !GUARDED_TABLES.contains(&table) {
                continue;
            }
            assert!(
                entry.scan_expected.iter().any(|(t, _)| *t == table),
                "{} reads `{table}` without seeking an index: {line}. Whole plan: {plan:?}",
                entry.issued_by
            );
        }
        let joined = plan.join(" | ");
        for index in entry.turso_must_seek {
            assert!(
                joined.contains(index),
                "{} must be served by {index} by name, plan was: {joined}",
                entry.issued_by
            );
        }
        // The folder probe seeks on its expression, not merely through the
        // index (a seek on a later column only would not name it first).
        if entry.issued_by == "Store::engram_rows_under_reflections" {
            assert!(
                joined.contains("idx_engram_reflection_head (lower (substr (path, 1, 12))=?"),
                "Store::engram_rows_under_reflections must seek on the folder expression, \
                 plan was: {joined}"
            );
        }
    }
}

/// The lexical candidate scan stays bounded, whatever it is ordered from.
///
/// Its own builder documents the property: unscoped it is answered from rowid
/// order and opens no sorter, and scoped to a domain it does sort, held down by
/// the `LIMIT` in the same statement. So the claim is not "never sorts" - that
/// would be false, and pinning it as true would mean pinning a lie - it is
/// "never sorts without a bound", which is what stands between this projection
/// and the bodies of a whole domain.
#[tokio::test]
async fn the_lexical_candidate_scan_is_never_sorted_unbounded() {
    let store = turso_fixture().await;
    let entry = registry()
        .into_iter()
        .find(|e| e.issued_by == "search::scored_lexical")
        .expect("scored_lexical is in the registry");
    let sql = bind_literals(&(entry.turso)(), entry.literals);
    let plan = store.explain_query_plan(&sql).await.unwrap().join(" | ");
    assert!(
        !plan.contains("SORTER") || sql.contains(" LIMIT "),
        "the candidate scan sorted with no bound: {plan}"
    );
    assert!(
        !plan.contains("GROUP BY"),
        "the candidate scan grew a GROUP BY, which unbounds the sorter: {plan}"
    );
}

/// The filter-only page sorts by design, in every order, and is bounded by
/// the LIMIT in the same statement: the property that keeps one page of
/// bodies in the sorter rather than a domain's worth.
///
/// What is asserted here is the keys, one spelling per order, because the
/// bound itself is pinned from the source by
/// `a_body_projection_never_reaches_an_unbounded_sorter` in
/// `tests/it/turso_only.rs`, which reads the `LIMIT` off the same line as the
/// `ORDER BY`. Asserting it again on a string this builder always emits would
/// pin the builder's own `format!` rather than a property. What is left for
/// this test is what turso does with those keys: no `GROUP BY`, which is the
/// one thing that would take the bounded-sorter optimization away, and rows
/// reached through an index rather than by walking the table.
#[tokio::test]
async fn the_filter_only_page_is_sorted_and_bounded_in_every_order() {
    let store = turso_fixture().await;
    let expected: &[(&str, &str)] = &[
        (
            "search::filter_only (recorded, newest first)",
            "ORDER BY e.recorded_at IS NULL, e.recorded_at DESC, e.path ASC",
        ),
        (
            "search::filter_only (recorded, oldest first)",
            "ORDER BY e.recorded_at IS NULL, e.recorded_at ASC, e.path ASC",
        ),
        ("search::filter_only (path, A to Z)", "ORDER BY e.path ASC"),
        ("search::filter_only (path, Z to A)", "ORDER BY e.path DESC"),
    ];
    let entries: Vec<HotStatement> = registry()
        .into_iter()
        .filter(|e| e.issued_by.starts_with("search::filter_only"))
        .collect();
    assert_eq!(entries.len(), expected.len(), "one entry per order");
    for entry in entries {
        let keys = expected
            .iter()
            .find(|(label, _)| *label == entry.issued_by)
            .unwrap_or_else(|| panic!("{} is an order with no expected keys", entry.issued_by))
            .1;
        let sql = bind_literals(&(entry.turso)(), entry.literals);
        assert!(
            sql.contains(keys),
            "{} orders by `{keys}`: {sql}",
            entry.issued_by
        );
        assert!(
            !sql.contains("GROUP BY"),
            "{} groups, which unbounds the sorter: {sql}",
            entry.issued_by
        );
        let plan = store.explain_query_plan(&sql).await.unwrap().join(" | ");
        assert!(
            plan.contains("SEARCH"),
            "{} reaches its rows through an index: {plan}",
            entry.issued_by
        );
    }
}

/// The turso guard fails when an index it depends on is gone.
///
/// Without this, a plan test can only ever prove that today's schema is fine; it
/// cannot prove that it would notice tomorrow's schema not being. A scratch
/// in-memory store, every engram index dropped, one statement, and the assertion
/// the green run makes has to turn over.
#[tokio::test]
async fn a_dropped_index_is_caught_by_the_turso_plan_guard() {
    let store = turso_fixture().await;
    for index in [
        "idx_engram_domain",
        "idx_engram_path_actor",
        "idx_engram_permalink_actor",
        "idx_engram_title_lower",
    ] {
        store.drop_index(index).await.unwrap();
    }

    let entry = registry()
        .into_iter()
        .find(|e| e.issued_by == "Store::file_stamps")
        .expect("file_stamps is in the registry");
    let sql = bind_literals(&(entry.turso)(), entry.literals);
    let plan = store.explain_query_plan(&sql).await.unwrap();
    let scanned = plan
        .iter()
        .filter_map(|line| read_of(line))
        .any(|(name, seek)| !seek && table_of(name) == "engram");
    assert!(
        scanned,
        "with every engram index dropped the plan must be a bare scan, so the green run \
         means something: {plan:?}"
    );
}

/// The turso guard reads the reflection vector statement as a read of
/// `reflection_chunk`. Turso names the alias in a seek line (`SEARCH rc USING
/// INDEX ...`), and the statement aliases the table `rc`, so the alias map must
/// say so: an alias it does not know stands for itself, and one it maps to
/// another table (`c` is `chunk`) would credit this read to that table, so a
/// `scan_expected` written for `reflection_chunk` would never match and a
/// failure would name the wrong table.
#[tokio::test]
async fn the_reflection_vector_read_is_credited_to_its_own_table() {
    let store = turso_fixture().await;
    let entry = registry()
        .into_iter()
        .find(|e| e.issued_by == "Store::reflection_vector_hits")
        .expect("reflection_vector_hits is in the registry");
    let sql = bind_literals(&(entry.turso)(), entry.literals);
    let plan = store.explain_query_plan(&sql).await.unwrap();
    let read: Vec<&str> = plan
        .iter()
        .filter_map(|line| read_of(line))
        .map(|(name, _)| table_of(name))
        .collect();
    assert_eq!(
        read,
        ["reflection_chunk"],
        "one read, credited to `reflection_chunk`: {plan:?}"
    );
}

/// The four `$contains` entries reach `engram` only by primary key, from the
/// side table: the plan names `idx_engram_meta_value_key_value`, every line
/// that reads `engram` is a primary-key seek, and no correlated subquery is
/// left. Without this, a scoped plan that walks the domain through
/// `idx_engram_domain` and probes the side table once per engram passes
/// `every_hot_statement_is_index_served_on_turso`. The unnested semi-join and
/// the `e.id IN (...)` fallback both pass it, whatever order the plan prints
/// its lines in (the `IN` form prints the `e` seek above its `LIST SUBQUERY`).
///
/// Each value is its own `(key, value)` seek: turso seeks an `IN` list on the
/// second index column as `(key=?)` alone, a walk of every row for the key,
/// so `$contains_any` is one `UNION ALL` arm per value and the plan must show
/// one full-key seek per value.
#[tokio::test]
async fn the_contains_filter_drives_from_the_side_table() {
    let store = turso_fixture().await;
    let entries: Vec<HotStatement> = registry()
        .into_iter()
        .filter(|e| e.issued_by.starts_with("search::metadata_clause"))
        .collect();
    assert_eq!(entries.len(), 4, "two operators, unscoped and scoped");
    for entry in entries {
        let sql = bind_literals(&(entry.turso)(), entry.literals);
        let plan = store.explain_query_plan(&sql).await.unwrap();
        assert!(
            plan.iter().any(|line| line.contains(META_VALUE_INDEX)),
            "{} never reads {META_VALUE_INDEX}: {plan:?}",
            entry.issued_by
        );
        let values = if entry.issued_by.contains("$contains_any") {
            2
        } else {
            1
        };
        let point_seeks = plan
            .iter()
            .filter(|line| line.contains(&format!("{META_VALUE_INDEX} (key=? AND value=?)")))
            .count();
        let side_reads = plan
            .iter()
            .filter(|line| {
                read_of(line).is_some_and(|(name, _)| table_of(name) == "engram_meta_value")
            })
            .count();
        assert!(
            point_seeks == values && side_reads == values,
            "{}: one (key, value) seek per value, {values} in all, plan was: {plan:?}",
            entry.issued_by
        );
        for line in &plan {
            if read_of(line).is_some_and(|(name, _)| table_of(name) == "engram") {
                assert!(
                    line.contains("USING INTEGER PRIMARY KEY"),
                    "{}: engram must be reached by primary key from the side table, \
                     never walked: {line}. Whole plan: {plan:?}",
                    entry.issued_by
                );
            }
        }
        assert!(
            !plan.iter().any(|line| line.contains("CORRELATED")),
            "{}: the filter still runs once per engram row, plan was: {plan:?}",
            entry.issued_by
        );
    }
}

/// The `$contains` guard fails when the side table's index is gone: with it
/// dropped, the unscoped entry reads `engram` or `engram_meta_value` without a
/// seek, so the green run of the two tests above means something.
#[tokio::test]
async fn a_dropped_side_table_index_is_caught_by_the_turso_plan_guard() {
    let store = turso_fixture().await;
    store.drop_index(META_VALUE_INDEX).await.unwrap();
    let entry = registry()
        .into_iter()
        .find(|e| e.issued_by == "search::metadata_clause ($contains, unscoped)")
        .expect("the unscoped $contains entry is in the registry");
    let sql = bind_literals(&(entry.turso)(), entry.literals);
    let plan = store.explain_query_plan(&sql).await.unwrap();
    let scanned = plan
        .iter()
        .filter_map(|line| read_of(line))
        .any(|(name, seek)| !seek && ["engram", "engram_meta_value"].contains(&table_of(name)));
    assert!(
        scanned,
        "with the side table's index dropped the plan must scan, so the green run means something: {plan:?}"
    );
}

/// `$contains_any` keeps one `(key, value)` seek per value and reads `engram`
/// only by primary key at every list length up to the cap of 100, scoped and
/// unscoped, in the page and in the count that runs before it. Scoped with a
/// plain `d.name IN (...)`, turso walked the domain from 9 values on in the
/// page and in the count (168 ms for 100 values over a 50,000-engram domain),
/// which the two-value registry entries never saw. The scope is spelled by
/// `domain_scope_sql`, as `build_scalar_filters` spells it.
#[tokio::test]
async fn the_contains_any_list_keeps_its_seeks_at_every_length() {
    let store = turso_fixture().await;
    for n in [1usize, 2, 3, 8, 9, 10, 17, 50, 99, 100] {
        let values: Vec<String> = (0..n).map(|i| format!("?{}", i + 3)).collect();
        let mut literals = vec!["'d'".to_string(), "'sources'".to_string()];
        literals.extend((0..n).map(|i| format!("'\"notedown://jordi/n{i}#b0\"'")));
        let literals: Vec<&str> = literals.iter().map(String::as_str).collect();
        let predicate = crystalline_index::meta_value_union_sql("?2", &values);
        let scoped = format!(
            "AND {} AND {predicate}",
            crystalline_index::turso::domain_scope_sql("?1", true)
        );
        let unscoped = format!("AND {predicate}");
        for (scope, filters) in [("unscoped", unscoped), ("scoped", scoped)] {
            let page = crystalline_index::turso::filter_only_sql(
                BASE_SCREEN,
                &filters,
                SearchOrder::RecordedDesc,
                50,
                0,
            );
            let count = crystalline_index::turso::filter_only_count_sql(BASE_SCREEN, &filters);
            for (statement, sql) in [("page", page), ("count", count)] {
                let label = format!("{n} values, {scope}, {statement}");
                let plan = store
                    .explain_query_plan(&bind_literals(&sql, &literals))
                    .await
                    .unwrap();
                let point_seeks = plan
                    .iter()
                    .filter(|line| {
                        line.contains(&format!("{META_VALUE_INDEX} (key=? AND value=?)"))
                    })
                    .count();
                assert_eq!(
                    point_seeks, n,
                    "{label}: one (key, value) seek per value: {plan:?}"
                );
                for line in &plan {
                    if read_of(line).is_some_and(|(name, _)| table_of(name) == "engram") {
                        assert!(
                            line.contains("USING INTEGER PRIMARY KEY"),
                            "{label}: engram must be reached by primary key, never walked: \
                             {line}. Whole plan: {plan:?}"
                        );
                    }
                }
                assert!(
                    !plan.iter().any(|line| line.contains("CORRELATED")),
                    "{label}: the filter runs once per engram row: {plan:?}"
                );
            }
        }
    }
}

/// The lexical candidate scan and semantic phase 1, the two statements a text,
/// semantic or hybrid search issues, keep the same claim with a `$contains`
/// filter as the filter-only page: one `(key, value)` seek per value, `engram`
/// only by primary key and `chunk` only through `idx_chunk_engram`, scoped
/// through `domain_scope_sql("?1", true)` and unscoped. With `+d.name` the
/// side table is the only thing that drives these statements; were turso to
/// stop choosing it, the plan would be a `SCAN engram` or `SCAN chunk` over
/// every domain. The 0-value control is the plain scope with no side-table
/// filter, which must keep reaching `engram` through the domain index.
#[tokio::test]
async fn text_and_semantic_scans_drive_from_the_side_table_at_every_length() {
    let store = turso_fixture().await;
    let like = "(lower(e.title) LIKE '%engram%' ESCAPE '\\' OR lower(e.description) LIKE '%engram%' \
                ESCAPE '\\' OR lower(ec.content) LIKE '%engram%' ESCAPE '\\')";
    let vector = "c.embedding IS NOT NULL AND c.model = 'fake' AND c.dims = 8";
    for n in [0usize, 1, 9, 100] {
        let values: Vec<String> = (0..n)
            .map(|i| format!("'\"notedown://jordi/n{i}#b0\"'"))
            .collect();
        let mut forms: Vec<(&str, String)> = Vec::new();
        if n == 0 {
            forms.push((
                "scoped, no side-table filter",
                format!(
                    "AND {}",
                    crystalline_index::turso::domain_scope_sql("'d'", false)
                ),
            ));
        } else {
            let predicate = crystalline_index::meta_value_union_sql("'sources'", &values);
            forms.push((
                "scoped",
                format!(
                    "AND {} AND {predicate}",
                    crystalline_index::turso::domain_scope_sql("'d'", true)
                ),
            ));
            forms.push(("unscoped", format!("AND {predicate}")));
        }
        for (scope, filters) in forms {
            let lexical = crystalline_index::turso::lexical_candidate_sql(
                BASE_SCREEN,
                &format!("{filters} AND {like}"),
                500,
            );
            let semantic = bind_literals(
                &crystalline_index::turso::semantic_phase1_sql(
                    BASE_SCREEN,
                    &format!("{filters} AND {vector}"),
                ),
                &[QVEC_TURSO],
            );
            for (statement, sql) in [
                ("lexical candidates", lexical),
                ("semantic phase 1", semantic),
            ] {
                let label = format!("{statement}, {n} values, {scope}");
                let plan = store.explain_query_plan(&sql).await.unwrap();
                let point_seeks = plan
                    .iter()
                    .filter(|line| {
                        line.contains(&format!("{META_VALUE_INDEX} (key=? AND value=?)"))
                    })
                    .count();
                assert_eq!(
                    point_seeks, n,
                    "{label}: one (key, value) seek per value: {plan:?}"
                );
                for line in &plan {
                    let Some((name, _)) = read_of(line) else {
                        continue;
                    };
                    match table_of(name) {
                        "engram" if n == 0 => assert!(
                            line.starts_with("SEARCH") && line.contains("(domain_id=?)"),
                            "{label}: with no side-table filter the scope keeps the domain \
                             index: {line}. Whole plan: {plan:?}"
                        ),
                        "engram" => assert!(
                            line.contains("USING INTEGER PRIMARY KEY"),
                            "{label}: engram must be reached by primary key, never walked: \
                             {line}. Whole plan: {plan:?}"
                        ),
                        "chunk" => assert!(
                            line.starts_with("SEARCH")
                                && line.contains("idx_chunk_engram (engram_id=?)"),
                            "{label}: chunk must be reached through idx_chunk_engram: {line}. \
                             Whole plan: {plan:?}"
                        ),
                        _ => {}
                    }
                }
                assert!(
                    !plan.iter().any(|line| line.contains("CORRELATED")),
                    "{label}: the filter runs once per row: {plan:?}"
                );
            }
        }
    }
}

/// The counts of `status` read a table once per count, never once per domain:
/// turso groups each count by its domain by itself. Whole passes on purpose,
/// so the statement is not in the registry.
#[tokio::test]
async fn the_domain_counts_read_no_table_per_domain_on_turso() {
    let store = turso_fixture().await;
    let plan = store
        .explain_query_plan(crystalline_index::turso::DOMAIN_STATS_SQL)
        .await
        .unwrap();
    assert!(
        !plan.iter().any(|line| line.contains("CORRELATED")),
        "a count runs once per domain: {plan:#?}"
    );
    // A count that is answered from a grouped pass is looked up by its domain.
    let grouped = plan
        .iter()
        .filter(|line| line.contains("INDEX ephemeral_subquery"))
        .count();
    assert_eq!(grouped, 6, "every count is grouped once: {plan:#?}");
}

// --- the postgres leg --------------------------------------------------------

#[cfg(feature = "postgres")]
mod postgres_plans {
    use super::*;
    use crystalline_index::PostgresStore;
    use serde_json::Value;

    /// Every node in the plan tree, flattened.
    fn nodes(plan: &Value, out: &mut Vec<Value>) {
        match plan {
            Value::Array(items) => {
                for item in items {
                    nodes(item, out);
                }
            }
            Value::Object(map) => {
                if map.contains_key("Node Type") {
                    out.push(plan.clone());
                }
                for value in map.values() {
                    nodes(value, out);
                }
            }
            _ => {}
        }
    }

    /// Every read of a guarded table that is NOT an index seek, as
    /// `(table, the node)`.
    ///
    /// Two shapes, and the second is the postgres twin of the one `read_of`
    /// rejects on turso.
    ///
    /// `Seq Scan` is the obvious one. The other is an `Index Scan` or `Index
    /// Only Scan` that carries a `Filter` and no `Index Cond`: postgres walks
    /// every entry of the index and tests the predicate on each row, which is a
    /// full pass that happens to be spelled as an index read - exactly what
    /// `SCAN t USING INDEX i` is on turso. `enable_seqscan = off` does not make
    /// that shape rarer, it makes it commoner, because a penalised sequential
    /// scan is what the planner trades it against, and a statement carrying
    /// `ORDER BY e.id` over an indexed column is the shape it reaches for. That
    /// is `lexical_candidate_sql`, which is the statement whose bound is its
    /// whole claim.
    ///
    /// `Bitmap Heap Scan` is deliberately not here: it always carries a
    /// `Recheck Cond` and is driven by a `Bitmap Index Scan` beneath it, so it
    /// can never be the shape in question.
    fn unseeked_reads(plan: &Value) -> Vec<(String, String)> {
        let mut all = Vec::new();
        nodes(plan, &mut all);
        all.iter()
            .filter(|node| {
                let kind = node["Node Type"].as_str().unwrap_or_default();
                match kind {
                    "Seq Scan" => true,
                    "Index Scan" | "Index Only Scan" => {
                        node.get("Index Cond").is_none() && node.get("Filter").is_some()
                    }
                    _ => false,
                }
            })
            .filter_map(|node| {
                node["Relation Name"]
                    .as_str()
                    .map(|r| (r.to_string(), node.to_string()))
            })
            .filter(|(table, _)| GUARDED_TABLES.contains(&table.as_str()))
            .collect()
    }

    /// Every index this plan reads by name.
    fn index_names(plan: &Value) -> Vec<String> {
        let mut all = Vec::new();
        nodes(plan, &mut all);
        all.iter()
            .filter_map(|node| node["Index Name"].as_str().map(str::to_string))
            .collect()
    }

    fn has_node(plan: &Value, node_type: &str) -> bool {
        let mut all = Vec::new();
        nodes(plan, &mut all);
        all.iter().any(|node| node["Node Type"] == node_type)
    }

    /// How many engrams the postgres leg adds on top of [`seed`], half in each
    /// domain, each citing five anchors of its own.
    ///
    /// Postgres plans by cost, so at 400 engrams a walk of all of `engram` is
    /// cheaper by its estimate than a few dozen primary-key probes, and the
    /// fixture would test the planner's arithmetic on a toy table rather than
    /// the plan a real index gets. The anchors are unique, as real ones mostly
    /// are, so the registry's `SHARED_ANCHOR` keeps the 40 rows it has in
    /// [`seed`] and `sources` grows to 100,800 side-table rows.
    const BULK_ENGRAMS: usize = 20_000;

    /// Add [`BULK_ENGRAMS`] engrams and their `sources` rows in two statements
    /// over a plain connection to the store's schema, rather than through the
    /// write path, which would take minutes. The side-table rows are the
    /// compact JSON text of each element, as `meta_value_rows` writes them.
    async fn bulk_seed(url: &str, schema: &str) {
        use sqlx::Connection;
        let mut raw = sqlx::PgConnection::connect(url).await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "SET search_path TO {schema}, public; \
             INSERT INTO engram (domain_id, path, permalink, title, engram_type, status, \
               recorded_at, metadata) \
             SELECT (SELECT id FROM domain WHERE name = CASE WHEN g % 2 = 0 THEN 'd' ELSE 'other' END), \
               'bulk/b' || g || '.md', 'bulk' || g, 'Bulk ' || g, 'engram', 'stable', '2026-01-01', \
               jsonb_build_object('sources', (SELECT jsonb_agg('notedown://jordi/bulk' || g || '#b' || k) \
                 FROM generate_series(0, 4) k)) \
             FROM generate_series(1, {BULK_ENGRAMS}) g; \
             INSERT INTO engram_meta_value (engram_id, key, value) \
             SELECT e.id, 'sources', s.value::text \
             FROM engram e, jsonb_array_elements(e.metadata -> 'sources') s \
             WHERE e.path LIKE 'bulk/%';"
        )))
        .execute(&mut raw)
        .await
        .unwrap();
        raw.close().await.unwrap();
    }

    async fn open_seeded(url: &str, schema: &str) -> PostgresStore {
        use sqlx::Connection;
        let store = PostgresStore::open_in_schema(url, schema).await.unwrap();
        // The open builds the text search's trigram index; a plan test that
        // names it must fail here, not on a plan, when the build only warned.
        let mut raw = sqlx::PgConnection::connect(url).await.unwrap();
        let index: Option<String> = sqlx::query_scalar("SELECT to_regclass($1)::text")
            .bind(format!(
                "\"{schema}\".{}",
                crystalline_index::postgres::SEARCH_INDEX
            ))
            .fetch_one(&mut raw)
            .await
            .unwrap();
        raw.close().await.unwrap();
        assert!(
            index.is_some(),
            "the open did not build {} in {schema}; see its warning",
            crystalline_index::postgres::SEARCH_INDEX
        );
        seed(&store).await;
        store.analyze().await.unwrap();
        store
    }

    /// Grow an [`open_seeded`] store by [`BULK_ENGRAMS`] and refresh its
    /// statistics.
    async fn grow_to_scale(store: &PostgresStore, url: &str, schema: &str) {
        bulk_seed(url, schema).await;
        store.analyze().await.unwrap();
    }

    /// The entries planned on the grown fixture rather than the plain one: the
    /// four `$contains` statements, whose claim is the side table driving the
    /// join, and the scoped lexical scan, whose claim is the trigram index
    /// over the search column. Postgres only prefers either once `engram` is
    /// too big to walk.
    /// Every other entry keeps the plain fixture its claim was measured on.
    fn planned_at_scale(entry: &HotStatement) -> bool {
        entry.issued_by.starts_with("search::metadata_clause")
            || entry.issued_by == "search::scored_lexical"
    }

    /// The postgres twin of `the_domain_counts_read_no_table_per_domain_on_turso`:
    /// no count hangs on the domain row. Each child table is read once, the
    /// engrams once for themselves and once beside each child, whose actor
    /// they know.
    #[tokio::test]
    async fn the_domain_counts_read_no_table_per_domain_on_postgres() {
        let Some(scratch) = crate::pg::scratch("cp") else {
            return;
        };
        let store = open_seeded(scratch.url(), scratch.name()).await;
        let plan = store
            .explain_json(crystalline_index::postgres::DOMAIN_STATS_SQL)
            .await
            .unwrap();
        let mut all = Vec::new();
        nodes(&plan, &mut all);
        assert!(
            !all.iter()
                .any(|node| node["Parent Relationship"] == "SubPlan"),
            "a count runs once per domain: {plan}"
        );
        for (table, passes) in [
            ("observation", 1),
            ("relation", 1),
            ("link", 1),
            ("engram", 4),
        ] {
            let reads = all
                .iter()
                .filter(|node| node["Relation Name"] == table)
                .count();
            assert_eq!(reads, passes, "passes over {table}: {plan}");
        }
    }

    /// Every hot statement reaches its rows through an index, on postgres.
    ///
    /// `enable_seqscan = off` (inside `explain_json`) is what makes this
    /// meaningful on a fixture: without it a statement with no usable index is
    /// planned as a scan that happens to be cheap over a few hundred rows, and
    /// the test passes on exactly the corpus size nobody has a problem with.
    /// With it, a statement no index can serve is planned as a scan anyway - the
    /// setting is a cost penalty, not a prohibition - and that is the signal.
    ///
    /// Two passes over one store: every entry on the plain fixture, then the
    /// [`planned_at_scale`] entries after [`grow_to_scale`].
    #[tokio::test]
    async fn every_hot_statement_is_index_served_on_postgres() {
        let Some(scratch) = crate::pg::scratch("cp") else {
            return;
        };
        let store = open_seeded(scratch.url(), scratch.name()).await;
        let (at_scale, plain): (Vec<HotStatement>, Vec<HotStatement>) =
            registry().into_iter().partition(planned_at_scale);
        assert_eq!(
            at_scale.len(),
            5,
            "the four $contains entries and the scoped lexical scan"
        );

        for (pass, entries) in [plain, at_scale].into_iter().enumerate() {
            if pass == 1 {
                grow_to_scale(&store, scratch.url(), scratch.name()).await;
            }
            for entry in entries {
                let sql = bind_literals(
                    &(entry.postgres)(),
                    entry.literals_pg.unwrap_or(entry.literals),
                );
                let plan = store.explain_json(&sql).await.unwrap_or_else(|e| {
                    panic!("{} did not explain: {e}. Statement: {sql}", entry.issued_by)
                });
                let permitted = entry.scan_expected_pg.unwrap_or(entry.scan_expected);
                for (table, node) in unseeked_reads(&plan) {
                    assert!(
                        permitted.iter().any(|(t, _)| *t == table),
                        "{} reads `{table}` without seeking an index, with enable_seqscan \
                         off, so no index covers its predicate. Node: {node}. \
                         Statement: {sql}",
                        entry.issued_by
                    );
                }
                let seen = index_names(&plan);
                for index in entry.postgres_must_seek {
                    assert!(
                        seen.iter().any(|name| name == index),
                        "{} must be served by {index} by name; the plan read {seen:?}. \
                         Statement: {sql}",
                        entry.issued_by
                    );
                }
                // The folder probe seeks on its expression, not merely through
                // the index: with sequential scans off, a read of the whole
                // index on `domain_id` and `actor` names it too.
                if entry.issued_by == "Store::engram_rows_under_reflections" {
                    let text = plan.to_string();
                    assert!(
                        text.contains("\"Index Cond\":\"((lower("),
                        "Store::engram_rows_under_reflections must seek on the folder \
                         expression; the plan was {text}. Statement: {sql}"
                    );
                }
                if entry.issued_by == "Store::contradiction_pairs_scored" {
                    assert!(
                        seen.iter().any(|name| {
                            name == "idx_contradiction_pair_domain"
                                || name == "idx_contradiction_pair_model"
                        }),
                        "Store::contradiction_pairs_scored must seek one of its two indexes; \
                         the plan read {seen:?}. Statement: {sql}"
                    );
                }
                // The scoped lexical scan's own claim at scale: `engram` is
                // reached through an index condition (the trigram index's rows
                // by primary key), never walked in id order with the domain
                // and the word as a filter. A walk of `engram_pkey` carries no `Index
                // Cond` of its own (the domain test sits in a `Filter` or in the
                // `Join Filter` of the loop above it), so `unseeked_reads` alone
                // does not see it.
                if entry.issued_by == "search::scored_lexical" {
                    let mut all = Vec::new();
                    nodes(&plan, &mut all);
                    for node in all.iter().filter(|node| node["Relation Name"] == "engram") {
                        assert!(
                            node["Index Name"] != "engram_pkey" || node.get("Index Cond").is_some(),
                            "search::scored_lexical walks engram in id order instead of seeking \
                             the domain: {node}. Whole plan: {plan}"
                        );
                    }
                }
                // The lexical prefilter's real claim, the same one the turso leg
                // makes: bounded whenever it is sorted.
                if entry.issued_by == "search::scored_lexical"
                    || entry.issued_by.starts_with("search::filter_only")
                {
                    assert!(
                        !has_node(&plan, "Sort") || has_node(&plan, "Limit"),
                        "{} sorts a body projection with no bound: {plan}",
                        entry.issued_by
                    );
                }
            }
        }
    }

    /// How many engrams the first-load tests write in one transaction: enough
    /// that a walk of the domain and a seek no longer cost the same by the
    /// planner's estimate.
    const FIRST_LOAD: usize = 1_500;

    /// Write [`FIRST_LOAD`] engrams with their references into `domain`, in
    /// the transaction the caller holds open.
    async fn load_uncommitted(store: &PostgresStore, domain: DomainId) {
        for i in 0..FIRST_LOAD {
            let text = crate::perf::linked_engram(i, FIRST_LOAD);
            let engram = crystalline_core::parse_engram(&text).unwrap();
            let record = crystalline_index::EngramRecord::from_engram(
                &engram,
                &format!("dir{}/e{i}.md", i % 20),
                crystalline_index::FileStamp {
                    mtime: 0,
                    size: 0,
                    sha256: format!("{i}"),
                },
            );
            store.upsert_engram(domain, &record).await.unwrap();
        }
    }

    /// Every statement a load runs per engram or per reference that looks up
    /// an `engram` row by address seeks that address. A read bounded by the
    /// domain alone names an index too, and reads every row loaded so far.
    async fn assert_a_load_seeks_addresses(store: &PostgresStore, domain: DomainId, when: &str) {
        let id = domain.0.to_string();
        for issued_by in [
            "Store::upsert_engram (probe)",
            "Store::resolve_pending_relations",
            "Store::resolve_pending_links",
        ] {
            let entry = registry()
                .into_iter()
                .find(|e| e.issued_by == issued_by)
                .expect("the statement is in the registry");
            let mut literals = entry.literals.to_vec();
            literals[0] = &id;
            let sql = bind_literals(&(entry.postgres)(), &literals);
            let plan = store.explain_json(&sql).await.unwrap();
            let mut all = Vec::new();
            nodes(&plan, &mut all);
            let mut reads = 0;
            for node in &all {
                // A bitmap scan names its index on the node below the heap's.
                let on_engram = node["Relation Name"] == "engram"
                    || node["Index Name"]
                        .as_str()
                        .is_some_and(|n| n.starts_with("idx_engram_"));
                if !on_engram || node["Node Type"] == "Bitmap Heap Scan" {
                    continue;
                }
                reads += 1;
                let cond = node["Index Cond"].as_str().unwrap_or_default();
                assert!(
                    ["(path = ", "(permalink = ", "(lower(title) = "]
                        .iter()
                        .any(|address| cond.contains(address)),
                    "{issued_by}, {when}, walks the domain instead of seeking an address: {node}"
                );
            }
            assert!(reads >= 2, "{issued_by} reads engram: {plan}");
        }
    }

    /// The first load of a new database is one transaction, so `engram` has no
    /// statistics until it is over. Without them an index looks as cheap on the
    /// domain and the actor alone as on the address, and the partial
    /// `idx_engram_base_path_c` won: every upsert read every row loaded before
    /// it, and every reference in the resolve pass read them all.
    #[tokio::test]
    async fn a_first_load_seeks_addresses_without_statistics() {
        let Some(scratch) = crate::pg::scratch("cp") else {
            return;
        };
        let store = PostgresStore::open_in_schema(scratch.url(), scratch.name())
            .await
            .unwrap();
        let domain = store
            .upsert_domain("d", None, DomainKind::Virtual)
            .await
            .unwrap();
        let tx = store.begin().await.unwrap();
        load_uncommitted(&store, domain).await;
        assert_a_load_seeks_addresses(&store, domain, "without statistics").await;
        tx.rollback().await.unwrap();
    }

    /// The same for a second domain beside one whose statistics are in: they
    /// do not know the new domain's id, so a lookup by that id is estimated at
    /// one row and any index that starts with `domain_id` looks like a seek.
    #[tokio::test]
    async fn a_load_beside_old_statistics_seeks_addresses() {
        let Some(scratch) = crate::pg::scratch("cp") else {
            return;
        };
        let store = PostgresStore::open_in_schema(scratch.url(), scratch.name())
            .await
            .unwrap();
        let mut domains = Vec::new();
        for name in ["d", "other"] {
            domains.push(
                store
                    .upsert_domain(name, None, DomainKind::Virtual)
                    .await
                    .unwrap(),
            );
        }
        let tx = store.begin().await.unwrap();
        load_uncommitted(&store, domains[0]).await;
        tx.commit().await.unwrap();
        store.analyze().await.unwrap();
        let tx = store.begin().await.unwrap();
        load_uncommitted(&store, domains[1]).await;
        assert_a_load_seeks_addresses(&store, domains[1], "beside old statistics").await;
        tx.rollback().await.unwrap();
    }

    /// What a load reads grows with what it loads, over every statement it
    /// runs: the rows postgres read from each table and index for a first and
    /// for a second domain, counted by the server, stay under a fixed number
    /// per engram. A walk per engram of what is loaded so far reads half the
    /// domain each time.
    #[tokio::test]
    async fn a_load_reads_a_fixed_number_of_rows_per_engram() {
        use sqlx::Connection;
        /// Rows one table or index may give per engram. While a domain holds a
        /// few hundred engrams a walk of it costs what a seek does, and the
        /// planner takes either: about 370,000 rows in all, however large the
        /// domain grows, so 250 per engram here. A probe that walks the domain
        /// all the way reads 1,500 per engram at this size.
        const PER_ENGRAM: i64 = 500;
        let Some(scratch) = crate::pg::scratch("cp") else {
            return;
        };
        let corpus = tempfile::tempdir().unwrap();
        for i in 0..FIRST_LOAD {
            let dir = corpus.path().join(format!("dir{}", i % 20));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join(format!("e{i}.md")),
                crate::perf::linked_engram(i, FIRST_LOAD),
            )
            .unwrap();
        }
        let mut raw = sqlx::PgConnection::connect(scratch.url()).await.unwrap();
        let mut before: std::collections::HashMap<String, i64> = Default::default();
        for name in ["first", "second"] {
            let store = PostgresStore::open_in_schema(scratch.url(), scratch.name())
                .await
                .unwrap();
            let report = sync_domain(&store, name, corpus.path()).await.unwrap();
            assert_eq!(report.added, FIRST_LOAD);
            store.analyze().await.unwrap();
            // A session's reads are in the server's counts once it has ended.
            drop(store);
            let mut now: Vec<(String, i64)> = Vec::new();
            for _ in 0..100 {
                now = sqlx::query_as(
                    "SELECT relname::text, coalesce(seq_tup_read, 0)::int8 \
                     FROM pg_stat_user_tables WHERE schemaname=$1 \
                     UNION ALL SELECT indexrelname::text, idx_tup_read::int8 \
                     FROM pg_stat_user_indexes WHERE schemaname=$1",
                )
                .bind(scratch.name())
                .fetch_all(&mut raw)
                .await
                .unwrap();
                let read = |rel: &str| {
                    now.iter().find(|(n, _)| n == rel).map_or(0, |(_, n)| *n)
                        - before.get(rel).copied().unwrap_or(0)
                };
                if read("engram_pkey") >= FIRST_LOAD as i64 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            let mut reads: Vec<(i64, String)> = now
                .iter()
                .map(|(rel, n)| {
                    let read = n - before.get(rel).copied().unwrap_or(0);
                    (read / FIRST_LOAD as i64, rel.clone())
                })
                .collect();
            reads.sort_by(|a, b| b.cmp(a));
            eprintln!("{name} domain, rows read per engram: {:?}", &reads[..4]);
            assert!(reads.iter().any(|(n, _)| *n > 0), "the counts arrived");
            for (per_engram, rel) in &reads {
                assert!(
                    *per_engram <= PER_ENGRAM,
                    "the load of the {name} domain read {per_engram} rows of {rel} per engram"
                );
            }
            before = now.into_iter().collect();
        }
    }

    /// The postgres twin of `the_contains_filter_drives_from_the_side_table`:
    /// each of the four `$contains` entries seeks `idx_engram_meta_value_key_value`
    /// on key and value, reads `engram` only through `engram_pkey` with the side
    /// table's `engram_id` as its condition, and runs no subplan per engram row.
    /// Without this, a scoped plan that walks the domain through
    /// `idx_engram_domain` and hash-joins it against the side table passes
    /// `every_hot_statement_is_index_served_on_postgres`, because that walk has
    /// an index condition. Planner settings stay as `explain_json` leaves them;
    /// the claim is about the fixture's real statistics.
    #[tokio::test]
    async fn the_contains_filter_drives_from_the_side_table_on_postgres() {
        let Some(scratch) = crate::pg::scratch("cp") else {
            return;
        };
        let store = open_seeded(scratch.url(), scratch.name()).await;
        grow_to_scale(&store, scratch.url(), scratch.name()).await;
        let entries: Vec<HotStatement> = registry()
            .into_iter()
            .filter(|entry| entry.issued_by.starts_with("search::metadata_clause"))
            .collect();
        assert_eq!(entries.len(), 4, "two operators, unscoped and scoped");
        for entry in entries {
            let sql = bind_literals(
                &(entry.postgres)(),
                entry.literals_pg.unwrap_or(entry.literals),
            );
            let plan = store.explain_json(&sql).await.unwrap();
            let mut all = Vec::new();
            nodes(&plan, &mut all);
            assert!(
                all.iter().any(|node| {
                    node["Index Name"] == META_VALUE_INDEX
                        && node["Index Cond"]
                            .as_str()
                            .is_some_and(|cond| cond.contains("key =") && cond.contains("value ="))
                }),
                "{} must seek {META_VALUE_INDEX} on key and value: {plan}",
                entry.issued_by
            );
            for node in all.iter().filter(|node| node["Relation Name"] == "engram") {
                let by_key = matches!(
                    node["Node Type"].as_str(),
                    Some("Index Scan" | "Index Only Scan")
                ) && node["Index Name"] == "engram_pkey"
                    && node["Index Cond"]
                        .as_str()
                        .is_some_and(|cond| cond.contains("m.engram_id"));
                assert!(
                    by_key,
                    "{}: engram must be reached by primary key from the side table, \
                     never walked: {node}. Whole plan: {plan}",
                    entry.issued_by
                );
            }
            assert!(
                !all.iter()
                    .any(|node| node["Parent Relationship"] == "SubPlan"),
                "{}: the filter still runs once per engram row: {plan}",
                entry.issued_by
            );
        }
    }

    /// A two-word text search reads `engram_content` through the trigram index
    /// over the search column (v39), one bitmap index scan per word, and
    /// never as a pass over every body: the claim that fixed a 2 s scan of
    /// 41 domains. Unscoped, on the grown fixture, where 400 of 20,400
    /// engrams hold both words.
    #[tokio::test]
    async fn a_two_word_text_search_is_served_by_the_trigram_index() {
        let Some(scratch) = crate::pg::scratch("cp") else {
            return;
        };
        let store = open_seeded(scratch.url(), scratch.name()).await;
        grow_to_scale(&store, scratch.url(), scratch.name()).await;
        let words = format!(
            "AND {} AND {}",
            crystalline_index::postgres::search_term_clause(1),
            crystalline_index::postgres::search_term_clause(2)
        );
        let sql = bind_literals(
            &crystalline_index::postgres::lexical_candidate_sql(
                BASE_SCREEN,
                &words,
                crystalline_index::LEXICAL_CANDIDATE_CAP,
            ),
            &["'%engram%'", "'%points%'"],
        );
        let plan = store.explain_json(&sql).await.unwrap();
        let mut all = Vec::new();
        nodes(&plan, &mut all);
        assert!(
            all.iter()
                .any(|node| node["Node Type"] == "Bitmap Index Scan"
                    && node["Index Name"] == crystalline_index::postgres::SEARCH_INDEX),
            "a two-word search must read {} by a bitmap index scan: {plan}",
            crystalline_index::postgres::SEARCH_INDEX
        );
        assert!(
            unseeked_reads(&plan).is_empty(),
            "no guarded table is read without an index: {plan}"
        );
    }

    /// The postgres guard fails when an index it depends on is gone.
    ///
    /// The twin of the turso red, kept for the same reason: a plan test nobody
    /// has seen fail is a plan test nobody knows the teeth of.
    #[tokio::test]
    async fn a_dropped_index_is_caught_by_the_postgres_plan_guard() {
        let Some(scratch) = crate::pg::scratch("cp") else {
            return;
        };
        let store = open_seeded(scratch.url(), scratch.name()).await;
        // All four, not three: `idx_engram_title_lower` is
        // `(domain_id, lower(title))`, so its leading column serves
        // `domain_id=$1` on its own and leaving it in place left the plan a
        // bitmap scan through it rather than the sequential scan this red is
        // about. Measured, not assumed.
        for index in [
            "idx_engram_domain",
            "idx_engram_path_actor",
            "idx_engram_permalink_actor",
            "idx_engram_title_lower",
            // Partial on the base rows and led by `domain_id`, so it serves
            // the base filter on its own just as the title index does.
            "idx_engram_base_path_c",
            // Led by the folder expression, but it carries `domain_id` and
            // `actor` after it, and with sequential scans off postgres reads
            // the whole of it as a bitmap scan on those two (measured).
            "idx_engram_reflection_head",
        ] {
            store.drop_index(index).await.unwrap();
        }
        store.analyze().await.unwrap();

        let entry = registry()
            .into_iter()
            .find(|e| e.issued_by == "Store::file_stamps")
            .expect("file_stamps is in the registry");
        let sql = bind_literals(
            &(entry.postgres)(),
            entry.literals_pg.unwrap_or(entry.literals),
        );
        let plan = store.explain_json(&sql).await.unwrap();
        assert!(
            unseeked_reads(&plan).iter().any(|(t, _)| t == "engram"),
            "with every engram index dropped the plan must be a scan, so the green run \
             means something: {plan}"
        );
    }
}

/// The postgres upsert probe is planned on every call, never from a cached
/// generic plan. sqlx prepares each statement, and postgres moves a prepared
/// statement to a generic plan after five calls. A generic plan made while
/// `engram` was empty (the first index of a new database) seeks the path index
/// on `(domain_id, actor)` and filters path or permalink, which walks the whole
/// domain on every probe: 9.9 ms and 19,999 rows removed at 20,000 engrams
/// (2026-10-10). `persistent(false)` plans it against the table as it is.
#[cfg(feature = "postgres")]
#[test]
fn the_postgres_upsert_probe_is_planned_per_call() {
    let src = include_str!("../../src/postgres/mod.rs");
    let at = src
        .find("sqlx::query(UPSERT_PROBE_SQL)")
        .expect("upsert_row runs the shared probe");
    let end = at + src[at..].find(".await").expect("the probe is awaited");
    let call = &src[at..end];
    assert!(
        call.contains(".persistent(false)"),
        "the upsert probe is prepared and can be cached as a generic plan: {call}"
    );
}

/// The body of the function whose signature starts with `signature`, up to
/// the closing brace at the signature's own indentation, so a function
/// inside an `impl` block is cut where it ends, not at the end of the impl.
fn function_body<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source.find(signature).expect("the function is in the file");
    let line_start = source[..start].rfind('\n').map_or(0, |i| i + 1);
    let indent = &source[line_start..start];
    let close = format!("\n{indent}}}\n");
    let end = start + source[start..].find(&close).expect("the function ends");
    &source[start..end]
}

/// The child rows of a postgres upsert are deleted in one round trip. Each
/// statement is a round trip to the server, and a full reindex runs the child
/// delete once per engram, so six statements here made the full reindex six
/// round trips per engram slower than the first index, which never runs it.
#[test]
fn the_postgres_child_delete_is_one_statement() {
    let src = include_str!("../../src/postgres/mod.rs");
    let body = function_body(src, "async fn delete_children(");
    assert_eq!(
        body.matches("sqlx::query(").count(),
        1,
        "one statement for the six child tables: {body}"
    );
}

/// The six child tables an upsert recreates, and so the child delete must clear.
#[cfg(feature = "postgres")]
const CHILD_TABLES: [&str; 6] = [
    "observation_tag",
    "observation",
    "engram_tag",
    "engram_meta_value",
    "relation",
    "link",
];

/// The child tables the statement does not delete from.
#[cfg(feature = "postgres")]
fn child_tables_not_deleted(sql: &str) -> Vec<&'static str> {
    CHILD_TABLES
        .into_iter()
        .filter(|t| !sql.contains(&format!("DELETE FROM {t} ")))
        .collect()
}

/// The one-statement child delete still names all six tables the six old
/// statements deleted from. Folding six statements into one `WITH` chain makes
/// a dropped arm a silent leak of stale child rows, which no other test sees.
#[cfg(feature = "postgres")]
#[test]
fn the_postgres_child_delete_names_all_six_child_tables() {
    let sql = crystalline_index::postgres::DELETE_CHILDREN_SQL;
    assert_eq!(
        child_tables_not_deleted(sql),
        Vec::<&str>::new(),
        "DELETE_CHILDREN_SQL must delete from every child table: {sql}"
    );
    // The check bites: the statement with one arm removed is caught.
    let without_links = sql.replace("DELETE FROM link ", "SELECT 1 FROM link ");
    assert_eq!(child_tables_not_deleted(&without_links), vec!["link"]);
    let without_relations = sql.replace("DELETE FROM relation ", "SELECT 1 FROM relation ");
    assert_eq!(
        child_tables_not_deleted(&without_relations),
        vec!["relation"]
    );
}

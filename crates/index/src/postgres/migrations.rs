//! Versioned, idempotent schema migrations for the PostgreSQL backend.
//!
//! The mechanism is the same hand-rolled ledger the Turso backend uses: a
//! `schema_migration(version, applied_at)` table records applied versions and on
//! open every migration whose version is above the recorded maximum is applied.
//! The DDL itself is the Postgres dialect and is not shared with Turso
//! (`BIGINT GENERATED ALWAYS AS IDENTITY` vs `AUTOINCREMENT`, `JSONB` vs `TEXT`,
//! `vector(384)` vs `F32_BLOB(384)`), so a shared migrations directory buys
//! nothing. Postgres has no existing users, so its schema starts at its own v1
//! that bakes in everything the current [`crate::Store`] trait exercises in one
//! step rather than replaying the Turso migration history.

use sqlx::{AssertSqlSafe, PgConnection};

use crate::error::{IndexError, Result};
use crystalline_core::time;

/// One migration: a version number and the DDL that raises the schema to it.
pub struct Migration {
    /// The monotonically increasing version.
    pub version: i64,
    /// A human label for diagnostics.
    pub label: &'static str,
    /// The DDL, one or more `;`-separated statements.
    pub sql: &'static str,
}

/// The ordered list of migrations. Append-only: never edit a shipped migration.
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        label: "initial schema",
        sql: SCHEMA_V1,
    },
    Migration {
        version: 2,
        label: "domain kind",
        sql: SCHEMA_V2,
    },
    Migration {
        version: 3,
        label: "domain host lock",
        sql: SCHEMA_V3,
    },
    Migration {
        version: 4,
        label: "title-lower expression index",
        sql: SCHEMA_V4,
    },
    Migration {
        version: 5,
        label: "link unresolved partial index",
        sql: SCHEMA_V5,
    },
    Migration {
        version: 6,
        label: "case-folded tag identity",
        sql: SCHEMA_V6,
    },
    Migration {
        version: 7,
        label: "tag alias map",
        sql: SCHEMA_V7,
    },
    Migration {
        version: 8,
        label: "engram attachments",
        sql: SCHEMA_V8,
    },
    Migration {
        version: 9,
        label: "raw reference text",
        sql: SCHEMA_V9,
    },
    Migration {
        version: 10,
        label: "domain registration stamp",
        sql: SCHEMA_V10,
    },
    Migration {
        version: 11,
        label: "domain rebuild marker",
        sql: SCHEMA_V11,
    },
    Migration {
        version: 12,
        label: "engram actor dimension",
        sql: SCHEMA_V12,
    },
    Migration {
        version: 13,
        label: "domain rebuild kind",
        sql: SCHEMA_V13,
    },
    Migration {
        version: 14,
        label: "engram body in its own table",
        sql: SCHEMA_V14,
    },
    Migration {
        version: 15,
        label: "domain spellings",
        sql: SCHEMA_V15,
    },
    Migration {
        version: 16,
        label: "unbind references an unknown prefix bound at home",
        sql: SCHEMA_V16,
    },
    Migration {
        version: 17,
        label: "contradiction scores",
        sql: SCHEMA_V17,
    },
    Migration {
        version: 18,
        label: "metadata values",
        sql: SCHEMA_V18,
    },
    Migration {
        version: 19,
        label: "c-collated base path index",
        sql: SCHEMA_V19,
    },
    Migration {
        version: 20,
        label: "reflection index",
        sql: SCHEMA_V20,
    },
    Migration {
        version: 21,
        label: "reflection assets",
        sql: SCHEMA_V21,
    },
    Migration {
        version: 22,
        label: "reflection chunks",
        sql: SCHEMA_V22,
    },
    Migration {
        version: 23,
        label: "reflection chunks by domain",
        sql: SCHEMA_V23,
    },
    Migration {
        version: 24,
        label: "engram rows under the Reflection folder",
        sql: SCHEMA_V24,
    },
    Migration {
        version: 25,
        label: "domain host move",
        sql: SCHEMA_V25,
    },
    Migration {
        version: 26,
        label: "wikilink display text",
        sql: SCHEMA_V26,
    },
    Migration {
        version: 27,
        label: "automation lease and runs",
        sql: SCHEMA_V27,
    },
    Migration {
        version: 28,
        label: "automation lease pull request and written paths",
        sql: SCHEMA_V28,
    },
    Migration {
        version: 29,
        label: "reflection disclosures",
        sql: SCHEMA_V29,
    },
    Migration {
        version: 30,
        label: "wikilink whole target text",
        sql: SCHEMA_V30,
    },
    Migration {
        version: 31,
        label: "instance owner",
        sql: SCHEMA_V31,
    },
    Migration {
        version: 32,
        label: "instance config",
        sql: SCHEMA_V32,
    },
    Migration {
        version: 33,
        label: "instance secrets",
        sql: SCHEMA_V33,
    },
    Migration {
        version: 34,
        label: "reflection reconcile state",
        sql: SCHEMA_V34,
    },
    Migration {
        version: 35,
        label: "reflection covered engrams",
        sql: SCHEMA_V35,
    },
    Migration {
        version: 36,
        label: "automation run due set at start",
        sql: SCHEMA_V36,
    },
    Migration {
        version: 37,
        label: "automation run failure kind",
        sql: SCHEMA_V37,
    },
    Migration {
        version: 38,
        label: "reflection dismissed folders",
        sql: SCHEMA_V38,
    },
    Migration {
        version: 39,
        label: "text search column",
        sql: SCHEMA_V39,
    },
    Migration {
        version: 40,
        label: "run usage",
        sql: SCHEMA_V40,
    },
];

/// A ledger and the ordered steps that raise it: the index set, and the
/// auth tables' own set. Both run through [`apply_locked_set`] under the one
/// `MIGRATION_LOCK`.
pub struct MigrationSet {
    /// The ledger table that records the applied versions, `(version BIGINT
    /// PRIMARY KEY, applied_at TEXT NOT NULL)`.
    pub ledger: &'static str,
    /// The steps, ascending by version. Append-only.
    pub steps: &'static [Migration],
    /// Whether a step's data backfill (Rust code keyed by version) runs after
    /// its DDL. Only the index set has any.
    pub index_backfill: bool,
}

/// The index schema's set, ledger `schema_migration`.
pub const INDEX_SET: MigrationSet = MigrationSet {
    ledger: "schema_migration",
    steps: MIGRATIONS,
    index_backfill: true,
};

// The whole current schema in one step. The temporal columns stay TEXT ISO
// strings, not `date`/`timestamptz`, so the canonical current filter and every
// lexical comparison are byte-identical to Turso and the shared parity suite
// ports directly. `metadata` is JSONB so filters use native `->>` operators.
// The chunk embedding starts at `vector(384)` with an HNSW cosine index,
// matching the local default model; `PostgresStore::ensure_embedding_width`
// resizes the column (and its index) to whatever the active provider's dims
// are, so this starting width is just the initial value, not a fixed limit.
const SCHEMA_V1: &str = r#"
CREATE EXTENSION IF NOT EXISTS vector WITH SCHEMA public;

CREATE TABLE domain (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    path TEXT NOT NULL,
    last_sync TEXT
);

CREATE TABLE engram (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    domain_id BIGINT NOT NULL REFERENCES domain(id),
    path TEXT NOT NULL,
    permalink TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    engram_type TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT '',
    recorded_at TEXT,
    valid_from TEXT,
    valid_to TEXT,
    timestamp TEXT,
    description TEXT,
    content TEXT NOT NULL DEFAULT '',
    metadata JSONB NOT NULL DEFAULT '{}',
    mtime BIGINT NOT NULL DEFAULT 0,
    size BIGINT NOT NULL DEFAULT 0,
    sha256 TEXT NOT NULL DEFAULT '',
    UNIQUE(domain_id, permalink)
);

CREATE UNIQUE INDEX idx_engram_path ON engram(domain_id, path);
CREATE INDEX idx_engram_current ON engram(status, valid_from, valid_to);
CREATE INDEX idx_engram_type ON engram(engram_type);
CREATE INDEX idx_engram_recorded ON engram(recorded_at);
CREATE INDEX idx_engram_domain ON engram(domain_id);

CREATE TABLE observation (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    engram_id BIGINT NOT NULL REFERENCES engram(id),
    line BIGINT NOT NULL DEFAULT 0,
    category TEXT NOT NULL DEFAULT '',
    content TEXT NOT NULL DEFAULT '',
    context TEXT
);
CREATE INDEX idx_observation_engram ON observation(engram_id);

CREATE TABLE relation (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    engram_id BIGINT NOT NULL REFERENCES engram(id),
    domain_id BIGINT NOT NULL,
    line BIGINT NOT NULL DEFAULT 0,
    rel_type TEXT NOT NULL DEFAULT '',
    to_target TEXT NOT NULL DEFAULT '',
    to_domain TEXT,
    to_id BIGINT
);
CREATE INDEX idx_relation_engram ON relation(engram_id);
CREATE INDEX idx_relation_unresolved ON relation(domain_id, to_target) WHERE to_id IS NULL;
CREATE INDEX idx_relation_to ON relation(to_id);

CREATE TABLE link (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    engram_id BIGINT NOT NULL REFERENCES engram(id),
    domain_id BIGINT NOT NULL,
    line BIGINT NOT NULL DEFAULT 0,
    to_target TEXT NOT NULL DEFAULT '',
    to_domain TEXT,
    to_id BIGINT
);
CREATE INDEX idx_link_engram ON link(engram_id);
CREATE INDEX idx_link_to ON link(to_id);

CREATE TABLE tag (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name TEXT NOT NULL UNIQUE
);

CREATE TABLE engram_tag (
    engram_id BIGINT NOT NULL REFERENCES engram(id),
    tag_id BIGINT NOT NULL REFERENCES tag(id),
    PRIMARY KEY (engram_id, tag_id)
);
CREATE INDEX idx_engram_tag_tag ON engram_tag(tag_id);

CREATE TABLE observation_tag (
    observation_id BIGINT NOT NULL REFERENCES observation(id),
    tag_id BIGINT NOT NULL REFERENCES tag(id),
    PRIMARY KEY (observation_id, tag_id)
);
CREATE INDEX idx_observation_tag_tag ON observation_tag(tag_id);

CREATE TABLE chunk (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    engram_id BIGINT NOT NULL REFERENCES engram(id),
    seq BIGINT NOT NULL DEFAULT 0,
    text TEXT NOT NULL DEFAULT '',
    text_hash TEXT NOT NULL DEFAULT '',
    model TEXT,
    dims BIGINT,
    embedding vector(384)
);
CREATE INDEX idx_chunk_engram ON chunk(engram_id);
CREATE INDEX idx_chunk_hash ON chunk(text_hash);
CREATE INDEX idx_chunk_model ON chunk(model);
CREATE INDEX idx_chunk_embedding ON chunk USING hnsw (embedding vector_cosine_ops);
"#;

// A domain gains a `kind` discriminator so a virtual domain (engrams in the
// database, no filesystem root) is told apart from a file domain. Unlike Turso,
// Postgres can drop the `path NOT NULL` cheaply, so a virtual domain stores
// `path = NULL`; `kind` is still the authoritative discriminator. Existing rows
// default to 'file'.
const SCHEMA_V2: &str = r#"
ALTER TABLE domain ADD COLUMN kind TEXT NOT NULL DEFAULT 'file';
ALTER TABLE domain ALTER COLUMN path DROP NOT NULL;
"#;

// The single-writer-per-file-domain host lock for shared-database
// collaboration, the Postgres twin of Turso's v4. One row per hosted file domain
// records the holding instance and its last heartbeat; a stale heartbeat or an
// explicit takeover lets another instance claim it. Times are TEXT ISO strings,
// compared lexically, matching every other temporal column.
const SCHEMA_V3: &str = r#"
CREATE TABLE domain_lock (
    domain_id BIGINT PRIMARY KEY REFERENCES domain(id),
    holder_instance_id TEXT NOT NULL,
    holder_label TEXT NOT NULL DEFAULT '',
    acquired_at TEXT NOT NULL,
    heartbeat_at TEXT NOT NULL
);
"#;

// The Postgres twin of Turso's v5: a case-insensitive title index for
// forward-reference resolution. Relations resolve their target with
// `lower(e.title) = lower(...)` scoped to a domain, and the find/inbound paths
// share the pattern; without an index each match is a full engram scan. Postgres
// supports functional indexes natively, so the existing queries are left
// untouched and only gain the index.
const SCHEMA_V4: &str = r#"
CREATE INDEX idx_engram_title_lower ON engram(domain_id, lower(title));
"#;

// The Postgres twin of Turso's v6. Prose wikilinks now resolve into the graph,
// so the batch resolver scans the `link` table for unresolved rows the same way
// the relation resolver scans `relation`. The partial index mirrors
// `idx_relation_unresolved` so each resolve pass seeks the pending links for a
// domain instead of scanning the whole table. Index-only, so no resync.
const SCHEMA_V5: &str = r#"
CREATE INDEX idx_link_unresolved ON link(domain_id, to_target) WHERE to_id IS NULL;
"#;

// The Postgres twin of Turso's v7: case-folded tag identity. Tag identity is now
// case-folded at intern time, so `Foo` and `foo` share one tag row. A database
// written before the fold can still hold case-duplicate rows; this migration
// merges them. Repoint every join row onto the lowest id per folded name, drop
// the join rows that still point at a duplicate, drop the duplicate tag rows and
// lowercase the survivors. The `ON CONFLICT DO NOTHING` step materializes the
// min-id form of each join row and silently absorbs the primary-key collision
// when one engram already carried both cases of a tag. Postgres `lower()` folds
// ASCII (and more), which is a superset of what verify E007 admits, so a
// canonical tag folds identically to Turso. Every join row ends on a surviving
// id, so no foreign key is left dangling.
const SCHEMA_V6: &str = r#"
INSERT INTO engram_tag(engram_id, tag_id)
SELECT et.engram_id, m.min_id
FROM engram_tag et
JOIN tag t ON t.id = et.tag_id
JOIN (SELECT lower(name) AS lname, MIN(id) AS min_id FROM tag GROUP BY lower(name)) m
  ON m.lname = lower(t.name)
ON CONFLICT DO NOTHING;

INSERT INTO observation_tag(observation_id, tag_id)
SELECT ot.observation_id, m.min_id
FROM observation_tag ot
JOIN tag t ON t.id = ot.tag_id
JOIN (SELECT lower(name) AS lname, MIN(id) AS min_id FROM tag GROUP BY lower(name)) m
  ON m.lname = lower(t.name)
ON CONFLICT DO NOTHING;

DELETE FROM engram_tag WHERE tag_id NOT IN (SELECT MIN(id) FROM tag GROUP BY lower(name));
DELETE FROM observation_tag WHERE tag_id NOT IN (SELECT MIN(id) FROM tag GROUP BY lower(name));

DELETE FROM tag WHERE id NOT IN (SELECT MIN(id) FROM tag GROUP BY lower(name));

UPDATE tag SET name = lower(name);
"#;

// The Postgres twin of Turso's v8: the derived tag-alias map. One row per
// `(domain, alias)` records the canonical spelling an old tag folds onto at
// query time, so a search on either spelling matches every engram tagged with a
// sibling. Derived purely from MANIFEST content and repopulated on the next sync
// per domain: an upgraded database carries no aliases until each domain resyncs
// (a new-feature grace), and a wipe+resync is the accepted way to backfill. The
// canonical index serves the reverse lookup during expansion.
const SCHEMA_V7: &str = r#"
CREATE TABLE tag_alias (
    domain_id BIGINT NOT NULL REFERENCES domain(id),
    alias TEXT NOT NULL,
    canonical TEXT NOT NULL,
    PRIMARY KEY (domain_id, alias)
);
CREATE INDEX idx_tag_alias_canonical ON tag_alias(domain_id, canonical);
"#;

// The Postgres twin of Turso's v9: binary attachments. One metadata row per
// asset under a domain's `assets/` folder, keyed by domain-relative path. A file
// domain keeps the bytes on disk and holds metadata only; a virtual domain has
// no filesystem, so its bytes live in `attachment_blob` as BYTEA, split off into
// its own table so the metadata listing never drags a blob through the row
// cache. `size` is the byte length and `modified` an RFC 3339 instant, matching
// the temporal columns' text form.
// The bracket text a reference was written with, kept beside the split of it.
//
// `LinkTarget::parse` is domain-agnostic: it splits `[[Log: Weekly Garden
// Notes]]` into a domain and a target exactly as it splits `[[ops:Runbook]]`,
// because nothing inside the brackets says which is which. Only the registry
// can tell them apart, and telling them apart means looking the whole original
// string up as a title - which `to_target` and `to_domain` have by then lost
// the whitespace of. So it is stored.
//
// Nullable, and deliberately not backfilled: a row written before this
// migration has no bracket text to recover, and there is no expression over
// `to_domain || to_target` that reconstructs it (the colon was trimmed around).
// Such a row resolves exactly as it does today - the fallback compares against
// NULL, which is never true - until the next reindex of its engram rewrites it.
const SCHEMA_V9: &str = r#"
ALTER TABLE relation ADD COLUMN IF NOT EXISTS to_raw TEXT;
ALTER TABLE link ADD COLUMN IF NOT EXISTS to_raw TEXT;
"#;

// When this domain was last seen in the configuration. TEXT RFC 3339 rather
// than `timestamptz`, matching `last_sync` and the Turso twin so the column
// compares lexically and identically on both backends.
//
// Nullable with no default and no backfill, and that is the point: every row
// that predates this migration reads NULL, and NULL means "never stamped", not
// "stamped infinitely long ago". A caller that ages the stamp to decide whether
// a domain has been gone long enough to collect must read NULL as no evidence
// at all and leave the row alone, so the first sweep after an upgrade collects
// nothing. Rows earn a stamp only by being seen registered.
const SCHEMA_V10: &str = r#"
ALTER TABLE domain ADD COLUMN IF NOT EXISTS last_registered TEXT;
"#;

// The Turso v12 column, same meaning: when a forced rebuild of this domain was
// stamped as started, RFC 3339, NULL when none is in flight. Nullable, no
// default, no backfill - a row written before this migration reads NULL, which
// is the truth for every one of them.
const SCHEMA_V11: &str = r#"
ALTER TABLE domain ADD COLUMN IF NOT EXISTS rebuild_started TEXT;
"#;

// The Turso v14 column, same meaning: which verb stamped the rebuild marker
// beside it, `full` or `wipe`, NULL when no rebuild is in flight and for a
// marker a binary older than the column stamped. Nullable, no default, no
// backfill, and converging on a retry the way every migration in this dialect
// does.
const SCHEMA_V13: &str = r#"
ALTER TABLE domain ADD COLUMN IF NOT EXISTS rebuild_kind TEXT;
"#;

// The actor dimension, the Turso v13 migration's twin. `actor = ''` is the base
// row - the one the domain's files on disk say exists - and any other value is
// one actor's private draft at that path, a full row in its own right so
// chunks, embeddings and graph rows key to its id exactly as a base row's do.
// `tombstone` is that actor's draft deletion of a base row. Both defaults are
// the base reading, so every row an upgrade finds stays the row it was and
// nothing needs a resync.
//
// Where Turso has to rebuild the table to be rid of a table-level UNIQUE, this
// dialect drops the constraint in place, so the ids, the child rows and the
// four non-unique indexes are never disturbed at all. What replaces the old
// pair is the same pair of actor-aware unique indexes, under the same names, so
// the two backends read alike: one path and one permalink may now carry one row
// per actor, and no actor may hold two rows at either.
//
// Every statement converges on a retry, the way v10 and v11 above it do. This
// dialect runs the DDL batch as one implicit transaction, so no half-applied
// schema is possible - but the version stamp is a separate statement, so a
// crash between the two would replay this migration on the next start, and a
// bare `ADD COLUMN` would wedge it on a duplicate-column error.
const SCHEMA_V12: &str = r#"
ALTER TABLE engram ADD COLUMN IF NOT EXISTS actor TEXT NOT NULL DEFAULT '';
ALTER TABLE engram ADD COLUMN IF NOT EXISTS tombstone BOOLEAN NOT NULL DEFAULT FALSE;

ALTER TABLE engram DROP CONSTRAINT IF EXISTS engram_domain_id_permalink_key;
DROP INDEX IF EXISTS idx_engram_path;

CREATE UNIQUE INDEX IF NOT EXISTS idx_engram_permalink_actor ON engram(domain_id, permalink, actor);
CREATE UNIQUE INDEX IF NOT EXISTS idx_engram_path_actor ON engram(domain_id, path, actor);
"#;

// The body moves out of `engram` into a table of its own, the Turso v15
// migration's twin. One row per engram, keyed by the engram's id.
//
// The reason is Turso's, not this dialect's: turso materializes a whole row
// payload for any column read, so every seek into `engram` paid for the body of
// that engram, and phase 1 of the semantic scan seeks the parent row once per
// chunk. Postgres TOASTs a large body out of line and never had that cost. The
// shape is mirrored anyway, because the two backends share every statement
// builder above them and a schema that differed here would mean two spellings
// of every read of a body.
//
// Where Turso has to rebuild the table to be rid of a column, this dialect
// drops it in place, so the ids, the child rows and every index are never
// disturbed. The copy runs before the drop, for the obvious reason.
//
// Every statement converges on a retry, the way the migrations above it do: the
// version stamp is a statement of its own, so a crash between the DDL and the
// stamp replays this migration on the next start. `IF NOT EXISTS` and `DROP
// COLUMN IF EXISTS` cover two of the three statements; the copy needs the
// block, because on a replay the column it reads is already gone and a bare
// `SELECT id, content FROM engram` would wedge the migration on an error rather
// than finding nothing to do.
//
// The guard asks `'engram'::regclass` rather than `information_schema` and a
// schema name, and that is load bearing: `regclass` resolves the bare name
// through `search_path` exactly as the `INSERT` and the `ALTER TABLE` below it
// do. A guard that named `current_schema()` instead would agree with them only
// while `engram` sits in the first entry of the path, and on a connection where
// it does not it would read false, skip the copy, and let the drop - which
// still finds the table through the path - take every body with it.
const SCHEMA_V14: &str = r#"
CREATE TABLE IF NOT EXISTS engram_content (
    engram_id BIGINT PRIMARY KEY REFERENCES engram(id),
    content TEXT NOT NULL DEFAULT ''
);

DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM pg_attribute
        WHERE attrelid = 'engram'::regclass
          AND attname = 'content'
          AND NOT attisdropped
    ) THEN
        INSERT INTO engram_content (engram_id, content)
        SELECT id, content FROM engram
        ON CONFLICT (engram_id) DO NOTHING;
    END IF;
END $$;

ALTER TABLE engram DROP COLUMN IF EXISTS content;
"#;

// Every spelling a domain answers to - its local name, its canonical name, its
// aliases - mapped to the domain row; the Turso v16 twin. Written to replay
// cleanly (`IF NOT EXISTS`, `ON CONFLICT DO NOTHING`) because the ledger stamp
// below is a separate statement, as v14 is. On a shared index the backfill
// covers every instance's rows, which is right: each row is its own name
// whichever instance registered it. The two partial `to_domain` indexes are
// the Turso twin's too: they serve the reads that ask by spelling.
const SCHEMA_V15: &str = r#"
CREATE TABLE IF NOT EXISTS domain_spelling (
    spelling TEXT PRIMARY KEY,
    domain_id BIGINT NOT NULL REFERENCES domain(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_domain_spelling_domain ON domain_spelling(domain_id);
INSERT INTO domain_spelling (spelling, domain_id) SELECT name, id FROM domain
ON CONFLICT (spelling) DO NOTHING;
CREATE INDEX IF NOT EXISTS idx_relation_to_domain ON relation(to_domain) WHERE to_domain IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_link_to_domain ON link(to_domain) WHERE to_domain IS NOT NULL;
"#;

// A reference with a domain prefix resolves only in the domain the prefix
// spells. Before this, a prefix that spelled no domain fell back to the
// source's own domain and bound the bare target there, so `[[ops:Runbook]]`
// written where `ops` is not registered landed on a home Runbook. The resolve
// pass no longer does that, but the rows it bound that way stay bound until
// their engram is reindexed, so this unbinds them once.
//
// Only the rows the current rule would not bind: a prefix no spelling holds,
// and a bound engram that is not the whole bracket text at home, the one
// reading such a prefix still gets. A row bound to that engram keeps it. A row
// written before `to_raw` existed compares against NULL and is unbound, which
// is what the current rule gives it too. The startup sync binds a file
// domain's rows again, and the engine's pass after it binds virtual domains
// and drafts, so every unbound row the whole text now reaches is bound. A row whose
// engram matches the whole text by title while another matches it by
// permalink keeps the title match (contrived, left as is).
// Idempotent, so a replay after a missed ledger stamp finds nothing the
// first run left behind. The Turso v17 twin.
const SCHEMA_V16: &str = r#"
UPDATE relation SET to_id = NULL
WHERE to_domain IS NOT NULL AND to_id IS NOT NULL
  AND NOT EXISTS (SELECT 1 FROM domain_spelling s WHERE s.spelling = relation.to_domain)
  AND NOT EXISTS (SELECT 1 FROM engram e WHERE e.id = relation.to_id
                  AND e.domain_id = relation.domain_id
                  AND (e.permalink = relation.to_raw OR lower(e.title) = lower(relation.to_raw)));
UPDATE link SET to_id = NULL
WHERE to_domain IS NOT NULL AND to_id IS NOT NULL
  AND NOT EXISTS (SELECT 1 FROM domain_spelling s WHERE s.spelling = link.to_domain)
  AND NOT EXISTS (SELECT 1 FROM engram e WHERE e.id = link.to_id
                  AND e.domain_id = link.domain_id
                  AND (e.permalink = link.to_raw OR lower(e.title) = lower(link.to_raw)));
"#;

// The Turso v18 tables, same meaning. Foreign keys are enforced here, so the
// declared cascades do the work on a delete; `delete_engram` and
// `clear_domain` still delete by hand for symmetry with Turso. Written to
// replay (`IF NOT EXISTS`), because the ledger stamp is a separate statement.
// `idx_contradiction_pair_domain` carries the order columns as its Turso twin
// does, so the two schemas stay the same, and the two `engram_b` indexes serve
// the second half of `delete_engram`'s `engram_a=$1 OR engram_b=$1` beside the
// primary keys that serve the first. `idx_contradiction_pair_model` serves
// `Store::scored_pair_count`'s `WHERE model=$1`, which names no domain and so
// cannot seek `idx_contradiction_pair_domain` - see the Turso twin's comment.
// `observation_vector` caches the embedding of each observation line the
// contradiction check pairs, keyed by the embedding model and the row hash of
// the folded text; it holds no text and no engram id, and its primary key
// serves every read - see the Turso twin's comment. A plain `BYTEA`, not a
// `vector` column: nothing searches these vectors in SQL.
//
// `domain.parse_generation` is the parser generation
// (`crystalline_core::PARSE_GENERATION`) the domain's rows were last derived
// with. An index this migration (the Turso v18 twin) upgrades has every row at 0, older than any
// parser that records one, so the first sync after the upgrade reparses each
// domain once and stamps it; a domain row created later is stamped with the
// current generation on insert, so a fresh index reparses nothing. Unreleased
// when it joined this migration (the Turso v18 twin), so it rides here rather than in one of its own.
const SCHEMA_V17: &str = r#"
CREATE TABLE IF NOT EXISTS contradiction_pair (
    domain_id BIGINT NOT NULL REFERENCES domain(id) ON DELETE CASCADE,
    engram_a BIGINT NOT NULL REFERENCES engram(id) ON DELETE CASCADE,
    engram_b BIGINT NOT NULL REFERENCES engram(id) ON DELETE CASCADE,
    checksum_a TEXT NOT NULL,
    checksum_b TEXT NOT NULL,
    cosine DOUBLE PRECISION NOT NULL,
    model TEXT NOT NULL,
    scored_at TEXT NOT NULL,
    PRIMARY KEY (engram_a, engram_b, model)
);
CREATE INDEX IF NOT EXISTS idx_contradiction_pair_domain ON contradiction_pair(domain_id, model, engram_a, engram_b);
CREATE INDEX IF NOT EXISTS idx_contradiction_pair_model ON contradiction_pair(model);

CREATE TABLE IF NOT EXISTS contradiction (
    domain_id BIGINT NOT NULL REFERENCES domain(id) ON DELETE CASCADE,
    engram_a BIGINT NOT NULL REFERENCES engram(id) ON DELETE CASCADE,
    engram_b BIGINT NOT NULL REFERENCES engram(id) ON DELETE CASCADE,
    line_a BIGINT NOT NULL,
    line_b BIGINT NOT NULL,
    hash_a TEXT NOT NULL,
    hash_b TEXT NOT NULL,
    model TEXT NOT NULL,
    score_ab DOUBLE PRECISION NOT NULL,
    score_ba DOUBLE PRECISION NOT NULL,
    similarity DOUBLE PRECISION NOT NULL DEFAULT 0,
    period BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (engram_a, engram_b, hash_a, hash_b, model)
);
CREATE INDEX IF NOT EXISTS idx_contradiction_engram_b ON contradiction(engram_b);
CREATE INDEX IF NOT EXISTS idx_contradiction_pair_engram_b ON contradiction_pair(engram_b);
CREATE INDEX IF NOT EXISTS idx_contradiction_domain ON contradiction(domain_id, model);

CREATE TABLE IF NOT EXISTS observation_vector (
    model TEXT NOT NULL,
    hash TEXT NOT NULL,
    dims BIGINT NOT NULL,
    vector BYTEA NOT NULL,
    PRIMARY KEY (model, hash)
);

ALTER TABLE domain ADD COLUMN IF NOT EXISTS parse_generation BIGINT NOT NULL DEFAULT 0;
"#;

// The Turso v19 twin. `IF NOT EXISTS`, because here a step and its stamp are
// not one transaction: a step that died during its backfill is replayed whole,
// and the backfill clears the table before it fills it, so a replay
// converges. Foreign keys are enforced here, so the cascade is real; the
// deletes are written out all the same, as on Turso.
const SCHEMA_V18: &str = r#"
CREATE TABLE IF NOT EXISTS engram_meta_value (
    engram_id BIGINT NOT NULL REFERENCES engram(id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    PRIMARY KEY (engram_id, key, value)
);
CREATE INDEX IF NOT EXISTS idx_engram_meta_value_key_value ON engram_meta_value(key, value, engram_id);
"#;

// The index the close-folder probe (`Store::folder_holds_other`) seeks on.
// The probe asks whether a folder holds a base row as a byte range over
// `path COLLATE "C"`, because only a bytewise order keeps every path under
// `notes/` between `notes/` and `notes0`: under a linguistic collation such as
// en_US the `/` is ignored at the first level, so `notes/zzz.md` sorts after
// `notes0` and the range would miss it. `idx_engram_path_actor` carries the
// default collation and cannot serve that range, so the probe scanned the
// whole domain. This index matches the probe's filter exactly: base rows only
// (`actor = ''`, the probe never asks about drafts, which the engine reads
// through `overlay_paths`), keyed on the domain and the C-collated path.
// `IF NOT EXISTS`, so a replay converges. No Turso twin: SQLite compares text
// bytewise by default, so `idx_engram_path_actor` already serves the range
// there.
const SCHEMA_V19: &str = r#"
CREATE INDEX IF NOT EXISTS idx_engram_base_path_c ON engram(domain_id, (path COLLATE "C")) WHERE actor = '';
"#;

// The Reflection's own index, the twin of Turso's v20: one row per reflection
// (and PACT.md) under a domain's `reflections/`, beside the engram tables and
// never joined to them. The unique index serves every statement.
const SCHEMA_V20: &str = r#"
CREATE TABLE IF NOT EXISTS reflection (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    domain_id BIGINT NOT NULL REFERENCES domain(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    content TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    size BIGINT NOT NULL,
    modified TEXT NOT NULL,
    UNIQUE(domain_id, path)
);
"#;

// The Reflection's files, the twin of Turso's v21: one row per allowlisted
// file under a domain's `reflections/assets/`, keyed by its path inside
// `reflections/`, beside `attachment` and never joined to it. `IF NOT
// EXISTS`, so a replay converges. The unique index serves every statement.
const SCHEMA_V21: &str = r#"
CREATE TABLE IF NOT EXISTS reflection_asset (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    domain_id BIGINT NOT NULL REFERENCES domain(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    mime TEXT NOT NULL,
    size BIGINT NOT NULL,
    modified TEXT NOT NULL,
    UNIQUE(domain_id, path)
);
"#;

// The Reflection's embedding chunks, the twin of Turso's v22: one or more per
// `##` section of a page under `reflections/`, beside the engram `chunk` table
// and never joined to it, so no engram reader can meet one. Keyed by
// `(domain_id, path, seq)` with no foreign key to `reflection`. The embedding
// starts at `vector(384)` with its own HNSW cosine index, and
// `ensure_embedding_width` resizes it on its own, as it does `chunk`'s. The
// page stamps are blanked so the next walk reads every page once and chunks
// it (R58). Every `CREATE` is `IF NOT EXISTS`, so a replay converges.
const SCHEMA_V22: &str = r#"
CREATE TABLE IF NOT EXISTS reflection_chunk (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    domain_id BIGINT NOT NULL REFERENCES domain(id),
    path TEXT NOT NULL,
    seq BIGINT NOT NULL DEFAULT 0,
    section_ord BIGINT NOT NULL DEFAULT 0,
    section TEXT,
    heading TEXT NOT NULL DEFAULT '',
    text TEXT NOT NULL DEFAULT '',
    text_hash TEXT NOT NULL DEFAULT '',
    model TEXT,
    dims BIGINT,
    embedding vector(384)
);
CREATE INDEX IF NOT EXISTS idx_reflection_chunk_page ON reflection_chunk(domain_id, path, seq);
CREATE INDEX IF NOT EXISTS idx_reflection_chunk_model ON reflection_chunk(model);
CREATE INDEX IF NOT EXISTS idx_reflection_chunk_embedding ON reflection_chunk USING hnsw (embedding vector_cosine_ops);
UPDATE reflection SET modified='';
"#;

// The twin of Turso's v23: one domain's reflection chunks of one model and
// width, the rows a reflection search reads, so the vector statement and the
// per-domain coverage seek one domain instead of filtering every domain's
// chunks of the model row by row. The model index serves no statement any
// more, so it goes, and a fresh install and an upgrade end with the same
// indexes. Both statements are guarded, so a replay converges.
const SCHEMA_V23: &str = r#"
CREATE INDEX IF NOT EXISTS idx_reflection_chunk_domain_model ON reflection_chunk(domain_id, model, dims);
DROP INDEX IF EXISTS idx_reflection_chunk_model;
"#;

// The twin of Turso's v24: the Reflection gate's probe (R82) seeks a domain's
// base engram rows under `reflections/` in any ASCII letter case instead of
// walking them. The expression is the probe's own, byte for byte
// (`ENGRAM_ROWS_UNDER_REFLECTIONS_SQL`): `COLLATE "C"` makes `lower` fold
// ASCII only, as `is_under_reflections` does, whatever the database's
// collation, and the planner matches an expression index only to the same
// expression. The expression leads, as on Turso, so no other statement seeks a
// prefix of this index. Guarded, so a replay converges.
const SCHEMA_V24: &str = r#"
CREATE INDEX IF NOT EXISTS idx_engram_reflection_head ON engram((lower(substr(path, 1, 12) COLLATE "C")), domain_id, actor);
"#;

// The host move of a file domain on a shared database (Task 50): which
// instance last took the domain's host lock, kept on the domain row because
// a release deletes the lock row and a take-over overwrites it, and the
// mark an instance sets when it takes a domain over from another (or an
// unknown) holder. While the mark is set, a complete walk keeps the rows it
// does not see and counts them; `host_move` is the mark and those counts as
// JSON, NULL when no move is unresolved. Nullable, no default, no backfill:
// every domain row that predates this migration reads "no last host" and
// "no move", and converging on a retry as every migration in this dialect
// does.
const SCHEMA_V25: &str = r#"
ALTER TABLE domain ADD COLUMN IF NOT EXISTS last_host_id TEXT;
ALTER TABLE domain ADD COLUMN IF NOT EXISTS last_host_label TEXT;
ALTER TABLE domain ADD COLUMN IF NOT EXISTS host_move TEXT;
"#;

// The display text of a `[[target|text]]` reference, beside `to_raw`, so the
// sweep can quote a repair with the bracket text exactly as the file holds
// it. NULL for a reference without one. Nullable, no default, no backfill:
// the parse generation moved in the same release, so every engram is parsed
// again and its rows are written with the column filled.
const SCHEMA_V26: &str = r#"
ALTER TABLE relation ADD COLUMN IF NOT EXISTS to_alias TEXT;
ALTER TABLE link ADD COLUMN IF NOT EXISTS to_alias TEXT;
"#;

// The automation loops (reflect and evolve run on their own): one lease per
// domain and loop, so only one runner works on a loop at a time, and the
// newest runs of each loop. `unshared_at_start`, `due_at_start` and
// `left_items` are JSON text. Times are TEXT ISO strings, compared lexically.
// Neither table cascades from `domain`: `wipe()` and the empty-row drop clear
// them by hand, as they do `domain_lock`. Guarded, so a replay changes nothing.
const SCHEMA_V27: &str = r#"
CREATE TABLE IF NOT EXISTS automation_lease (
    domain_id BIGINT NOT NULL REFERENCES domain(id),
    loop_kind TEXT NOT NULL,
    instance_id TEXT NOT NULL,
    account TEXT,
    runner TEXT NOT NULL,
    token TEXT NOT NULL,
    taken_at TEXT NOT NULL,
    renewed_at TEXT NOT NULL,
    unshared_at_start TEXT NOT NULL,
    due_at_start TEXT NOT NULL,
    PRIMARY KEY(domain_id, loop_kind)
);

CREATE TABLE IF NOT EXISTS automation_run (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    domain_id BIGINT NOT NULL REFERENCES domain(id),
    loop_kind TEXT NOT NULL,
    started_at TEXT NOT NULL,
    ended_at TEXT NOT NULL,
    runner TEXT NOT NULL,
    account TEXT,
    outcome TEXT NOT NULL,
    done BIGINT NOT NULL,
    "left" BIGINT NOT NULL,
    judgment_waiting BIGINT NOT NULL,
    summary TEXT NOT NULL,
    pr_url TEXT,
    left_items TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_automation_run_loop ON automation_run(domain_id, loop_kind, id);
"#;

// What a run shared and wrote, kept with its lease: the pull request it
// shared its changes in (null until it shares), and the paths its account
// wrote over MCP while it held the lease, as JSON text. Both go with the
// lease into the run record. Guarded, so a replay changes nothing.
const SCHEMA_V28: &str = r#"
ALTER TABLE automation_lease ADD COLUMN IF NOT EXISTS pr_url TEXT;
ALTER TABLE automation_lease ADD COLUMN IF NOT EXISTS written TEXT NOT NULL DEFAULT '[]';
"#;

// What a person confirmed about a Reflection page: that a section may carry
// text from a domain fewer people may read than the page's own. One row per
// page, its records as JSON text the engine reads (who confirmed, when, for
// which source domains and which readers). Kept here and not in the page, so
// a confirmation can never arrive in a file edit, a pull or a page save, and
// the page's readers never see who else reads it. Does not cascade from
// `domain`: `wipe()` and the empty-row drop clear it by hand. Guarded, so a replay changes nothing.
const SCHEMA_V29: &str = r#"
CREATE TABLE IF NOT EXISTS reflection_disclosure (
    domain_id BIGINT NOT NULL REFERENCES domain(id),
    path TEXT NOT NULL,
    records TEXT NOT NULL,
    PRIMARY KEY(domain_id, path)
);
"#;

// The target of a `[[target#heading]]` reference as 0.30.0 read it, the `#`
// and all, beside the split `to_target`, so an engram whose own title holds a
// `#` (`C# Basics`) is still found by its whole title before the text after
// the `#` is read as a heading. NULL when nothing was split off. Nullable, no
// default, no backfill: the parse generation moved in the same release, so
// every engram is parsed again and its rows are written with the column
// filled. The partial `lower(to_whole)` indexes carry the unbind a base write
// runs when a title that such a reference names whole appears
// (`unbind_shadowed_by_title_sql`).
const SCHEMA_V30: &str = r#"
ALTER TABLE relation ADD COLUMN IF NOT EXISTS to_whole TEXT;
ALTER TABLE link ADD COLUMN IF NOT EXISTS to_whole TEXT;
CREATE INDEX IF NOT EXISTS idx_relation_to_whole ON relation(lower(to_whole)) WHERE to_whole IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_link_to_whole ON link(lower(to_whole)) WHERE to_whole IS NOT NULL;
"#;

// The diagnostic row an active instance writes about itself: advisory locks
// carry no metadata. One row, `id = 1`. It is never part of `WIPE_TABLES`: a
// wipe empties the index, not who owns the database.
const SCHEMA_V31: &str = r#"
CREATE TABLE IF NOT EXISTS instance_owner (
    id SMALLINT PRIMARY KEY CHECK (id = 1),
    instance_id TEXT NOT NULL,
    label TEXT NOT NULL,
    command TEXT,
    pid BIGINT NOT NULL,
    backend_pid BIGINT NOT NULL,
    version TEXT NOT NULL,
    since TIMESTAMPTZ NOT NULL,
    released_at TIMESTAMPTZ
);
"#;

// The instance's configuration document: the settings and the domain
// registry, written only by the active owner over its side channel. One row,
// `id = 1`. Like `instance_owner` it is never part of `WIPE_TABLES`: a wipe
// empties the index, not the instance's configuration.
const SCHEMA_V32: &str = r#"
CREATE TABLE IF NOT EXISTS instance_config (
    id SMALLINT PRIMARY KEY CHECK (id = 1),
    body JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    updated_by TEXT NOT NULL
);
"#;

// The instance's sealed secrets: GitHub tokens, a saved GitHub App and the
// connected servers' sign-ins, one row each by keychain account name, sealed
// under the key from `CRYSTALLINE_SECRET_KEY` (`key_id` names that key).
// Written only by the active owner over its side channel. An instance table:
// a wipe empties the index, not the instance's secrets.
const SCHEMA_V33: &str = r#"
CREATE TABLE IF NOT EXISTS instance_secret (
    name TEXT PRIMARY KEY COLLATE "C",
    sealed BYTEA NOT NULL,
    key_id TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL
);
"#;

// When each Reflection page was last reconciled, what that did (`updated` or
// `unchanged`), the hash of its pact chain and page settings it saw and the
// version of the queue item it settled. One row per page, kept here and not
// in the file, so an hourly check that changes nothing makes no file change
// and no backup commit. A page with no row reads as reconciled at its row's
// modified time. Goes with the page row (`delete_reflection`) and does not
// cascade from `domain`: `wipe()` and the empty-row drop clear it by hand.
// Guarded, so a replay changes nothing.
const SCHEMA_V34: &str = r#"
CREATE TABLE IF NOT EXISTS reflection_reconcile (
    domain_id BIGINT NOT NULL REFERENCES domain(id),
    path TEXT NOT NULL,
    last_reconciled TEXT NOT NULL,
    outcome TEXT NOT NULL,
    pact_hash TEXT NOT NULL,
    version TEXT NOT NULL,
    PRIMARY KEY(domain_id, path)
);
"#;

// The engrams of a page's own domain that a page with a freshness (or an
// owned page) cited and then dropped, with each engram's checksum when the
// page cited it: such an engram stays covered for the reflect queue until
// its checksum moves (rule A). Written beside the page row by the one
// writer of page rows, so engine writes and the sync both keep it. Goes with
// the page row (`delete_reflection`), moves with the page and does not
// cascade from `domain`: `wipe()` and the empty-row drop clear it by hand.
// Guarded, so a replay changes nothing.
const SCHEMA_V35: &str = r#"
CREATE TABLE IF NOT EXISTS reflection_covered (
    domain_id BIGINT NOT NULL REFERENCES domain(id),
    path TEXT NOT NULL,
    permalink TEXT NOT NULL,
    checksum TEXT NOT NULL,
    PRIMARY KEY(domain_id, path, permalink)
);
"#;

// The due items a run started with, kept with the run as JSON text (the
// lease's `due_at_start`), so the status can tell that the two newest runs
// failed on the same items. A row written before this reads an empty list.
// Guarded, so a replay changes nothing.
const SCHEMA_V36: &str = r#"
ALTER TABLE automation_run ADD COLUMN IF NOT EXISTS due_at_start TEXT NOT NULL DEFAULT '[]';
"#;

// Why a failed run failed (`deterministic` or `transient`), as its recorder
// judged it; the hold after failed runs reads it instead of the summary
// text. A failed row from before it is filled in from its summary: one that
// starts with the marker the recorder wrote then
// (`NO_SUMMARY_AFTER_WRITES`) was deterministic, any other was transient.
// Guarded, so a replay changes nothing.
const SCHEMA_V37: &str = r#"
ALTER TABLE automation_run ADD COLUMN IF NOT EXISTS failure_kind TEXT;
UPDATE automation_run SET failure_kind = CASE
    WHEN substr(summary, 1, 50) = 'The agent wrote and ended without a summary block.'
    THEN 'deterministic' ELSE 'transient' END
WHERE outcome = 'failed' AND failure_kind IS NULL;
"#;

// The unreflected folders of a Reflection an agent dismissed: the folder's
// engrams need no page, so the reflect queue leaves out its item while the
// folder's set of engrams is the one dismissed (`version`). One row per
// folder, the empty name for the domain's root. Kept in the index only, an
// optimization and not knowledge: a wipe loses it and the item comes back
// once. Does not cascade from `domain`: `wipe()` and the empty-row drop clear
// it by hand. Guarded, so a replay changes nothing.
const SCHEMA_V38: &str = r#"
CREATE TABLE IF NOT EXISTS reflection_dismissal (
    domain_id BIGINT NOT NULL REFERENCES domain(id),
    folder TEXT NOT NULL,
    version TEXT NOT NULL,
    dismissed_by TEXT NOT NULL,
    dismissed_at TEXT NOT NULL,
    PRIMARY KEY(domain_id, folder)
);
"#;

// The search column of the text search: each engram's title, description
// and body, each lowered by itself with `lower()` exactly as the old
// per-column predicates lowered them, joined by U+001F (the unit separator,
// `chr(31)`). The lexical scan tests one `ec.search LIKE` per word instead
// of three `lower(...) LIKE` across two tables, so the trigram index the
// start adds over it (`ensure_search_index`) can serve the scan, and a
// search with no index still reads one precomputed column instead of
// lowering every body. A word never holds the separator (the scan sends a
// word that does down the old three-column form), so no word matches
// across two fields, and a word matches the column exactly when it matches
// one of the three fields.
//
// Kept current by triggers, so every write path is covered without the
// store naming the column: a body written or rewritten computes its row's
// column from the engram row (`BEFORE INSERT OR UPDATE OF content`), and a
// title or description that changes recomputes it (`AFTER UPDATE OF title,
// description`, only when one of them really changed: the upsert names both
// on every write). Every engram also gets its body row when it is inserted
// (an empty one, which the store's own body write then fills), and the fill
// below adds the missing ones, so an engram whose body was never written is
// still found by its title or description through an inner match on the
// column. Every reader already reads a missing body as an empty one
// (`COALESCE(ec.content, '')`), so the empty row changes nothing it sees.
//
// The functions run with their own schema as the search path, named at
// migration time (`current_schema()`, where the tables were created), so
// they always find the `engram` and `engram_content` beside them, whatever
// path the writing session has: `FROM CURRENT` would keep the text
// `"$user", public`, which another role's session reads as another schema. Guarded and replaceable, so a replay
// converges. pg_trgm is not named here: a step is one transaction and
// runs once, and the index has to appear on a later start too, once the
// extension is granted.
const SCHEMA_V39: &str = r#"
ALTER TABLE engram_content ADD COLUMN IF NOT EXISTS search TEXT NOT NULL DEFAULT '';

UPDATE engram_content ec
SET search = lower(e.title) || chr(31) || lower(coalesce(e.description, '')) || chr(31)
    || lower(ec.content)
FROM engram e
WHERE e.id = ec.engram_id;

CREATE OR REPLACE FUNCTION engram_content_search() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    NEW.search := coalesce(
        (SELECT lower(e.title) || chr(31) || lower(coalesce(e.description, '')) || chr(31)
         FROM engram e WHERE e.id = NEW.engram_id),
        chr(31) || chr(31)
    ) || lower(NEW.content);
    RETURN NEW;
END
$$;

CREATE OR REPLACE FUNCTION engram_search_follow() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        INSERT INTO engram_content (engram_id, content) VALUES (NEW.id, '')
        ON CONFLICT (engram_id) DO NOTHING;
    ELSE
        UPDATE engram_content
        SET search = lower(NEW.title) || chr(31) || lower(coalesce(NEW.description, ''))
            || chr(31) || lower(content)
        WHERE engram_id = NEW.id;
    END IF;
    RETURN NULL;
END
$$;

DO $$
BEGIN
    EXECUTE format('ALTER FUNCTION engram_content_search() SET search_path = %I', current_schema());
    EXECUTE format('ALTER FUNCTION engram_search_follow() SET search_path = %I', current_schema());
END
$$;

DROP TRIGGER IF EXISTS engram_content_search ON engram_content;
CREATE TRIGGER engram_content_search
BEFORE INSERT OR UPDATE OF content ON engram_content
FOR EACH ROW EXECUTE FUNCTION engram_content_search();

DROP TRIGGER IF EXISTS engram_content_row ON engram;
CREATE TRIGGER engram_content_row
AFTER INSERT ON engram
FOR EACH ROW EXECUTE FUNCTION engram_search_follow();

DROP TRIGGER IF EXISTS engram_search_follow ON engram;
CREATE TRIGGER engram_search_follow
AFTER UPDATE OF title, description ON engram
FOR EACH ROW
WHEN (OLD.title IS DISTINCT FROM NEW.title OR OLD.description IS DISTINCT FROM NEW.description)
EXECUTE FUNCTION engram_search_follow();

INSERT INTO engram_content (engram_id, content)
SELECT e.id, '' FROM engram e
WHERE NOT EXISTS (SELECT 1 FROM engram_content ec WHERE ec.engram_id = e.id)
ON CONFLICT (engram_id) DO NOTHING;
"#;

// What a run used, one entry per model, as JSON text: tokens, cost and how
// the cost is paid. The model ids in it are cleaned before they get here. A
// run that reported none, and every row from before this, holds NULL.
// Guarded, so a replay changes nothing.
const SCHEMA_V40: &str = r#"
ALTER TABLE automation_run ADD COLUMN IF NOT EXISTS model_usage TEXT;
"#;

const SCHEMA_V8: &str = r#"
CREATE TABLE attachment (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    domain_id BIGINT NOT NULL REFERENCES domain(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    mime TEXT NOT NULL,
    size BIGINT NOT NULL,
    modified TEXT NOT NULL,
    UNIQUE(domain_id, path)
);
CREATE INDEX idx_attachment_domain ON attachment(domain_id);

CREATE TABLE attachment_blob (
    attachment_id BIGINT PRIMARY KEY REFERENCES attachment(id) ON DELETE CASCADE,
    content BYTEA NOT NULL
);
"#;

/// The tables cleared by `wipe()`, child rows first so the enforced foreign
/// keys are satisfied at every step. `tag_alias`, `attachment`, `domain_lock`
/// and `domain_spelling` all reference `domain(id)`, so they are cleared before
/// `domain`; `attachment_blob` references `attachment`, so it goes before it,
/// and `engram_content` references `engram`, so it goes before that.
/// `contradiction` and `contradiction_pair` reference `engram` and `domain`,
/// so they go first. `observation_vector` references nothing and leads the
/// list. `engram_meta_value` references `engram`, so it goes before it.
/// `reflection` and `reflection_asset` reference `domain(id)` too, and so does
/// `reflection_chunk`, which goes before `reflection`. `automation_lease` and
/// `automation_run` reference `domain(id)` as well, and so do
/// `reflection_disclosure`, `reflection_reconcile`, `reflection_covered` and
/// `reflection_dismissal`.
pub const WIPE_TABLES: &[&str] = &[
    "observation_vector",
    "contradiction",
    "contradiction_pair",
    "observation_tag",
    "engram_tag",
    "engram_meta_value",
    "chunk",
    "observation",
    "relation",
    "link",
    "tag",
    "engram_content",
    "engram",
    "tag_alias",
    "attachment_blob",
    "attachment",
    "reflection_chunk",
    "reflection",
    "reflection_asset",
    "domain_lock",
    "automation_lease",
    "automation_run",
    "reflection_disclosure",
    "reflection_reconcile",
    "reflection_covered",
    "reflection_dismissal",
    "domain_spelling",
    "domain",
];

/// Tables that belong to the instance, not to the index: a wipe must leave
/// them alone, so none of them may appear in `WIPE_TABLES`.
pub const INSTANCE_TABLES: &[&str] = &["instance_owner", "instance_config", "instance_secret"];

/// The session-level advisory lock every migration run holds, so instances
/// that start at the same moment take turns: without it two of them on an
/// empty database both read version 0 and race on `CREATE EXTENSION vector`,
/// on v1's tables and on the stamps. Advisory locks belong to the database,
/// so this one key also serializes runs into different schemas of one
/// database, which is what the database-wide extension needs. A schema that
/// is already up to date does not take it (see [`apply_locked_set`]).
pub(crate) const MIGRATION_LOCK: i64 = 7301551;

/// What a locked migration run left behind.
pub struct LockedRun {
    /// The schema version after the run, or why it failed.
    pub version: Result<i64>,
    /// The session may still hold `MIGRATION_LOCK`: taking it failed, or
    /// releasing it failed or found nothing held. The caller must close the
    /// session instead of giving it back to a pool, as `release_work_claim`
    /// does for a work claim.
    pub tainted: bool,
}

/// Take [`MIGRATION_LOCK`] on `conn`, create `schema` when one is given,
/// apply every pending migration, and release the lock on the same session,
/// whether the steps succeeded or not. Lock, schema and unlock are separate
/// statements: one multi-statement query is a single transaction, and the
/// unlock would run before the work it guards is committed.
///
/// A failed release turns a successful run into an error, so a caller never
/// mistakes a session that may still hold the lock for a clean one.
pub(crate) async fn apply_locked(conn: &mut PgConnection, schema: Option<&str>) -> LockedRun {
    apply_locked_set(conn, schema, &INDEX_SET).await
}

/// `apply_locked` for any [`MigrationSet`]: the same lock, schema creation
/// and release, over the set's own ledger.
///
/// A ledger that already holds the set's last step is answered without the
/// lock (`already_current`): there is nothing to run, and the one key is
/// shared by every schema of the database, so a start of an up-to-date
/// schema would otherwise queue behind every other schema's migration run.
pub async fn apply_locked_set(
    conn: &mut PgConnection,
    schema: Option<&str>,
    set: &MigrationSet,
) -> LockedRun {
    if let Some(version) = already_current(conn, schema, set).await {
        return LockedRun {
            version: Ok(version),
            tainted: false,
        };
    }
    let lock = sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(MIGRATION_LOCK)
        .execute(&mut *conn);
    if let Err(e) = warn_if_slow(lock, LOCK_WAIT_WARN, || {
        tracing::warn!(
            waited = ?LOCK_WAIT_WARN,
            "still waiting for the migration lock: another instance is migrating this database"
        );
    })
    .await
    {
        return LockedRun {
            version: Err(IndexError::Migration(format!(
                "could not take the migration lock: {e}"
            ))),
            tainted: true,
        };
    }
    let version = match schema {
        Some(schema) => match sqlx::raw_sql(AssertSqlSafe(format!(
            "CREATE SCHEMA IF NOT EXISTS {}",
            super::quote_ident(schema)
        )))
        .execute(&mut *conn)
        .await
        {
            Ok(_) => apply_unlocked(conn, set).await,
            Err(e) => Err(IndexError::Migration(e.to_string())),
        },
        None => apply_unlocked(conn, set).await,
    };
    let released = sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock($1)")
        .bind(MIGRATION_LOCK)
        .fetch_one(&mut *conn)
        .await;
    match released {
        Ok(true) => LockedRun {
            version,
            tainted: false,
        },
        Ok(false) => LockedRun {
            version: version.and(Err(IndexError::Migration(
                "the migration lock was not held at its release".into(),
            ))),
            tainted: true,
        },
        Err(e) => LockedRun {
            version: version.and(Err(IndexError::Migration(format!(
                "could not release the migration lock: {e}"
            )))),
            tainted: true,
        },
    }
}

/// The trigram index over `engram_content.search` (v39), which serves the
/// lexical candidate scan's `ec.search LIKE` words.
pub const SEARCH_INDEX: &str = "idx_engram_content_search_trgm";

/// The extension the trigram index needs.
pub const SEARCH_EXTENSION: &str = "pg_trgm";

/// What the open-time check of the trigram index (`ensure_search_index`)
/// found or did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchIndex {
    /// The index was there already.
    Present,
    /// This start built it.
    Built,
    /// It is missing and could not be built; the text search runs without
    /// it (correct, slower). The cause, as Postgres gave it.
    Missing(String),
}

/// Build [`SEARCH_INDEX`] when it is missing, at every open of the index
/// schema, right after the migrations; never an error.
///
/// Not a migration step, for two reasons. A step is one transaction that runs
/// once: a refused `CREATE EXTENSION` would roll the whole step back and fail
/// the open, and once the step is stamped no later start would come back to
/// build the index after the extension was granted. So the column and its
/// triggers are v39, and the index is this: one catalog read on every start
/// (no lock when the index is there), and on a start that finds it missing,
/// under [`MIGRATION_LOCK`], `CREATE EXTENSION IF NOT EXISTS pg_trgm` (in
/// `public`, as `vector` is) as a statement of its own, then the index.
///
/// The extension is trusted, so a role with CREATE on the database may
/// create it; a role without that privilege, or a server without the
/// extension, gets one WARN per start that names it, the cause and the fix,
/// and the text search runs on the column without the index.
///
/// A plain `CREATE INDEX`, not `CONCURRENTLY`: it is atomic (an interrupted
/// concurrent build leaves an INVALID index behind that `IF NOT EXISTS`
/// would then skip for good), it runs once, at the start that first finds
/// the extension, before this instance serves anything, and it holds back
/// only writes to `engram_content` for its length (about 10 s for 20,000
/// engrams with 90 MB of text). An invalid index someone else left is
/// dropped and built again.
///
/// The operator class is named in the schema the extension really lives in,
/// which is not `public` when someone installed it elsewhere before.
///
/// Returns what it found and whether the session may still hold the lock
/// (the caller then closes it rather than pooling it).
pub(crate) async fn ensure_search_index(
    conn: &mut PgConnection,
    extension: &str,
) -> (SearchIndex, bool) {
    if let Ok(Some(true)) = search_index_valid(conn).await {
        return (SearchIndex::Present, false);
    }
    if let Err(e) = sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(MIGRATION_LOCK)
        .execute(&mut *conn)
        .await
    {
        let outcome = SearchIndex::Missing(format!("could not take the migration lock: {e}"));
        warn_search_index(&outcome, extension);
        return (outcome, true);
    }
    let outcome = build_search_index(conn, extension).await;
    let released = sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock($1)")
        .bind(MIGRATION_LOCK)
        .fetch_one(&mut *conn)
        .await;
    warn_search_index(&outcome, extension);
    (outcome, !matches!(released, Ok(true)))
}

/// The one line a start without the index writes.
fn warn_search_index(outcome: &SearchIndex, extension: &str) {
    if let SearchIndex::Missing(cause) = outcome {
        tracing::warn!(
            extension,
            cause = %cause,
            "the text search runs without its trigram index, so it is slower: the index could \
             not be built (see the cause). When the cause is the {extension} extension, run \
             `CREATE EXTENSION {extension};` in this database as its owner (or a role with CREATE \
             on it), then restart Crystalline"
        );
    }
}

/// Whether [`SEARCH_INDEX`] exists on this schema's `engram_content`, and
/// whether it is valid; `None` when there is none.
async fn search_index_valid(conn: &mut PgConnection) -> Result<Option<bool>> {
    sqlx::query_scalar::<_, bool>(
        "SELECT i.indisvalid FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid \
         WHERE i.indrelid = 'engram_content'::regclass AND c.relname = $1",
    )
    .bind(SEARCH_INDEX)
    .fetch_optional(&mut *conn)
    .await
    .map_err(IndexError::from)
}

/// The locked part of [`ensure_search_index`].
async fn build_search_index(conn: &mut PgConnection, extension: &str) -> SearchIndex {
    match search_index_valid(conn).await {
        Ok(Some(true)) => return SearchIndex::Present,
        Ok(Some(false)) => {
            if let Err(e) = sqlx::raw_sql(AssertSqlSafe(format!("DROP INDEX {SEARCH_INDEX}")))
                .execute(&mut *conn)
                .await
            {
                return SearchIndex::Missing(format!("could not drop the invalid index: {e}"));
            }
        }
        Ok(None) => {}
        Err(e) => return SearchIndex::Missing(e.to_string()),
    }
    if let Err(e) = sqlx::raw_sql(AssertSqlSafe(format!(
        "CREATE EXTENSION IF NOT EXISTS {} WITH SCHEMA public",
        super::quote_ident(extension)
    )))
    .execute(&mut *conn)
    .await
    {
        return SearchIndex::Missing(e.to_string());
    }
    let home: Option<String> = match sqlx::query_scalar(
        "SELECT n.nspname::text FROM pg_extension x JOIN pg_namespace n ON n.oid = x.extnamespace \
         WHERE x.extname = $1",
    )
    .bind(extension)
    .fetch_optional(&mut *conn)
    .await
    {
        Ok(home) => home,
        Err(e) => return SearchIndex::Missing(e.to_string()),
    };
    let Some(home) = home else {
        return SearchIndex::Missing(format!("the {extension} extension is not installed"));
    };
    let started = std::time::Instant::now();
    match sqlx::raw_sql(AssertSqlSafe(format!(
        "CREATE INDEX IF NOT EXISTS {SEARCH_INDEX} ON engram_content \
         USING gin (search {}.gin_trgm_ops)",
        super::quote_ident(&home)
    )))
    .execute(&mut *conn)
    .await
    {
        Ok(_) => {
            tracing::info!(
                index = SEARCH_INDEX,
                elapsed = ?started.elapsed(),
                "built the trigram index of the text search"
            );
            SearchIndex::Built
        }
        Err(e) => SearchIndex::Missing(e.to_string()),
    }
}

/// How long a start waits for [`MIGRATION_LOCK`] before it says so.
const LOCK_WAIT_WARN: std::time::Duration = std::time::Duration::from_secs(10);

/// Await `work`; when it has not finished after `after`, call `slow` once
/// and keep waiting.
async fn warn_if_slow<F: std::future::Future>(
    work: F,
    after: std::time::Duration,
    slow: impl FnOnce(),
) -> F::Output {
    tokio::pin!(work);
    tokio::select! {
        done = &mut work => done,
        _ = tokio::time::sleep(after) => {
            slow();
            work.await
        }
    }
}

/// Ensure the migration ledger exists, then apply every migration above the
/// recorded version. Returns the resulting schema version. The caller holds
/// [`MIGRATION_LOCK`].
async fn apply_unlocked(conn: &mut PgConnection, set: &MigrationSet) -> Result<i64> {
    let ledger = set.ledger;
    sqlx::raw_sql(AssertSqlSafe(format!(
        "CREATE TABLE IF NOT EXISTS {ledger} (version BIGINT PRIMARY KEY, applied_at TEXT NOT NULL)"
    )))
    .execute(&mut *conn)
    .await
    .map_err(|e| IndexError::Migration(e.to_string()))?;

    let current = current_version(conn, ledger).await?;
    // The Turso twin of this guard: a schema raised past every migration this
    // binary ships is a newer Crystalline's work, not damage, and there is no
    // migration list here that could replay backwards to what this binary
    // expects. Checked before the loop touches anything.
    let known = set.steps.last().map(|m| m.version).unwrap_or(0);
    if current > known {
        return Err(IndexError::SchemaTooNew {
            found: current,
            known,
        });
    }
    let started = std::time::Instant::now();
    for m in set.steps {
        if m.version <= current {
            continue;
        }
        // The DDL, its backfill and the stamp are one transaction, as on
        // Turso: a step that fails anywhere rolls back whole (dropping `tx`
        // without a commit rolls it back), the fill is never seen half done
        // by another connection, and its inserts share one commit instead of
        // one each. No step uses a statement Postgres refuses inside a
        // transaction (`CREATE INDEX CONCURRENTLY`, `VACUUM`), and a new one
        // must not. The steps stay written to replay cleanly all the same,
        // because a database another binary migrated may hold a step without
        // its stamp.
        let mut tx = sqlx::Connection::begin(&mut *conn)
            .await
            .map_err(|e| IndexError::Migration(e.to_string()))?;
        sqlx::raw_sql(m.sql)
            .execute(&mut *tx)
            .await
            .map_err(|e| IndexError::Migration(format!("v{} ({}): {e}", m.version, m.label)))?;
        if set.index_backfill {
            backfill(&mut tx, m.version)
                .await
                .map_err(|e| IndexError::Migration(format!("v{} ({}): {e}", m.version, m.label)))?;
        }
        let now = time::now().rfc3339();
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {ledger} (version, applied_at) VALUES ($1, $2)"
        )))
        .bind(m.version)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .map_err(|e| IndexError::Migration(e.to_string()))?;
        tx.commit()
            .await
            .map_err(|e| IndexError::Migration(e.to_string()))?;
    }
    let version = current_version(conn, ledger).await?;
    if version != current {
        tracing::info!(
            backend = "postgres",
            ledger,
            from = current,
            to = version,
            elapsed = ?started.elapsed(),
            "schema migrated"
        );
    }
    Ok(version)
}

/// The set's last version when `set`'s ledger already holds it, read
/// without [`MIGRATION_LOCK`]; `None` sends the caller down the locked path
/// (no such step list, no ledger yet, a version below or above the last
/// step, or a failed read). Every step commits with its stamp, so a ledger
/// at the last version means every step is done. With a `schema` the ledger
/// is named in it: on a schema that does not exist yet the search path
/// would otherwise find another schema's ledger (`public`'s, say) and skip a
/// migration that was never run.
async fn already_current(
    conn: &mut PgConnection,
    schema: Option<&str>,
    set: &MigrationSet,
) -> Option<i64> {
    let known = set.steps.last()?.version;
    let ledger = match schema {
        Some(schema) => format!("{}.{}", super::quote_ident(schema), set.ledger),
        None => set.ledger.to_string(),
    };
    let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
        .bind(&ledger)
        .fetch_one(&mut *conn)
        .await
        .ok()?;
    if !exists {
        return None;
    }
    let found = current_version(conn, &ledger).await.ok()?;
    (found == known).then_some(known)
}

async fn current_version(conn: &mut PgConnection, ledger: &str) -> Result<i64> {
    let row: (i64,) = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT COALESCE(MAX(version), 0) FROM {ledger}"
    )))
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| IndexError::Migration(e.to_string()))?;
    Ok(row.0)
}

/// The Turso `backfill` twin: the data step a migration runs after its DDL
/// and before its stamp, for rows only Rust can derive.
async fn backfill(conn: &mut PgConnection, version: i64) -> Result<()> {
    match version {
        18 => backfill_meta_values(conn).await,
        _ => Ok(()),
    }
}

/// Fill `engram_meta_value` from every engram row's stored `metadata`, every
/// actor's rows included. `metadata::text` reads the JSONB back as JSON, so
/// it parses with the same function the writer's rows come from. The table is
/// cleared first, so a replay converges. The rows are read a page of
/// [`super::BACKFILL_PAGE`] engrams at a time in id order, so memory stays
/// bounded on a large index, and each page's rows go in as multi-row inserts
/// across its engrams.
async fn backfill_meta_values(conn: &mut PgConnection) -> Result<()> {
    sqlx::raw_sql("DELETE FROM engram_meta_value")
        .execute(&mut *conn)
        .await
        .map_err(IndexError::from)?;
    let mut after = i64::MIN;
    loop {
        let page: Vec<(i64, String)> = sqlx::query_as(
            "SELECT id, metadata::text FROM engram WHERE id > $1 ORDER BY id LIMIT $2",
        )
        .bind(after)
        .bind(super::BACKFILL_PAGE)
        .fetch_all(&mut *conn)
        .await
        .map_err(IndexError::from)?;
        let Some(&(last, _)) = page.last() else {
            break;
        };
        after = last;
        let mut rows = Vec::new();
        for (id, text) in &page {
            let Ok(metadata) = serde_json::from_str::<serde_json::Value>(text) else {
                continue;
            };
            for (key, value) in crate::store::meta_value_rows(&metadata) {
                rows.push((*id, key, value));
            }
        }
        super::insert_meta_rows(&mut *conn, &rows).await?;
        if (page.len() as i64) < super::BACKFILL_PAGE {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Connection;

    /// A wait for the migration lock that passes its bound says so once and
    /// keeps waiting; a short one says nothing.
    #[tokio::test(start_paused = true)]
    async fn a_long_wait_for_the_migration_lock_is_said_once() {
        let said = std::sync::atomic::AtomicUsize::new(0);
        let note = || {
            said.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        };
        let quick = async {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            7
        };
        assert_eq!(warn_if_slow(quick, LOCK_WAIT_WARN, note).await, 7);
        assert_eq!(said.load(std::sync::atomic::Ordering::SeqCst), 0);
        let slow = async {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            9
        };
        assert_eq!(warn_if_slow(slow, LOCK_WAIT_WARN, note).await, 9);
        assert_eq!(said.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(LOCK_WAIT_WARN, std::time::Duration::from_secs(10));
    }

    /// Every pending migration under [`MIGRATION_LOCK`], as a store open runs
    /// them, on a connection the test holds.
    async fn apply(conn: &mut PgConnection) -> Result<i64> {
        apply_locked(conn, None).await.version
    }

    /// A clean schema for one test, with the search path set to it.
    ///
    /// The first migration runs `CREATE EXTENSION IF NOT EXISTS vector`, and
    /// two sessions that run it at the same moment on a database that does not
    /// have the extension yet make one of them fail with a duplicate key on
    /// `pg_extension_name_index`. `apply_locked` guards it with [`MIGRATION_LOCK`],
    /// but most tests here run the migration SQL directly, so the extension is
    /// created here first, under the same lock (on purpose: both guard the one
    /// database-wide extension), committed before the lock is released. The
    /// migration's own statement is then a no-op. The lock is never held
    /// while this session waits for anything else, so sharing the key cannot
    /// deadlock.
    async fn fresh_schema(conn: &mut sqlx::PgConnection, schema: &str) {
        // One statement each: a multi-statement query is a single
        // transaction, and the lock would be released before the extension
        // row is committed.
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(MIGRATION_LOCK)
            .execute(&mut *conn)
            .await
            .unwrap();
        sqlx::raw_sql("CREATE EXTENSION IF NOT EXISTS vector WITH SCHEMA public")
            .execute(&mut *conn)
            .await
            .unwrap();
        let released: bool = sqlx::query_scalar("SELECT pg_advisory_unlock($1)")
            .bind(MIGRATION_LOCK)
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        assert!(released, "the extension lock was held until here");
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema}; SET search_path TO {schema}, public"
        )))
        .execute(&mut *conn)
        .await
        .unwrap();
    }

    /// v16 against an index the old resolve pass wrote, the Turso v17 twin's
    /// fixture row for row: a prefix that spelled no domain had bound the bare
    /// target at home. The migration unbinds exactly those rows (and a row
    /// bound to the whole text in another domain), keeps a row bound to the
    /// whole bracket text at home, a row whose prefix names a domain and a bare
    /// row, the resolve pass that follows binds the way the current rule does,
    /// and a replay changes nothing.
    ///
    /// Gated on `CRYSTALLINE_TEST_POSTGRES_URL` like the v11 test beside it,
    /// and talking to sqlx directly for the same reason.
    #[tokio::test]
    async fn v16_unbinds_what_an_unknown_prefix_bound_at_home() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let schema = format!("mig16_{}", std::process::id());
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut conn, &schema).await;

        let (before, v16) = (&MIGRATIONS[..15], &MIGRATIONS[15]);
        assert_eq!(v16.version, 16, "the sixteenth migration is v16");
        for m in before {
            sqlx::raw_sql(m.sql).execute(&mut conn).await.unwrap();
        }
        sqlx::raw_sql(
            "INSERT INTO domain(id, name, path) OVERRIDING SYSTEM VALUE \
                 VALUES (1,'home','/tmp/h'), (2,'eng','/tmp/e'); \
             INSERT INTO domain_spelling(spelling, domain_id) VALUES ('home',1), ('eng',2) \
                 ON CONFLICT DO NOTHING; \
             INSERT INTO engram(id, domain_id, path, permalink, title) OVERRIDING SYSTEM VALUE \
                 VALUES (1,1,'foo.md','foo','Foo'), \
                        (2,1,'typo-foo.md','typo-foo','typo:Foo'), \
                        (3,1,'src.md','src','Src'), \
                        (4,2,'runbook.md','runbook','Runbook'), \
                        (5,1,'runbook.md','runbook','Runbook'), \
                        (6,2,'typo-foo.md','typo-foo','typo:Foo'); \
             INSERT INTO link(id, engram_id, domain_id, line, to_target, to_domain, to_raw, to_id) \
                 OVERRIDING SYSTEM VALUE \
                 VALUES (1,3,1,1,'Foo','typo','typo:Foo',1), \
                        (2,3,1,2,'Foo','typo','typo:Foo',2), \
                        (3,3,1,3,'Runbook','eng','eng:Runbook',4), \
                        (4,3,1,4,'Foo',NULL,'Foo',1), \
                        (5,3,1,5,'Runbook','ops',NULL,5), \
                        (6,3,1,7,'Foo','typo','typo:Foo',6); \
             INSERT INTO relation(id, engram_id, domain_id, line, rel_type, to_target, to_domain, to_raw, to_id) \
                 OVERRIDING SYSTEM VALUE \
                 VALUES (1,3,1,6,'relates_to','Runbook','ops','ops:Runbook',5);",
        )
        .execute(&mut conn)
        .await
        .unwrap();

        sqlx::raw_sql(v16.sql).execute(&mut conn).await.unwrap();
        async fn bound(conn: &mut PgConnection, table: &str, id: i64) -> i64 {
            let row: (i64,) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT COALESCE(to_id, 0) FROM {table} WHERE id={id}"
            )))
            .fetch_one(&mut *conn)
            .await
            .unwrap();
            row.0
        }
        assert_eq!(
            bound(&mut conn, "link", 1).await,
            0,
            "the bare target at home is unbound"
        );
        assert_eq!(
            bound(&mut conn, "link", 2).await,
            2,
            "the whole text at home stays bound"
        );
        assert_eq!(
            bound(&mut conn, "link", 3).await,
            4,
            "a known prefix keeps its binding"
        );
        assert_eq!(
            bound(&mut conn, "link", 4).await,
            1,
            "a bare reference keeps its binding"
        );
        assert_eq!(
            bound(&mut conn, "link", 5).await,
            0,
            "a row with no raw text is unbound"
        );
        assert_eq!(
            bound(&mut conn, "link", 6).await,
            0,
            "the whole text matched in another domain is not the whole text at home"
        );
        assert_eq!(
            bound(&mut conn, "relation", 1).await,
            0,
            "relations are unbound too"
        );

        // Today's resolve pass names `to_whole`, which v30 adds: give this
        // v16 schema that column so the pass runs as it does after an upgrade.
        sqlx::raw_sql(SCHEMA_V30).execute(&mut conn).await.unwrap();
        for table in ["relation", "link"] {
            sqlx::raw_sql(sqlx::AssertSqlSafe(crate::store::resolve_pending_sql(
                table,
                "1",
                crate::postgres::REFERENCE_BASE_SCREEN,
            )))
            .execute(&mut conn)
            .await
            .unwrap();
        }
        assert_eq!(
            bound(&mut conn, "link", 1).await,
            2,
            "rebound to the whole text at home"
        );
        assert_eq!(bound(&mut conn, "link", 5).await, 0);
        assert_eq!(bound(&mut conn, "link", 6).await, 2);
        assert_eq!(bound(&mut conn, "relation", 1).await, 0);

        sqlx::raw_sql(v16.sql).execute(&mut conn).await.unwrap();
        assert_eq!(
            bound(&mut conn, "link", 1).await,
            2,
            "a replay changes nothing"
        );
        assert_eq!(bound(&mut conn, "link", 3).await, 4);

        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
            .execute(&mut conn)
            .await
            .unwrap();
    }

    /// The v11 column against a database written before it, which is the case
    /// an upgrade actually meets: a schema raised to v10, domain rows already
    /// in it, then v11 applied over the top.
    ///
    /// Runs only when `CRYSTALLINE_TEST_POSTGRES_URL` is set, the same gate the
    /// parity suite uses; without it there is no server to migrate and the test
    /// is a silent no-op rather than a failure. It talks to sqlx directly
    /// rather than through `PostgresStore`, because opening a store applies
    /// every migration at once and there would be no pre-existing database
    /// left to migrate.
    #[tokio::test]
    async fn v11_leaves_a_domain_row_written_before_it_unmarked() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let schema = format!("mig_{}", std::process::id());
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut conn, &schema).await;

        // A database at v10: everything up to but not including the marker.
        for m in &MIGRATIONS[..10] {
            sqlx::raw_sql(m.sql).execute(&mut conn).await.unwrap();
        }
        assert_eq!(MIGRATIONS[10].version, 11, "the eleventh migration is v11");
        sqlx::raw_sql(
            "INSERT INTO domain(name, path) VALUES ('old','/tmp/old'),('busy','/tmp/busy')",
        )
        .execute(&mut conn)
        .await
        .unwrap();

        sqlx::raw_sql(MIGRATIONS[10].sql)
            .execute(&mut conn)
            .await
            .unwrap();

        let unmarked: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM domain WHERE rebuild_started IS NULL")
                .fetch_one(&mut conn)
                .await
                .unwrap();
        assert_eq!(
            unmarked.0, 2,
            "no backfill: both pre-existing rows read NULL, meaning no rebuild in flight"
        );

        sqlx::raw_sql("UPDATE domain SET rebuild_started='2026-09-14T00:00:00Z' WHERE name='busy'")
            .execute(&mut conn)
            .await
            .unwrap();
        let marked: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM domain WHERE rebuild_started IS NOT NULL")
                .fetch_one(&mut conn)
                .await
                .unwrap();
        assert_eq!(
            marked.0, 1,
            "the stamped row carries a value and the row beside it still does not"
        );

        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
            .execute(&mut conn)
            .await
            .unwrap();
    }

    /// The v13 column against a database written before it, carrying a marker
    /// an older binary stamped: the instant survives and the kind reads NULL,
    /// which is the shape a reader has to tolerate - it says a rebuild did not
    /// finish and claims nothing about what the rows hold.
    ///
    /// Runs only when `CRYSTALLINE_TEST_POSTGRES_URL` is set, the same gate the
    /// parity suite uses.
    #[tokio::test]
    async fn v13_leaves_a_marker_written_before_it_without_a_kind() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let schema = format!("mig13_{}", std::process::id());
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut conn, &schema).await;

        // A database at v12: everything up to but not including the kind.
        for m in &MIGRATIONS[..12] {
            sqlx::raw_sql(m.sql).execute(&mut conn).await.unwrap();
        }
        assert_eq!(
            MIGRATIONS[12].version, 13,
            "the thirteenth migration is v13"
        );
        sqlx::raw_sql(
            "INSERT INTO domain(name, path, rebuild_started) \
             VALUES ('old','/tmp/old',NULL),('busy','/tmp/busy','2026-09-14T00:00:00Z')",
        )
        .execute(&mut conn)
        .await
        .unwrap();

        sqlx::raw_sql(MIGRATIONS[12].sql)
            .execute(&mut conn)
            .await
            .unwrap();

        let kindless: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM domain WHERE rebuild_kind IS NULL")
                .fetch_one(&mut conn)
                .await
                .unwrap();
        assert_eq!(
            kindless.0, 2,
            "no backfill: the standing marker keeps its instant and has no kind"
        );
        let marked: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM domain WHERE rebuild_started IS NOT NULL")
                .fetch_one(&mut conn)
                .await
                .unwrap();
        assert_eq!(marked.0, 1, "and the marker itself survived the migration");

        sqlx::raw_sql(
            "UPDATE domain SET rebuild_started='2026-09-17T00:00:00Z', rebuild_kind='wipe' WHERE name='old'",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        let wiped: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM domain WHERE rebuild_kind='wipe'")
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(wiped.0, 1, "a new stamp carries the verb that is running");

        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
            .execute(&mut conn)
            .await
            .unwrap();
    }

    /// The v12 widening of `engram`, over a database that already carries both
    /// of the `domain` columns added since - the shape an upgrade actually
    /// meets. Postgres alters in place rather than rebuilding, so what has to
    /// be proven here is different from Turso's swap: that the table-level
    /// `UNIQUE(domain_id, permalink)` is really gone and the two actor-aware
    /// unique indexes really took over, since a dropped constraint that was
    /// never dropped would refuse a second actor's draft at the first write.
    ///
    /// Runs only when `CRYSTALLINE_TEST_POSTGRES_URL` is set, the same gate the
    /// parity suite uses.
    #[tokio::test]
    async fn v12_widens_engram_over_a_database_carrying_the_domain_columns() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let schema = format!("mig12_{}", std::process::id());
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut conn, &schema).await;

        // A database at v11: everything up to but not including the widening.
        for m in &MIGRATIONS[..11] {
            sqlx::raw_sql(m.sql).execute(&mut conn).await.unwrap();
        }
        assert_eq!(MIGRATIONS[11].version, 12, "the twelfth migration is v12");
        sqlx::raw_sql(
            "INSERT INTO domain(name, path, last_registered) VALUES ('d','/tmp/d','2026-09-14T00:00:00Z'); \
             INSERT INTO engram(domain_id, path, permalink, title, sha256) \
             SELECT id, 'a.md', 'a', 'A', 'ff' FROM domain WHERE name='d'",
        )
        .execute(&mut conn)
        .await
        .unwrap();

        sqlx::raw_sql(MIGRATIONS[11].sql)
            .execute(&mut conn)
            .await
            .unwrap();
        // And again, because the version stamp is a statement of its own: a
        // crash between the DDL and the stamp replays this migration on the
        // next start, and it has to converge rather than wedge on a duplicate
        // column.
        sqlx::raw_sql(MIGRATIONS[11].sql)
            .execute(&mut conn)
            .await
            .expect("v12 applies twice");

        let base: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM engram WHERE path='a.md' AND sha256='ff' AND actor='' AND NOT tombstone",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap();
        assert_eq!(
            base.0, 1,
            "the row carried over whole, as a base row, with no resync"
        );

        sqlx::raw_sql(
            "INSERT INTO engram(domain_id, path, permalink, actor) \
             SELECT id, 'a.md', 'a', 'alice' FROM domain WHERE name='d'",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        let both: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM engram WHERE path='a.md'")
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(
            both.0, 2,
            "a draft sits beside the base row at the same path and the same permalink"
        );

        let dup = sqlx::raw_sql(
            "INSERT INTO engram(domain_id, path, permalink, actor) \
             SELECT id, 'a.md', 'a2', 'alice' FROM domain WHERE name='d'",
        )
        .execute(&mut conn)
        .await;
        assert!(
            dup.is_err(),
            "but one actor still gets only one row at a path"
        );

        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
            .execute(&mut conn)
            .await
            .unwrap();
    }

    /// The v14 move of the body out of `engram`, over a database carrying a
    /// draft beside its base row - the Turso v15 migration's twin.
    ///
    /// Every body comes through at the id it was written under, base and draft
    /// alike, there is one `engram_content` row per engram, and the column the
    /// body used to sit in is gone. The migration is applied twice, because the
    /// version stamp is a statement of its own and a crash between the two
    /// replays it: it has to converge rather than wedge on a table that is
    /// already there or a column that is already dropped.
    ///
    /// Runs only when `CRYSTALLINE_TEST_POSTGRES_URL` is set, the same gate the
    /// parity suite uses.
    #[tokio::test]
    async fn v14_moves_every_body_into_its_own_table() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let schema = format!("mig14_{}", std::process::id());
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut conn, &schema).await;

        // A database at v13: everything up to but not including the move.
        for m in &MIGRATIONS[..13] {
            sqlx::raw_sql(m.sql).execute(&mut conn).await.unwrap();
        }
        assert_eq!(
            MIGRATIONS[13].version, 14,
            "the fourteenth migration is v14"
        );
        // Bodies of several sizes, the largest past the TOAST threshold, and a
        // draft beside the base row at the same path.
        let big = "x".repeat(200_000);
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "INSERT INTO domain(name, path) VALUES ('d','/tmp/d'); \
             INSERT INTO engram(domain_id, path, permalink, content, actor) \
             SELECT id, 'a.md', 'a', 'short body', '' FROM domain WHERE name='d'; \
             INSERT INTO engram(domain_id, path, permalink, content, actor) \
             SELECT id, 'b.md', 'b', '{big}', '' FROM domain WHERE name='d'; \
             INSERT INTO engram(domain_id, path, permalink, content, actor) \
             SELECT id, 'a.md', 'a', 'alice''s draft', 'alice' FROM domain WHERE name='d'"
        )))
        .execute(&mut conn)
        .await
        .unwrap();

        sqlx::raw_sql(MIGRATIONS[13].sql)
            .execute(&mut conn)
            .await
            .unwrap();
        sqlx::raw_sql(MIGRATIONS[13].sql)
            .execute(&mut conn)
            .await
            .expect("v14 applies twice");

        let paired: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM engram e JOIN engram_content ec ON ec.engram_id=e.id",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap();
        let rows: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM engram")
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(
            paired.0, rows.0,
            "one body row per engram row after the move"
        );

        let base: (String,) = sqlx::query_as(
            "SELECT ec.content FROM engram e JOIN engram_content ec ON ec.engram_id=e.id \
             WHERE e.path='a.md' AND e.actor=''",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap();
        assert_eq!(base.0, "short body", "the base body came through whole");
        let draft: (String,) = sqlx::query_as(
            "SELECT ec.content FROM engram e JOIN engram_content ec ON ec.engram_id=e.id \
             WHERE e.path='a.md' AND e.actor='alice'",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap();
        assert_eq!(
            draft.0, "alice's draft",
            "and the draft's is its own, at its own id"
        );
        let long: (i64,) = sqlx::query_as(
            "SELECT length(ec.content)::bigint FROM engram e JOIN engram_content ec \
             ON ec.engram_id=e.id WHERE e.path='b.md'",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap();
        assert_eq!(
            long.0,
            big.len() as i64,
            "a body past the TOAST threshold too"
        );

        let gone = sqlx::query_as::<_, (String,)>("SELECT content FROM engram LIMIT 1")
            .fetch_optional(&mut conn)
            .await;
        assert!(
            gone.is_err(),
            "the column the body used to sit in is gone: {gone:?}"
        );

        assert!(
            WIPE_TABLES.contains(&"engram_content"),
            "a wipe that leaves the bodies behind fails on the foreign key"
        );

        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
            .execute(&mut conn)
            .await
            .unwrap();
    }

    /// v39 over rows written at v38, the step every existing install runs
    /// once: an engram with a body row, one without (the fill adds an empty
    /// one) and a draft beside the base row get the search column
    /// `lower(title) U+001F lower(coalesce(description, '')) U+001F
    /// lower(body)`, and a replay converges.
    ///
    /// Runs only when `CRYSTALLINE_TEST_POSTGRES_URL` is set.
    #[tokio::test]
    async fn v39_fills_the_search_column_over_rows_written_at_v38() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let schema = format!("mig39_{}", std::process::id());
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut conn, &schema).await;

        // A database at v38: everything up to but not including the column.
        let v39 = MIGRATIONS
            .iter()
            .position(|m| m.version == 39)
            .expect("there is a v39");
        assert_eq!(v39, 38, "the steps before v39 are v1 to v38");
        for m in &MIGRATIONS[..v39] {
            sqlx::raw_sql(m.sql).execute(&mut conn).await.unwrap();
        }
        // The engram rows go in with the triggers of v39 not there yet, as
        // a v38 install wrote them.
        sqlx::raw_sql(
            "INSERT INTO domain(name, path) VALUES ('d','/tmp/d'); \
             INSERT INTO engram(domain_id, path, permalink, title, description, actor) \
             SELECT id, 'a.md', 'a', 'Night Deploys', 'When The Harbour Is Quiet', '' \
             FROM domain WHERE name='d'; \
             INSERT INTO engram(domain_id, path, permalink, title, description, actor) \
             SELECT id, 'a.md', 'a', 'Night Deploys', NULL, 'alice' FROM domain WHERE name='d'; \
             INSERT INTO engram(domain_id, path, permalink, title, description, actor) \
             SELECT id, 'b.md', 'b', 'No Body Yet', 'Only A Title', '' FROM domain WHERE name='d'; \
             INSERT INTO engram_content(engram_id, content) \
             SELECT id, 'Deploys RUN at night.' FROM engram WHERE path='a.md' AND actor=''; \
             INSERT INTO engram_content(engram_id, content) \
             SELECT id, 'Alice''s DRAFT body.' FROM engram WHERE path='a.md' AND actor='alice'",
        )
        .execute(&mut conn)
        .await
        .unwrap();

        sqlx::raw_sql(MIGRATIONS[v39].sql)
            .execute(&mut conn)
            .await
            .unwrap();
        sqlx::raw_sql(MIGRATIONS[v39].sql)
            .execute(&mut conn)
            .await
            .expect("v39 applies twice");

        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT e.path, e.actor, ec.search, \
                    lower(e.title) || chr(31) || lower(coalesce(e.description, '')) || chr(31) \
                    || lower(ec.content) \
             FROM engram e JOIN engram_content ec ON ec.engram_id = e.id \
             ORDER BY e.path, e.actor",
        )
        .fetch_all(&mut conn)
        .await
        .unwrap();
        let sep = '\u{1f}';
        let want = [
            (
                "a.md",
                "",
                format!("night deploys{sep}when the harbour is quiet{sep}deploys run at night."),
            ),
            (
                "a.md",
                "alice",
                format!("night deploys{sep}{sep}alice's draft body."),
            ),
            ("b.md", "", format!("no body yet{sep}only a title{sep}")),
        ];
        assert_eq!(
            rows.len(),
            want.len(),
            "every engram has its body row: {rows:?}"
        );
        for ((path, actor, search, formula), (want_path, want_actor, want_search)) in
            rows.iter().zip(want.iter())
        {
            assert_eq!((path.as_str(), actor.as_str()), (*want_path, *want_actor));
            assert_eq!(search, want_search, "{path} {actor}");
            assert_eq!(search, formula, "{path} {actor}");
        }

        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
            .execute(&mut conn)
            .await
            .unwrap();
    }

    /// v15 against domains written before it: every existing domain row is
    /// backfilled as its own spelling, and a second application is a no-op
    /// rather than a failure, since the ledger stamp is a separate statement
    /// here and a crash between the two replays the step.
    ///
    /// Runs only when `CRYSTALLINE_TEST_POSTGRES_URL` is set.
    #[tokio::test]
    async fn v15_backfills_every_domain_as_its_own_spelling() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let schema = format!("mig15_{}", std::process::id());
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut conn, &schema).await;

        for m in &MIGRATIONS[..14] {
            sqlx::raw_sql(m.sql).execute(&mut conn).await.unwrap();
        }
        assert_eq!(MIGRATIONS[14].version, 15, "the fifteenth migration is v15");
        sqlx::raw_sql(
            "INSERT INTO domain(name, path) VALUES ('eng','/tmp/eng'),('ops','/tmp/ops')",
        )
        .execute(&mut conn)
        .await
        .unwrap();

        sqlx::raw_sql(MIGRATIONS[14].sql)
            .execute(&mut conn)
            .await
            .unwrap();
        sqlx::raw_sql(MIGRATIONS[14].sql)
            .execute(&mut conn)
            .await
            .expect("v15 applies twice");

        let own: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM domain_spelling s JOIN domain d \
             ON d.id=s.domain_id AND d.name=s.spelling",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap();
        assert_eq!(
            own.0, 2,
            "both domain rows are backfilled as their own spelling"
        );
        let all: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM domain_spelling")
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(all.0, 2, "and nothing else, even after the replay");

        let at = |t: &str| WIPE_TABLES.iter().position(|w| *w == t);
        assert!(
            at("domain_spelling").is_some() && at("domain_spelling") < at("domain"),
            "the spellings are wiped before the domains they point at, or the foreign key refuses"
        );

        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
            .execute(&mut conn)
            .await
            .unwrap();
    }

    /// The Turso twin's Postgres counterpart: a database stamped one version
    /// above the newest migration this binary knows must refuse rather than
    /// silently report back as current. Runs `apply_locked` itself (not raw SQL
    /// for the buildup), since it is the entry point the guard has to protect and
    /// the one every backend caller actually goes through.
    ///
    /// Runs only when `CRYSTALLINE_TEST_POSTGRES_URL` is set, the same gate
    /// every other test in this module uses.
    #[tokio::test]
    async fn a_schema_stamped_above_the_newest_known_migration_is_refused() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let schema = format!("mig_toonew_{}", std::process::id());
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut conn, &schema).await;

        apply(&mut conn).await.unwrap();
        let known = MIGRATIONS.last().unwrap().version;

        sqlx::query("INSERT INTO schema_migration (version, applied_at) VALUES ($1, $2)")
            .bind(known + 1)
            .bind(time::now().rfc3339())
            .execute(&mut conn)
            .await
            .unwrap();

        let err = apply(&mut conn)
            .await
            .expect_err("a schema newer than this binary knows is refused, not applied over");
        match err {
            IndexError::SchemaTooNew { found, known: k } => {
                assert_eq!(found, known + 1, "the recorded version is reported back");
                assert_eq!(k, known, "alongside the newest version this binary ships");
            }
            other => panic!("expected SchemaTooNew, got: {other}"),
        }
        assert!(
            !err.is_locked_by_another_process(),
            "a version mismatch is not a held file, so the owner's startup retry must not \
             wait it out: {err}"
        );
        assert!(
            !holds_migration_lock(&mut conn).await,
            "a refused run still releases the migration lock"
        );

        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
            .execute(&mut conn)
            .await
            .unwrap();
    }

    /// Whether this session holds [`MIGRATION_LOCK`]. A bigint advisory key
    /// shows in `pg_locks` as its high half in `classid`, its low half in
    /// `objid` and `objsubid` 1.
    async fn holds_migration_lock(conn: &mut PgConnection) -> bool {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' \
             AND pid = pg_backend_pid() AND granted \
             AND classid::bigint = ($1 >> 32) AND objid::bigint = ($1 & 4294967295) \
             AND objsubid = 1)",
        )
        .bind(MIGRATION_LOCK)
        .fetch_one(&mut *conn)
        .await
        .unwrap()
    }

    /// A step that fails inside its transaction leaves the migration lock
    /// released all the same: the step rolls back, `apply` answers the
    /// error, and the session no longer holds the lock, so an instance whose
    /// migration failed does not keep every other instance from starting.
    /// The ledger here claims every step but v30 and v31 while no table exists,
    /// so v30's index has nothing to go on.
    #[tokio::test]
    async fn a_failed_step_still_releases_the_migration_lock() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let schema = format!("mig_failstep_{}", std::process::id());
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut conn, &schema).await;
        sqlx::raw_sql(
            "CREATE TABLE schema_migration (version BIGINT PRIMARY KEY, applied_at TEXT NOT NULL)",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        // v31 and v32 only create tables, so the last step that cannot run
        // over an empty schema is v30, with its column and indexes.
        let last = 30;
        sqlx::query("INSERT INTO schema_migration (version, applied_at) VALUES ($1, $2)")
            .bind(last - 1)
            .bind(time::now().rfc3339())
            .execute(&mut conn)
            .await
            .unwrap();

        let err = apply(&mut conn)
            .await
            .expect_err("the last step has no table to index");
        assert!(
            err.to_string().contains(&format!("v{last}")),
            "the failed step is named: {err}"
        );
        assert!(
            !holds_migration_lock(&mut conn).await,
            "a failed step still releases the migration lock"
        );
        let (stamp,): (i64,) = sqlx::query_as("SELECT MAX(version) FROM schema_migration")
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(stamp, last - 1, "the failed step is not stamped");

        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
            .execute(&mut conn)
            .await
            .unwrap();
    }

    /// The Turso v18 upgrade test's twin: a schema at v16 with a domain row
    /// in it, built and stamped migration by migration as `apply` would have,
    /// then opened by the store (which runs v17) and synced once.
    #[tokio::test]
    async fn a_schema_from_before_v17_reparses_on_its_first_sync() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("d");
        let schema = format!("mig_reparse_{}", std::process::id());
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut conn, &schema).await;
        sqlx::raw_sql(
            "CREATE TABLE IF NOT EXISTS schema_migration (version BIGINT PRIMARY KEY, applied_at TEXT NOT NULL)",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        assert_eq!(
            MIGRATIONS[16].version, 17,
            "the seventeenth migration is v17"
        );
        for m in &MIGRATIONS[..16] {
            sqlx::raw_sql(m.sql).execute(&mut conn).await.unwrap();
            sqlx::query("INSERT INTO schema_migration (version, applied_at) VALUES ($1, $2)")
                .bind(m.version)
                .bind(time::now().rfc3339())
                .execute(&mut conn)
                .await
                .unwrap();
        }
        sqlx::query("INSERT INTO domain(name, path, kind) VALUES ('d', $1, 'file')")
            .bind(root.to_string_lossy().into_owned())
            .execute(&mut conn)
            .await
            .unwrap();
        drop(conn);

        let store = crate::PostgresStore::open_in_schema(&url, &schema)
            .await
            .unwrap();
        crate::sync::upgrade_fixture::first_sync_after_the_upgrade_reparses(&store, &root).await;
        store.drop_schema().await.unwrap();
    }

    /// A schema stamped at v17 holding one domain and one engram row per
    /// `(permalink, actor, metadata)`, at `<permalink>.md`; answers each
    /// row's id.
    async fn a_v17_schema_with(
        url: &str,
        schema: &str,
        engrams: &[(&str, &str, &serde_json::Value)],
    ) -> Vec<i64> {
        let mut conn = sqlx::PgConnection::connect(url).await.unwrap();
        fresh_schema(&mut conn, schema).await;
        sqlx::raw_sql(
            "CREATE TABLE IF NOT EXISTS schema_migration (version BIGINT PRIMARY KEY, applied_at TEXT NOT NULL)",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        assert_eq!(
            MIGRATIONS[17].version, 18,
            "the eighteenth migration is v18"
        );
        for m in &MIGRATIONS[..17] {
            sqlx::raw_sql(m.sql).execute(&mut conn).await.unwrap();
            sqlx::query("INSERT INTO schema_migration (version, applied_at) VALUES ($1, $2)")
                .bind(m.version)
                .bind(time::now().rfc3339())
                .execute(&mut conn)
                .await
                .unwrap();
        }
        let (domain,): (i64,) = sqlx::query_as(
            "INSERT INTO domain(name, path, kind) VALUES ('d', '/tmp/d', 'file') RETURNING id",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap();
        let mut ids = Vec::new();
        for (permalink, actor, metadata) in engrams {
            let (id,): (i64,) = sqlx::query_as(
                "INSERT INTO engram(domain_id, path, permalink, metadata, actor) \
                 VALUES ($1, $2 || '.md', $2, $3::jsonb, $4) RETURNING id",
            )
            .bind(domain)
            .bind(*permalink)
            .bind(metadata.to_string())
            .bind(*actor)
            .fetch_one(&mut conn)
            .await
            .unwrap();
            ids.push(id);
        }
        ids
    }

    /// One engram's rows, as `(key, value)` in byte order.
    async fn meta_rows_of(store: &crate::PostgresStore, id: i64) -> Vec<(String, String)> {
        use crate::store::ReadStore;
        store
            .meta_values()
            .await
            .unwrap()
            .into_iter()
            .filter(|(e, _, _)| e.0 == id)
            .map(|(_, k, v)| (k, v))
            .collect()
    }

    /// The Turso v19 test's twin for v18, gated like the tests beside it.
    /// JSONB refuses metadata that does not parse at insert time, so that
    /// row has no twin here. The rows are compared in byte order
    /// (`COLLATE "C"`), the order `meta_value_rows` sorts in.
    ///
    /// The backfill reads `metadata::text` back from JSONB, whose numbers are
    /// `numeric`: the one place where the migration's text could differ from
    /// the writer's. `1e-7`, `2.0`, `1e20` (`1e+20`) and `u64::MAX` come back as the
    /// same text a fresh write gives. `-0.0` does not: `numeric` has no
    /// negative zero, so an upgraded index holds `0.0` where a fresh write
    /// holds `-0.0`. That is pinned below as a known, harmless difference.
    #[tokio::test]
    async fn v18_fills_engram_meta_value_from_the_stored_metadata() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let schema = format!("mig_meta_{}", std::process::id());
        let base = serde_json::json!({
            "sources": ["a \"q\" \\ b", "line\nbreak", "ünïcode", "a \"q\" \\ b"],
            "numbers": [-3, i64::MAX, 1.5, 1, "1", 1e-7, 2.0, 1e20, u64::MAX],
            "flags": [true, 1],
            "verified": [{"by": "jordi", "at": "2026-01-01T00:00:00Z"}],
            "kind": "anchor",
        });
        let draft = serde_json::json!({ "sources": ["draft-only"] });
        let zero = serde_json::json!({ "z": -0.0 });
        let ids = a_v17_schema_with(
            &url,
            &schema,
            &[
                ("p0", "", &base),
                ("p1", "alice", &draft),
                ("p2", "", &zero),
            ],
        )
        .await;

        let store = crate::PostgresStore::open_in_schema(&url, &schema)
            .await
            .unwrap();
        assert_eq!(
            meta_rows_of(&store, ids[0]).await,
            crate::store::meta_value_rows(&base),
            "the base row"
        );
        assert_eq!(
            meta_rows_of(&store, ids[1]).await,
            crate::store::meta_value_rows(&draft),
            "a draft gets its rows too"
        );
        let base_rows = meta_rows_of(&store, ids[0]).await;
        for value in ["1e-7", "2.0", "1e+20", "18446744073709551615"] {
            assert!(
                base_rows.contains(&("numbers".to_string(), value.to_string())),
                "numbers = {value} in {base_rows:?}"
            );
        }
        assert_eq!(
            crate::store::meta_value_rows(&zero),
            vec![("z".to_string(), "-0.0".to_string())],
            "a fresh write keeps the negative zero"
        );
        assert_eq!(
            meta_rows_of(&store, ids[2]).await,
            vec![("z".to_string(), "0.0".to_string())],
            "JSONB numeric has no negative zero, so the migration stores 0.0"
        );
        store.drop_schema().await.unwrap();
    }

    /// v19 over a v18 schema: the C-collated partial index the close-folder
    /// probe (`ReadStore::folder_holds_other`) seeks on is there after the store
    /// opens, it is the base rows' alone, a replay of the step is a no-op, and
    /// the probe's own statement reads the index rather than the whole domain.
    #[tokio::test]
    async fn v19_gives_the_folder_probe_a_c_collated_base_path_index() {
        use crate::store::ReadStore;
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let schema = format!("mig_pathc_{}", std::process::id());
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut conn, &schema).await;
        sqlx::raw_sql(
            "CREATE TABLE IF NOT EXISTS schema_migration (version BIGINT PRIMARY KEY, applied_at TEXT NOT NULL)",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        assert_eq!(
            MIGRATIONS[18].version, 19,
            "the nineteenth migration is v19"
        );
        for m in &MIGRATIONS[..18] {
            sqlx::raw_sql(m.sql).execute(&mut conn).await.unwrap();
            sqlx::query("INSERT INTO schema_migration (version, applied_at) VALUES ($1, $2)")
                .bind(m.version)
                .bind(time::now().rfc3339())
                .execute(&mut conn)
                .await
                .unwrap();
        }
        // A domain big enough that a scan of it would show: 4000 base rows
        // spread over 200 folders, and drafts beside them.
        sqlx::raw_sql(
            "INSERT INTO domain (id, name, path) OVERRIDING SYSTEM VALUE VALUES (1, 'd', NULL);
             INSERT INTO engram (domain_id, path, permalink, title, engram_type, status, metadata, actor)
             SELECT 1, 'f' || (g % 200) || '/e' || g || '.md', 'f' || (g % 200) || '/e' || g,
                    't', 'engram', 'stable', '{}', ''
             FROM generate_series(1, 4000) g;
             INSERT INTO engram (domain_id, path, permalink, title, engram_type, status, metadata, actor)
             SELECT 1, 'f' || (g % 200) || '/e' || g || '.md', 'f' || (g % 200) || '/e' || g,
                    't', 'engram', 'stable', '{}', 'alice'
             FROM generate_series(1, 400) g;",
        )
        .execute(&mut conn)
        .await
        .unwrap();

        let store = crate::PostgresStore::open_in_schema(&url, &schema)
            .await
            .unwrap();
        let (def,): (String,) = sqlx::query_as(
            "SELECT indexdef FROM pg_indexes WHERE schemaname = $1 AND indexname = 'idx_engram_base_path_c'",
        )
        .bind(&schema)
        .fetch_one(&mut conn)
        .await
        .unwrap();
        assert!(def.contains(r#"COLLATE "C""#), "{def}");
        assert!(def.contains("WHERE (actor = ''::text)"), "{def}");

        // A replay of the step changes nothing and does not fail.
        sqlx::raw_sql(MIGRATIONS[18].sql)
            .execute(&mut conn)
            .await
            .unwrap();

        sqlx::raw_sql("ANALYZE engram")
            .execute(&mut conn)
            .await
            .unwrap();
        let plan: Vec<(String,)> = sqlx::query_as(
            r#"EXPLAIN SELECT 1 FROM engram e WHERE e.domain_id=1 AND e.actor = ''
               AND e.path COLLATE "C" >= 'newf/' AND e.path COLLATE "C" < 'newf0'
               AND e.path <> 'newf/x.md'
               AND right(e.path, 9) <> '/index.md' AND right(e.path, 7) <> '/log.md'
               LIMIT 1"#,
        )
        .fetch_all(&mut conn)
        .await
        .unwrap();
        let plan: Vec<String> = plan.into_iter().map(|(line,)| line).collect();
        assert!(
            plan.iter()
                .any(|line| line.contains("idx_engram_base_path_c")),
            "the probe seeks on the index: {plan:#?}"
        );

        // The shipped statement, prepared with its parameters and forced onto
        // the generic plan a prepared statement settles on after its first
        // executions: that plan seeks the index too, whatever the folder.
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "SET plan_cache_mode = force_generic_plan; \
             PREPARE folder_probe(BIGINT, TEXT, TEXT, TEXT) AS {}",
            crate::postgres::FOLDER_HOLDS_OTHER_SQL
        )))
        .execute(&mut conn)
        .await
        .unwrap();
        let generic: Vec<(String,)> =
            sqlx::query_as("EXPLAIN EXECUTE folder_probe(1, 'newf/', 'newf0', 'newf/x.md')")
                .fetch_all(&mut conn)
                .await
                .unwrap();
        let generic: Vec<String> = generic.into_iter().map(|(line,)| line).collect();
        assert!(
            generic.iter().any(|line| line.contains("$2")),
            "the plan is the generic one, over the parameters: {generic:#?}"
        );
        assert!(
            generic
                .iter()
                .any(|line| line.contains("idx_engram_base_path_c")),
            "the generic plan seeks on the index: {generic:#?}"
        );
        sqlx::raw_sql("DEALLOCATE folder_probe; RESET plan_cache_mode")
            .execute(&mut conn)
            .await
            .unwrap();
        assert!(
            !store
                .folder_holds_other(crate::DomainId(1), "newf/", "newf/x.md")
                .await
                .unwrap()
        );
        assert!(
            store
                .folder_holds_other(crate::DomainId(1), "f7/", "f7/x.md")
                .await
                .unwrap()
        );
        store.drop_schema().await.unwrap();
    }

    /// v18 replayed: a database where an earlier attempt ran the DDL and the
    /// backfill but never stamped the step, and where a stray row sits in the
    /// table. The next open runs the step again, and the result is exactly
    /// the rows of the stored metadata, the stray row gone.
    #[tokio::test]
    async fn v18_replayed_over_a_filled_table_converges() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let schema = format!("mig_meta_replay_{}", std::process::id());
        let metadata = serde_json::json!({ "sources": ["a", "b"], "n": 7 });
        let ids = a_v17_schema_with(&url, &schema, &[("p0", "", &metadata)]).await;
        {
            let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "SET search_path TO {schema}, public"
            )))
            .execute(&mut conn)
            .await
            .unwrap();
            sqlx::raw_sql(MIGRATIONS[17].sql)
                .execute(&mut conn)
                .await
                .unwrap();
            backfill(&mut conn, 18).await.unwrap();
            sqlx::query(
                "INSERT INTO engram_meta_value(engram_id, key, value) VALUES ($1, 'stray', '\"x\"')",
            )
            .bind(ids[0])
            .execute(&mut conn)
            .await
            .unwrap();
            let (stamped,): (i64,) =
                sqlx::query_as("SELECT COALESCE(MAX(version), 0) FROM schema_migration")
                    .fetch_one(&mut conn)
                    .await
                    .unwrap();
            assert_eq!(stamped, 17, "the step ran but was never stamped");
        }

        let store = crate::PostgresStore::open_in_schema(&url, &schema)
            .await
            .unwrap();
        assert_eq!(
            meta_rows_of(&store, ids[0]).await,
            crate::store::meta_value_rows(&metadata),
            "the replay clears the table and fills it again"
        );
        store.drop_schema().await.unwrap();
    }

    /// The Turso `v19_backfill_cost_at_50k` twin: v18 over a schema of
    /// 50,000 engrams with five `sources` anchors each, timed from the open
    /// that runs the backfill. Ignored and gated like the tests beside it.
    #[tokio::test]
    #[ignore = "perf evidence: run by hand with --ignored --nocapture"]
    async fn v18_backfill_cost_at_50k() {
        use crate::store::ReadStore;
        const ENGRAMS: i64 = 50_000;
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let schema = format!("mig_meta_perf_{}", std::process::id());
        a_v17_schema_with(&url, &schema, &[]).await;
        {
            let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "SET search_path TO {schema}, public"
            )))
            .execute(&mut conn)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO engram(domain_id, path, permalink, metadata, actor) \
                 SELECT d.id, 'n' || i || '.md', 'note-' || i, \
                        jsonb_build_object('sources', jsonb_build_array( \
                            'notedown://jordi/n' || i || '/p0#b0', \
                            'notedown://jordi/n' || i || '/p0#b1', \
                            'notedown://jordi/n' || i || '/p0#b2', \
                            'notedown://jordi/n' || i || '/p0#b3', \
                            'notedown://jordi/shared/p' || (i % 1000) || '#b0')), '' \
                 FROM domain d, generate_series(0, $1 - 1) AS i",
            )
            .bind(ENGRAMS)
            .execute(&mut conn)
            .await
            .unwrap();
        }
        let started = std::time::Instant::now();
        let store = crate::PostgresStore::open_in_schema(&url, &schema)
            .await
            .unwrap();
        let ms = started.elapsed().as_millis();
        let rows = store.meta_values().await.unwrap().len();
        assert_eq!(rows, 5 * ENGRAMS as usize, "five rows an engram");
        eprintln!(
            "PERF v18 backfill 50k: open with the migration {ms} ms, {rows} rows, {:.1} us per engram",
            ms as f64 * 1000.0 / ENGRAMS as f64
        );
        store.drop_schema().await.unwrap();
    }

    /// v21, the Reflection's files: it follows the reflection index, its
    /// table takes a row once the store opens, a replay of the step converges
    /// (a database another binary migrated may hold a step without its
    /// stamp, as `apply_unlocked` notes), and the wipe clears the rows before the
    /// domains they point at.
    #[tokio::test]
    async fn v21_adds_the_reflection_asset_table_and_replays_cleanly() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let at_version = |v: i64| {
            MIGRATIONS
                .iter()
                .position(|m| m.version == v)
                .unwrap_or_else(|| panic!("no migration v{v}"))
        };
        let (v20, v21) = (at_version(20), at_version(21));
        assert_eq!(MIGRATIONS[v21].label, "reflection assets");
        assert_eq!(MIGRATIONS[v20].label, "reflection index");
        assert_eq!(v21, v20 + 1, "nothing between the two");

        let schema = format!("mig_refl_asset_{}", std::process::id());
        let store = crate::PostgresStore::open_in_schema(&url, &schema)
            .await
            .unwrap();
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "SET search_path TO {schema}, public"
        )))
        .execute(&mut conn)
        .await
        .unwrap();
        sqlx::raw_sql(MIGRATIONS[v21].sql)
            .execute(&mut conn)
            .await
            .unwrap();
        sqlx::raw_sql(
            "INSERT INTO domain (id, name, path) OVERRIDING SYSTEM VALUE VALUES (1, 'd', NULL);
             INSERT INTO reflection_asset (domain_id, path, sha256, mime, size, modified)
             VALUES (1, 'assets/a.png', 's', 'image/png', 1, 't');",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        let at = |t: &str| WIPE_TABLES.iter().position(|w| *w == t);
        assert!(
            at("reflection_asset").is_some() && at("reflection_asset") < at("domain"),
            "the file rows are wiped before the domains they point at, or the foreign key refuses"
        );
        drop(conn);
        store.drop_schema().await.unwrap();
    }

    /// v27, the automation lease and run record: it follows v26, a replay
    /// converges (every `CREATE` is `IF NOT EXISTS`), and the wipe clears both
    /// tables before the domains they point at, or the foreign key refuses.
    #[tokio::test]
    async fn v27_adds_the_automation_tables_and_replays_cleanly() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let at_version = |v: i64| {
            MIGRATIONS
                .iter()
                .position(|m| m.version == v)
                .unwrap_or_else(|| panic!("no migration v{v}"))
        };
        let (v26, v27) = (at_version(26), at_version(27));
        assert_eq!(MIGRATIONS[v27].label, "automation lease and runs");
        assert_eq!(v27, v26 + 1, "it follows v26");

        let schema = format!("mig_automation_{}", std::process::id());
        let store = crate::PostgresStore::open_in_schema(&url, &schema)
            .await
            .unwrap();
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "SET search_path TO {schema}, public"
        )))
        .execute(&mut conn)
        .await
        .unwrap();
        sqlx::raw_sql(MIGRATIONS[v27].sql)
            .execute(&mut conn)
            .await
            .expect("v27 applies twice");
        sqlx::raw_sql(
            "INSERT INTO domain (id, name, path) OVERRIDING SYSTEM VALUE VALUES (1, 'd', NULL);
             INSERT INTO automation_lease (domain_id, loop_kind, instance_id, runner, token,
               taken_at, renewed_at, unshared_at_start, due_at_start)
             VALUES (1, 'reflect', 'i', 'cli', 't', 'a', 'a', '[]', '[]');
             INSERT INTO automation_run (domain_id, loop_kind, started_at, ended_at, runner,
               outcome, done, \"left\", judgment_waiting, summary, left_items)
             VALUES (1, 'reflect', 'a', 'b', 'cli', 'done', 0, 0, 0, '', '[]');",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        let at = |t: &str| WIPE_TABLES.iter().position(|w| *w == t);
        assert!(
            at("automation_lease").is_some()
                && at("automation_run").is_some()
                && at("automation_lease") < at("domain")
                && at("automation_run") < at("domain"),
            "the lease and the runs are wiped before the domains they point at, or the foreign key refuses"
        );
        drop(conn);
        store.drop_schema().await.unwrap();
    }

    /// v28, the lease's pull request and written paths: it follows v27, a
    /// replay converges (both `ALTER`s are `IF NOT EXISTS`), and a lease row
    /// written without them reads a null url and an empty list.
    #[tokio::test]
    async fn v28_adds_the_lease_columns_and_replays_cleanly() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let at_version = |v: i64| {
            MIGRATIONS
                .iter()
                .position(|m| m.version == v)
                .unwrap_or_else(|| panic!("no migration v{v}"))
        };
        let (v27, v28) = (at_version(27), at_version(28));
        assert_eq!(
            MIGRATIONS[v28].label,
            "automation lease pull request and written paths"
        );
        assert_eq!(v28, v27 + 1, "it follows v27");

        let schema = format!("mig_lease_cols_{}", std::process::id());
        let store = crate::PostgresStore::open_in_schema(&url, &schema)
            .await
            .unwrap();
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "SET search_path TO {schema}, public"
        )))
        .execute(&mut conn)
        .await
        .unwrap();
        sqlx::raw_sql(MIGRATIONS[v28].sql)
            .execute(&mut conn)
            .await
            .expect("v28 applies twice");
        sqlx::raw_sql(
            "INSERT INTO domain (id, name, path) OVERRIDING SYSTEM VALUE VALUES (1, 'd', NULL);
             INSERT INTO automation_lease (domain_id, loop_kind, instance_id, runner, token,
               taken_at, renewed_at, unshared_at_start, due_at_start)
             VALUES (1, 'reflect', 'i', 'cli', 't', 'a', 'a', '[]', '[]');",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM automation_lease WHERE pr_url IS NULL AND written = '[]'",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap();
        assert_eq!(n, 1, "a null url and an empty list");
        drop(conn);
        store.drop_schema().await.unwrap();
    }

    /// v36, the due set a run started with: it follows v35, a replay
    /// converges (the `ALTER` is `IF NOT EXISTS`), and a run row written
    /// without it reads an empty list.
    #[tokio::test]
    async fn v36_adds_the_run_due_set_and_replays_cleanly() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let at_version = |v: i64| {
            MIGRATIONS
                .iter()
                .position(|m| m.version == v)
                .unwrap_or_else(|| panic!("no migration v{v}"))
        };
        let (v35, v36) = (at_version(35), at_version(36));
        assert_eq!(MIGRATIONS[v36].label, "automation run due set at start");
        assert_eq!(v36, v35 + 1, "it follows v35");

        let schema = format!("mig_run_due_{}", std::process::id());
        let store = crate::PostgresStore::open_in_schema(&url, &schema)
            .await
            .unwrap();
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "SET search_path TO {schema}, public"
        )))
        .execute(&mut conn)
        .await
        .unwrap();
        sqlx::raw_sql(MIGRATIONS[v36].sql)
            .execute(&mut conn)
            .await
            .expect("v36 applies twice");
        sqlx::raw_sql(
            "INSERT INTO domain (id, name, path) OVERRIDING SYSTEM VALUE VALUES (1, 'd', NULL);
             INSERT INTO automation_run (domain_id, loop_kind, started_at, ended_at, runner,
               outcome, done, \"left\", judgment_waiting, summary, left_items)
             VALUES (1, 'reflect', 'a', 'b', 'cli', 'done', 0, 0, 0, '', '[]');",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        let n: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM automation_run WHERE due_at_start = '[]'")
                .fetch_one(&mut conn)
                .await
                .unwrap();
        assert_eq!(n, 1, "an empty list");
        drop(conn);
        store.drop_schema().await.unwrap();
    }

    /// v37, the run failure kind: it follows v36, a replay converges, and a
    /// failed row from before it gets its kind from its summary marker.
    #[tokio::test]
    async fn v37_adds_the_run_failure_kind_and_reads_old_rows_by_their_marker() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let at_version = |v: i64| {
            MIGRATIONS
                .iter()
                .position(|m| m.version == v)
                .unwrap_or_else(|| panic!("no migration v{v}"))
        };
        let (v36, v37) = (at_version(36), at_version(37));
        assert_eq!(MIGRATIONS[v37].label, "automation run failure kind");
        assert_eq!(v37, v36 + 1, "it follows v36");
        assert!(
            MIGRATIONS[v37]
                .sql
                .contains(crystalline_core::automation::NO_SUMMARY_AFTER_WRITES),
            "the backfill reads the marker the recorder wrote"
        );

        let schema = format!("mig_run_kind_{}", std::process::id());
        let store = crate::PostgresStore::open_in_schema(&url, &schema)
            .await
            .unwrap();
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "SET search_path TO {schema}, public"
        )))
        .execute(&mut conn)
        .await
        .unwrap();
        sqlx::raw_sql(
            "INSERT INTO domain (id, name, path) OVERRIDING SYSTEM VALUE VALUES (1, 'd', NULL);
             INSERT INTO automation_run (domain_id, loop_kind, started_at, ended_at, runner,
               outcome, done, \"left\", judgment_waiting, summary, left_items)
             VALUES (1, 'reflect', 'a', 'b', 'cli', 'failed', 0, 0, 0,
               'The agent wrote and ended without a summary block.', '[]'),
               (1, 'reflect', 'a', 'b', 'cli', 'failed', 0, 0, 0, 'exit 1', '[]');",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        sqlx::raw_sql(MIGRATIONS[v37].sql)
            .execute(&mut conn)
            .await
            .expect("v37 applies twice");
        let kinds: Vec<Option<String>> =
            sqlx::query_scalar("SELECT failure_kind FROM automation_run ORDER BY id")
                .fetch_all(&mut conn)
                .await
                .unwrap();
        assert_eq!(
            kinds,
            [
                Some("deterministic".to_string()),
                Some("transient".to_string())
            ]
        );
        drop(conn);
        store.drop_schema().await.unwrap();
    }

    /// v40 adds what a run used, the Turso v36 twin: a schema written at v39
    /// opens, migrates and reads its old runs with none, a new run beside
    /// them keeps its list, a cell that does not read costs no run and a
    /// replay converges.
    ///
    /// Runs only when `CRYSTALLINE_TEST_POSTGRES_URL` is set.
    #[tokio::test]
    async fn the_run_usage_migration_is_v40_and_an_old_run_reads_none() {
        use crate::store::{DomainId, ReadStore};
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let v40 = MIGRATIONS
            .iter()
            .position(|m| m.version == 40)
            .expect("there is a v40");
        assert_eq!(MIGRATIONS[v40].label, "run usage");
        assert_eq!(MIGRATIONS[v40 - 1].version, 39, "it follows v39");
        let schema = format!("mig_run_usage_{}", std::process::id());
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut conn, &schema).await;
        let v39_binary = MigrationSet {
            ledger: "schema_migration",
            steps: &MIGRATIONS[..v40],
            index_backfill: true,
        };
        apply_locked_set(&mut conn, None, &v39_binary)
            .await
            .version
            .unwrap();
        sqlx::raw_sql(
            "INSERT INTO domain (id, name, path) OVERRIDING SYSTEM VALUE VALUES (1, 'd', NULL);
             INSERT INTO automation_run (domain_id, loop_kind, started_at, ended_at, runner,
               outcome, done, \"left\", judgment_waiting, summary, left_items)
             VALUES (1, 'reflect', 'a', 'b', 'cli', 'done', 3, 0, 0, 'old', '[]');",
        )
        .execute(&mut conn)
        .await
        .unwrap();

        let store = crate::PostgresStore::open_in_schema(&url, &schema)
            .await
            .unwrap();
        assert_eq!(store.store_info().await.unwrap().schema_version, 40);
        let runs = store
            .automation_runs(DomainId(1), "reflect", 50)
            .await
            .unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!((runs[0].summary.as_str(), runs[0].done), ("old", 3));
        assert_eq!(runs[0].usage, []);

        crate::store::usage_cell_cases(&store, DomainId(1), &runs[0]).await;
        sqlx::raw_sql(MIGRATIONS[v40].sql)
            .execute(&mut conn)
            .await
            .expect("v40 applies twice");
        let none: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM automation_run WHERE model_usage IS NULL")
                .fetch_one(&mut conn)
                .await
                .unwrap();
        assert_eq!(none, 2, "the old run and the new one that used nothing");
        sqlx::raw_sql(
            "UPDATE automation_run SET model_usage = 'not json' WHERE model_usage IS NOT NULL",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        let runs = store
            .automation_runs(DomainId(1), "reflect", 50)
            .await
            .unwrap();
        assert_eq!(runs.len(), 3, "a cell that does not read costs no run");
        assert!(runs.iter().all(|run| run.usage.is_empty()));
        drop(conn);
        store.drop_schema().await.unwrap();
    }

    /// v22, the Reflection's chunks: it follows the reflection asset table, a
    /// replay of the step converges (every `CREATE` is `IF NOT EXISTS`), it
    /// blanks the page stamps so the next walk re-reads every page, and the
    /// wipe clears the chunks before the pages and the domains.
    #[tokio::test]
    async fn v22_adds_the_reflection_chunk_table_and_replays_cleanly() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let at_version = |v: i64| {
            MIGRATIONS
                .iter()
                .position(|m| m.version == v)
                .unwrap_or_else(|| panic!("no migration v{v}"))
        };
        let (v21, v22) = (at_version(21), at_version(22));
        assert_eq!(MIGRATIONS[v22].label, "reflection chunks");
        assert_eq!(v22, v21 + 1, "it follows the reflection asset table");

        let schema = format!("mig_refl_chunk_{}", std::process::id());
        let store = crate::PostgresStore::open_in_schema(&url, &schema)
            .await
            .unwrap();
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "SET search_path TO {schema}, public"
        )))
        .execute(&mut conn)
        .await
        .unwrap();
        sqlx::raw_sql(
            "INSERT INTO domain (id, name, path) OVERRIDING SYSTEM VALUE VALUES (1, 'd', NULL);
             INSERT INTO reflection (domain_id, path, title, content, sha256, size, modified)
             VALUES (1, 'a.md', 'A', 'x', 's', 1, '2026-10-14T00:00:00+00:00');",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        sqlx::raw_sql(MIGRATIONS[v22].sql)
            .execute(&mut conn)
            .await
            .unwrap();
        let (modified,): (String,) = sqlx::query_as("SELECT modified FROM reflection")
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(
            modified, "",
            "the stamp is blank, so the next walk reads the page"
        );
        sqlx::raw_sql(
            "INSERT INTO reflection_chunk (domain_id, path, seq, text, text_hash)
             VALUES (1, 'a.md', 0, 't', 'h');",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        let at = |t: &str| WIPE_TABLES.iter().position(|w| *w == t);
        assert!(
            at("reflection_chunk").is_some()
                && at("reflection_chunk") < at("reflection")
                && at("reflection") < at("domain"),
            "the chunks are wiped before the pages and the domains, or the foreign key refuses"
        );
        drop(conn);
        store.drop_schema().await.unwrap();
    }

    /// v24, the Reflection gate's folder index, over a database at v23 with
    /// a domain of engram rows in it: the index folds ASCII only (`COLLATE
    /// "C"`), a replay changes nothing, and the shipped probe, forced onto the
    /// generic plan a prepared statement settles on, seeks it and answers the
    /// base rows under the folder in any ASCII letter case.
    #[tokio::test]
    async fn v24_over_v23_lets_the_folder_probe_seek() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let v24 = MIGRATIONS
            .iter()
            .position(|m| m.version == 24)
            .expect("no migration v24");
        assert_eq!(MIGRATIONS[v24 - 1].version, 23, "it follows v23");
        let schema = format!("mig_refl_head_{}", std::process::id());
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut conn, &schema).await;
        for m in &MIGRATIONS[..v24] {
            sqlx::raw_sql(m.sql).execute(&mut conn).await.unwrap();
        }
        // A domain big enough that a walk of it would show: 4000 base rows
        // over 200 folders, three rows under the folder, a draft under it, a
        // sibling whose name only starts the same way, and a non-ASCII
        // spelling that a Unicode fold could reach but `is_under_reflections`
        // never does.
        sqlx::raw_sql(
            "INSERT INTO domain (id, name, path) OVERRIDING SYSTEM VALUE VALUES (1, 'd', NULL);
             INSERT INTO engram (domain_id, path, permalink, title, engram_type, status, metadata, actor)
             SELECT 1, 'f' || (g % 200) || '/e' || g || '.md', 'f' || (g % 200) || '/e' || g,
                    't', 'engram', 'stable', '{}', ''
             FROM generate_series(1, 4000) g;
             INSERT INTO engram (domain_id, path, permalink, title, engram_type, status, metadata, actor)
             VALUES (1, 'reflections/a.md', 'ra', 't', 'engram', 'stable', '{}', ''),
                    (1, 'Reflections/b.md', 'rb', 't', 'engram', 'stable', '{}', ''),
                    (1, 'REFLECTIONS/deep/c.md', 'rc', 't', 'engram', 'stable', '{}', ''),
                    (1, 'reflections/d.md', 'rd', 't', 'engram', 'stable', '{}', 'alice'),
                    (1, 'reflectionsx/e.md', 're', 't', 'engram', 'stable', '{}', ''),
                    (1, 'REFLECTİONS/f.md', 'rf', 't', 'engram', 'stable', '{}', '');",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        for round in ["v24", "a replay of v24"] {
            sqlx::raw_sql(MIGRATIONS[v24].sql)
                .execute(&mut conn)
                .await
                .unwrap();
            let (def,): (String,) = sqlx::query_as(
                "SELECT indexdef FROM pg_indexes \
                 WHERE schemaname = $1 AND indexname = 'idx_engram_reflection_head'",
            )
            .bind(&schema)
            .fetch_one(&mut conn)
            .await
            .unwrap();
            assert!(def.contains(r#"COLLATE "C""#), "after {round}: {def}");
        }
        sqlx::raw_sql("ANALYZE engram")
            .execute(&mut conn)
            .await
            .unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "SET plan_cache_mode = force_generic_plan; \
             PREPARE head_probe(BIGINT, BIGINT) AS {}",
            crate::postgres::ENGRAM_ROWS_UNDER_REFLECTIONS_SQL
        )))
        .execute(&mut conn)
        .await
        .unwrap();
        let plan: Vec<(String,)> = sqlx::query_as("EXPLAIN EXECUTE head_probe(1, 64)")
            .fetch_all(&mut conn)
            .await
            .unwrap();
        let plan: Vec<String> = plan.into_iter().map(|(line,)| line).collect();
        assert!(
            plan.iter()
                .any(|line| line.contains("idx_engram_reflection_head")),
            "the generic plan seeks the index: {plan:#?}"
        );
        assert!(
            plan.iter()
                .any(|line| line.contains("Index Cond: ((lower(")),
            "on the folder expression: {plan:#?}"
        );
        let mut found: Vec<String> = sqlx::query_as::<_, (String,)>("EXECUTE head_probe(1, 64)")
            .fetch_all(&mut conn)
            .await
            .unwrap()
            .into_iter()
            .map(|(p,)| p)
            .collect();
        found.sort();
        assert_eq!(
            found,
            [
                "REFLECTIONS/deep/c.md",
                "Reflections/b.md",
                "reflections/a.md"
            ]
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
            .execute(&mut conn)
            .await
            .unwrap();
    }

    /// v25, the host move columns, over a database at v24 with a domain in
    /// it: the row reads no last host and no move, the columns take values,
    /// and a replay changes nothing.
    #[tokio::test]
    async fn v25_over_v24_adds_the_host_move_columns() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let v25 = MIGRATIONS
            .iter()
            .position(|m| m.version == 25)
            .expect("no migration v25");
        assert_eq!(MIGRATIONS[v25 - 1].version, 24, "it follows v24");
        let schema = format!("mig_host_move_{}", std::process::id());
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut conn, &schema).await;
        for m in &MIGRATIONS[..v25] {
            sqlx::raw_sql(m.sql).execute(&mut conn).await.unwrap();
        }
        sqlx::raw_sql(
            "INSERT INTO domain (id, name, path) OVERRIDING SYSTEM VALUE VALUES (1, 'd', '/tmp/d');",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        for round in ["v25", "a replay of v25"] {
            sqlx::raw_sql(MIGRATIONS[v25].sql)
                .execute(&mut conn)
                .await
                .unwrap_or_else(|e| panic!("{round}: {e}"));
            let (empty,): (i64,) = sqlx::query_as(
                "SELECT count(*) FROM domain WHERE last_host_id IS NULL \
                 AND last_host_label IS NULL AND host_move IS NULL",
            )
            .fetch_one(&mut conn)
            .await
            .unwrap();
            assert_eq!(
                empty, 1,
                "{round}: the old row reads no last host and no move"
            );
        }
        sqlx::raw_sql(
            "UPDATE domain SET last_host_id='a', last_host_label='a', host_move='{}' WHERE id=1;",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        let (set,): (i64,) = sqlx::query_as("SELECT count(*) FROM domain WHERE host_move = '{}'")
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(set, 1);
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
            .execute(&mut conn)
            .await
            .unwrap();
    }

    /// v23, the reflection chunks by domain, over a database at v22 with
    /// chunk rows in it: the domain index is there afterwards, the model
    /// index (which no statement seeks any more) is gone, the rows are kept,
    /// and a replay of v23 changes nothing. Talks to sqlx directly, because
    /// opening a store applies every migration at once.
    #[tokio::test]
    async fn v23_over_v22_swaps_the_model_index_for_the_domain_index() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let v23 = MIGRATIONS
            .iter()
            .position(|m| m.version == 23)
            .expect("no migration v23");
        assert_eq!(MIGRATIONS[v23 - 1].version, 22, "it follows v22");
        let schema = format!("mig_refl_domain_{}", std::process::id());
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut conn, &schema).await;
        for m in &MIGRATIONS[..v23] {
            sqlx::raw_sql(m.sql).execute(&mut conn).await.unwrap();
        }
        sqlx::raw_sql(
            "INSERT INTO domain (id, name, path) OVERRIDING SYSTEM VALUE VALUES (1, 'd', NULL);
             INSERT INTO reflection_chunk (domain_id, path, seq, text, text_hash, model, dims)
             VALUES (1, 'a.md', 0, 't', 'h', 'm', 8), (1, 'a.md', 1, 'u', 'i', NULL, NULL);",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        let indexes = |schema: String| async move {
            let mut conn = sqlx::PgConnection::connect(&url_of()).await.unwrap();
            let rows: Vec<(String,)> = sqlx::query_as(
                "SELECT indexname FROM pg_indexes \
                 WHERE schemaname = $1 AND tablename = 'reflection_chunk' ORDER BY indexname",
            )
            .bind(schema)
            .fetch_all(&mut conn)
            .await
            .unwrap();
            rows.into_iter().map(|(n,)| n).collect::<Vec<String>>()
        };
        fn url_of() -> String {
            std::env::var("CRYSTALLINE_TEST_POSTGRES_URL").unwrap()
        }
        assert!(
            indexes(schema.clone())
                .await
                .contains(&"idx_reflection_chunk_model".to_string()),
            "precondition: v22 has the model index"
        );
        let want = [
            "idx_reflection_chunk_domain_model",
            "idx_reflection_chunk_embedding",
            "idx_reflection_chunk_page",
            "reflection_chunk_pkey",
        ];
        for round in ["v23", "a replay of v23"] {
            sqlx::raw_sql(MIGRATIONS[v23].sql)
                .execute(&mut conn)
                .await
                .unwrap();
            assert_eq!(indexes(schema.clone()).await, want, "after {round}");
            let (n,): (i64,) = sqlx::query_as("SELECT count(*) FROM reflection_chunk")
                .fetch_one(&mut conn)
                .await
                .unwrap();
            assert_eq!(n, 2, "after {round}: the rows stay");
        }
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
            .execute(&mut conn)
            .await
            .unwrap();
    }

    /// The postgres url `url` with its database name swapped for `db`, any
    /// query string kept.
    fn url_for_database(url: &str, db: &str) -> String {
        let (base, query) = match url.split_once('?') {
            Some((base, query)) => (base, Some(query)),
            None => (url, None),
        };
        let (server, _) = base
            .rsplit_once('/')
            .expect("a postgres url names a database");
        match query {
            Some(q) => format!("{server}/{db}?{q}"),
            None => format!("{server}/{db}"),
        }
    }

    /// Two instances that first start at the same moment on an empty schema
    /// used to race: both read version 0, both ran v1's `CREATE TABLE`, and
    /// one of them failed its start on a duplicate catalog row or a duplicate
    /// stamp. The migration's advisory lock makes them take turns, so every
    /// open succeeds and every version is stamped once. Three rounds, each on
    /// a schema of its own, because a race does not lose every time.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_first_opens_of_one_empty_schema_all_migrate() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        for round in 0..3 {
            let schema = format!("mig_race_{}_{round}", std::process::id());
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "DROP SCHEMA IF EXISTS {schema} CASCADE"
            )))
            .execute(&mut conn)
            .await
            .unwrap();
            let mut opens = tokio::task::JoinSet::new();
            for _ in 0..4 {
                let (url, schema) = (url.clone(), schema.clone());
                opens.spawn(
                    async move { crate::PostgresStore::open_in_schema(&url, &schema).await },
                );
            }
            let mut stores = Vec::new();
            let mut failures = Vec::new();
            while let Some(joined) = opens.join_next().await {
                match joined.unwrap() {
                    Ok(store) => stores.push(store),
                    Err(e) => failures.push(e.to_string()),
                }
            }
            let stamps: Vec<(i64, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT version, count(*) FROM {schema}.schema_migration GROUP BY version ORDER BY version"
            )))
            .fetch_all(&mut conn)
            .await
            .unwrap_or_default();
            let (domain,): (Option<String>,) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT to_regclass('{schema}.domain')::text"
            )))
            .fetch_one(&mut conn)
            .await
            .unwrap();
            drop(stores);
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "DROP SCHEMA IF EXISTS {schema} CASCADE"
            )))
            .execute(&mut conn)
            .await
            .unwrap();

            assert!(
                failures.is_empty(),
                "round {round}: every open succeeds: {failures:?}"
            );
            let want: Vec<(i64, i64)> = MIGRATIONS.iter().map(|m| (m.version, 1)).collect();
            assert_eq!(stamps, want, "round {round}: every version is stamped once");
            assert!(
                domain.is_some(),
                "round {round}: the tables land in {schema}, not in public"
            );
        }
    }

    /// The same race one level up: on a database that does not have the
    /// vector extension yet, two sessions that run v1's `CREATE EXTENSION IF
    /// NOT EXISTS` at the same moment make one of them fail on a duplicate
    /// `pg_extension_name_index` row. A database of its own is the only way to
    /// reach this leg, because the test database already has the extension.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_first_opens_of_a_fresh_database_create_the_extension_once() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let db = format!("crys_ext_{}", std::process::id());
        let mut admin = sqlx::PgConnection::connect(&url).await.unwrap();
        let drop_db = format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)");
        sqlx::raw_sql(sqlx::AssertSqlSafe(drop_db.clone()))
            .execute(&mut admin)
            .await
            .unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {db}")))
            .execute(&mut admin)
            .await
            .unwrap();
        let fresh = url_for_database(&url, &db);

        let mut opens = tokio::task::JoinSet::new();
        for _ in 0..4 {
            let fresh = fresh.clone();
            opens.spawn(async move { crate::PostgresStore::open(&fresh).await });
        }
        let mut stores = Vec::new();
        let mut failures = Vec::new();
        while let Some(joined) = opens.join_next().await {
            match joined.unwrap() {
                Ok(store) => stores.push(store),
                Err(e) => failures.push(e.to_string()),
            }
        }
        let extensions: i64 = match sqlx::PgConnection::connect(&fresh).await {
            Ok(mut c) => {
                sqlx::query_scalar("SELECT count(*) FROM pg_extension WHERE extname = 'vector'")
                    .fetch_one(&mut c)
                    .await
                    .unwrap()
            }
            Err(_) => -1,
        };
        drop(stores);
        sqlx::raw_sql(sqlx::AssertSqlSafe(drop_db))
            .execute(&mut admin)
            .await
            .unwrap();

        assert!(failures.is_empty(), "every open succeeds: {failures:?}");
        assert_eq!(extensions, 1, "the extension is created once");
    }

    /// The instance rows never ride along with a wipe, and every instance
    /// table is one the index set creates.
    #[test]
    fn config_wipe_and_instance_tables_disjoint() {
        let created: String = MIGRATIONS.iter().map(|m| m.sql).collect();
        for t in ["instance_owner", "instance_config", "instance_secret"] {
            assert!(INSTANCE_TABLES.contains(&t), "{t} is an instance table");
        }
        for t in INSTANCE_TABLES {
            assert!(
                created.contains(&format!("CREATE TABLE IF NOT EXISTS {t} (")),
                "no index step creates {t}"
            );
            assert!(
                !WIPE_TABLES.contains(t),
                "{t} is an instance table and must stay out of WIPE_TABLES"
            );
        }
    }

    const DUMMY_STEPS: &[Migration] = &[
        Migration {
            version: 1,
            label: "dummy table",
            sql: "CREATE TABLE IF NOT EXISTS dummy_set_table (id BIGINT PRIMARY KEY)",
        },
        Migration {
            version: 2,
            label: "dummy column",
            sql: "ALTER TABLE dummy_set_table ADD COLUMN IF NOT EXISTS note TEXT",
        },
    ];
    const DUMMY_SET: MigrationSet = MigrationSet {
        ledger: "dummy_set_migration",
        steps: DUMMY_STEPS,
        index_backfill: false,
    };

    /// Two sets on two connections at the same moment, over an empty schema:
    /// the one lock makes them take turns and both ledgers end complete.
    #[tokio::test]
    async fn two_sets_migrate_at_once_on_an_empty_schema() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let schema = format!("mig_twosets_{}", std::process::id());
        let mut setup = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut setup, &schema).await;
        let connect = |url: String, schema: String| async move {
            let mut c = sqlx::PgConnection::connect(&url).await.unwrap();
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "SET search_path TO {schema}, public"
            )))
            .execute(&mut c)
            .await
            .unwrap();
            c
        };
        let mut a = connect(url.clone(), schema.clone()).await;
        let mut b = connect(url.clone(), schema.clone()).await;
        let (ra, rb) = tokio::join!(
            apply_locked_set(&mut a, None, &INDEX_SET),
            apply_locked_set(&mut b, None, &DUMMY_SET)
        );
        assert!(!ra.tainted && !rb.tainted);
        assert_eq!(ra.version.unwrap(), MIGRATIONS.last().unwrap().version);
        assert_eq!(rb.version.unwrap(), 2);
        let owner: bool = sqlx::query_scalar("SELECT to_regclass('instance_owner') IS NOT NULL")
            .fetch_one(&mut setup)
            .await
            .unwrap();
        assert!(owner, "v31 created instance_owner");
        let config: bool = sqlx::query_scalar("SELECT to_regclass('instance_config') IS NOT NULL")
            .fetch_one(&mut setup)
            .await
            .unwrap();
        assert!(config, "v32 created instance_config");
        let secret: bool = sqlx::query_scalar("SELECT to_regclass('instance_secret') IS NOT NULL")
            .fetch_one(&mut setup)
            .await
            .unwrap();
        assert!(secret, "v33 created instance_secret");
        // Each ledger holds exactly its own set's versions, once each: the
        // two runs did not stamp each other's ledger or a step twice.
        let versions = |ledger: &'static str| {
            sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
                "SELECT version FROM {schema}.{ledger} ORDER BY version"
            )))
        };
        let index: Vec<i64> = versions("schema_migration")
            .fetch_all(&mut setup)
            .await
            .unwrap();
        let expected: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
        assert_eq!(index, expected, "the index ledger");
        let dummy: Vec<i64> = versions("dummy_set_migration")
            .fetch_all(&mut setup)
            .await
            .unwrap();
        assert_eq!(dummy, [1, 2], "the dummy ledger");
        let column: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM information_schema.columns \
             WHERE table_schema = $1 AND table_name = 'dummy_set_table' AND column_name = 'note')",
        )
        .bind(&schema)
        .fetch_one(&mut setup)
        .await
        .unwrap();
        assert!(column, "the dummy set's second step ran");

        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
            .execute(&mut setup)
            .await
            .unwrap();
    }

    /// An up-to-date schema opens while another session holds the migration
    /// lock (another schema's run, on a shared database), and a schema one
    /// step behind waits for the lock and then runs that step. The first
    /// waited behind every other schema's run before: a standby that took
    /// over a migrated schema queued twice (index and accounts) behind the
    /// first opens of every other schema on the database.
    #[tokio::test]
    async fn an_up_to_date_schema_opens_without_the_migration_lock() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let schema = format!("mig_nolock_{}", std::process::id());
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut conn, &schema).await;
        apply(&mut conn).await.unwrap();

        let mut holder = sqlx::PgConnection::connect(&url).await.unwrap();
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(MIGRATION_LOCK)
            .execute(&mut holder)
            .await
            .unwrap();

        let run = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            apply_locked_set(&mut conn, Some(&schema), &INDEX_SET),
        )
        .await
        .expect("an up-to-date schema does not wait for the migration lock");
        assert!(!run.tainted);
        assert_eq!(run.version.unwrap(), MIGRATIONS.last().unwrap().version);

        // One step behind: the run waits while the lock is held elsewhere.
        let last = MIGRATIONS.last().unwrap().version;
        sqlx::query("DELETE FROM schema_migration WHERE version = $1")
            .bind(last)
            .execute(&mut conn)
            .await
            .unwrap();
        let behind = apply_locked_set(&mut conn, Some(&schema), &INDEX_SET);
        tokio::pin!(behind);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(200), &mut behind)
                .await
                .is_err(),
            "a schema behind waits for the migration lock"
        );
        let released: bool = sqlx::query_scalar("SELECT pg_advisory_unlock($1)")
            .bind(MIGRATION_LOCK)
            .fetch_one(&mut holder)
            .await
            .unwrap();
        assert!(released);
        let run = behind.await;
        assert!(!run.tainted);
        assert_eq!(run.version.unwrap(), last);

        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
            .execute(&mut holder)
            .await
            .unwrap();
    }

    /// The check without the lock reads the ledger in the schema it was
    /// given, not through the search path: a first open of a schema that
    /// does not exist yet, on a session whose search path also names a
    /// migrated schema (as `public` can be), runs every step.
    #[tokio::test]
    async fn the_unlocked_check_reads_the_ledger_of_the_schema_it_opens() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let migrated = format!("mig_qual_a_{}", std::process::id());
        let fresh = format!("mig_qual_b_{}", std::process::id());
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut conn, &migrated).await;
        apply(&mut conn).await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "DROP SCHEMA IF EXISTS {fresh} CASCADE; SET search_path TO {fresh}, {migrated}, public"
        )))
        .execute(&mut conn)
        .await
        .unwrap();

        let run = apply_locked_set(&mut conn, Some(&fresh), &INDEX_SET).await;
        assert!(!run.tainted);
        assert_eq!(run.version.unwrap(), MIGRATIONS.last().unwrap().version);
        let stamps: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM {fresh}.schema_migration"
        )))
        .fetch_one(&mut conn)
        .await
        .unwrap();
        assert_eq!(stamps, MIGRATIONS.len() as i64, "every step ran in {fresh}");

        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "DROP SCHEMA {fresh} CASCADE; DROP SCHEMA {migrated} CASCADE"
        )))
        .execute(&mut conn)
        .await
        .unwrap();
    }

    /// What a v30 binary sees of a v31 or later schema: a ledger stamped
    /// above what it knows. Simulated with the 0.32 step list (the first 30
    /// steps) over a schema this binary migrated.
    #[tokio::test]
    async fn v31_refused_by_a_v30_binary_shape() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let schema = format!("mig_v30bin_{}", std::process::id());
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        fresh_schema(&mut conn, &schema).await;
        apply(&mut conn).await.unwrap();

        // Up to and with v30, found by version rather than by position.
        let through_v30 = MIGRATIONS
            .iter()
            .position(|m| m.version == 30)
            .expect("the index steps have a v30")
            + 1;
        assert!(
            MIGRATIONS[..through_v30]
                .iter()
                .zip(1..)
                .all(|(m, v)| m.version == v),
            "the steps up to v30 are v1 to v30 in order"
        );
        let v30_binary = MigrationSet {
            ledger: "schema_migration",
            steps: &MIGRATIONS[..through_v30],
            index_backfill: true,
        };
        let err = apply_locked_set(&mut conn, None, &v30_binary)
            .await
            .version
            .expect_err("a v30 binary refuses a v31 schema");
        match err {
            IndexError::SchemaTooNew { found, known } => {
                assert_eq!((found, known), (MIGRATIONS.last().unwrap().version, 30));
            }
            other => panic!("expected SchemaTooNew, got: {other}"),
        }
        sqlx::query("INSERT INTO schema_migration (version, applied_at) VALUES (99, 'x')")
            .execute(&mut conn)
            .await
            .unwrap();
        assert!(matches!(
            apply(&mut conn).await,
            Err(IndexError::SchemaTooNew { found: 99, .. })
        ));

        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
            .execute(&mut conn)
            .await
            .unwrap();
    }

    /// A sink for a test subscriber's lines.
    #[derive(Clone, Default)]
    struct Lines(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Lines {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl Lines {
        fn take(&self) -> String {
            String::from_utf8(std::mem::take(&mut *self.0.lock().unwrap())).unwrap()
        }
    }

    /// A role that may not create the trigram extension (no CREATE on the
    /// database, the case on a managed database whose owner kept it) still
    /// opens and searches: the open logs one WARN that names `pg_trgm`, the
    /// cause and the fix, and builds no index. Once the owner has created the
    /// extension, the next open builds the index.
    ///
    /// A database of its own, because the test database has the extension
    /// once any other test opened a store, and a role cannot be refused an
    /// extension that is already there.
    #[tokio::test]
    async fn a_refused_trigram_extension_leaves_a_working_search_and_one_warning() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let name = format!("crys_trgm_{}", std::process::id());
        let mut admin = sqlx::PgConnection::connect(&url).await.unwrap();
        let cleanup = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
        sqlx::raw_sql(sqlx::AssertSqlSafe(cleanup.clone()))
            .execute(&mut admin)
            .await
            .unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP ROLE IF EXISTS {name}")))
            .execute(&mut admin)
            .await
            .unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut admin)
            .await
            .unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "CREATE ROLE {name} LOGIN PASSWORD 'pw'"
        )))
        .execute(&mut admin)
        .await
        .unwrap();
        let fresh = url_for_database(&url, &name);
        let mut owner = sqlx::PgConnection::connect(&fresh).await.unwrap();
        // The vector extension is not trusted, so the owner creates it, as
        // on a managed database; the role gets a schema of its own, which its
        // default search path (`"$user", public`) finds.
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "CREATE EXTENSION IF NOT EXISTS vector WITH SCHEMA public; \
             CREATE SCHEMA {name} AUTHORIZATION {name};"
        )))
        .execute(&mut owner)
        .await
        .unwrap();
        let mut as_role = url::Url::parse(&fresh).unwrap();
        as_role.set_username(&name).unwrap();
        as_role.set_password(Some("pw")).unwrap();
        let as_role = as_role.to_string();

        let lines = Lines::default();
        let sink = lines.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || sink.clone())
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);

        let store = crate::PostgresStore::open(&as_role).await;
        let first = lines.take();
        let index_after_first: Option<String> = sqlx::query_scalar("SELECT to_regclass($1)::text")
            .bind(format!("{name}.{SEARCH_INDEX}"))
            .fetch_one(&mut owner)
            .await
            .unwrap();
        let searched = match &store {
            Ok(store) => {
                use crate::ReadStore;
                sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                    "INSERT INTO {name}.domain (name, path) VALUES ('d', '/tmp/d'); \
                     INSERT INTO {name}.engram (domain_id, path, permalink, title) \
                     SELECT id, 'a.md', 'a', 'Trigramless' FROM {name}.domain;"
                )))
                .execute(&mut owner)
                .await
                .unwrap();
                store
                    .search(&crate::SearchQuery::text("trigramless"))
                    .await
                    .map(|page| page.total)
                    .map_err(|e| e.to_string())
            }
            Err(e) => Err(e.to_string()),
        };
        drop(store);

        sqlx::raw_sql("CREATE EXTENSION pg_trgm WITH SCHEMA public")
            .execute(&mut owner)
            .await
            .unwrap();
        let again = crate::PostgresStore::open(&as_role).await.map(drop);
        let second = lines.take();
        let index_after_second: Option<String> = sqlx::query_scalar("SELECT to_regclass($1)::text")
            .bind(format!("{name}.{SEARCH_INDEX}"))
            .fetch_one(&mut owner)
            .await
            .unwrap();
        drop(guard);
        drop(owner);
        sqlx::raw_sql(sqlx::AssertSqlSafe(cleanup))
            .execute(&mut admin)
            .await
            .unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP ROLE {name}")))
            .execute(&mut admin)
            .await
            .unwrap();

        assert_eq!(
            searched,
            Ok(1),
            "the open succeeds and the search finds the engram"
        );
        assert_eq!(index_after_first, None, "no index without the extension");
        let warnings: Vec<&str> = first
            .lines()
            .filter(|l| l.contains("WARN") && l.contains("trigram index"))
            .collect();
        assert_eq!(warnings.len(), 1, "one warning: {first}");
        for part in [
            "pg_trgm",
            "permission denied",
            "CREATE EXTENSION pg_trgm;",
            "restart",
        ] {
            assert!(
                warnings[0].contains(part),
                "the warning names {part:?}: {first}"
            );
        }
        assert!(again.is_ok(), "the second open succeeds: {again:?}");
        assert!(
            index_after_second.is_some(),
            "the open after the extension was created builds the index"
        );
        assert!(
            second.contains("built the trigram index") && !second.contains("WARN"),
            "{second}"
        );
    }

    /// An extension the server does not have is a missing index and never a
    /// failed open; an up-to-date index is found without the lock.
    #[tokio::test]
    async fn an_unavailable_extension_is_reported_and_a_present_index_found() {
        let Ok(url) = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL") else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let scratch = crate::ScratchSchema::new(&url, "trgm_seam");
        let store = crate::PostgresStore::open_in_schema(&url, scratch.name())
            .await
            .unwrap();
        drop(store);
        let mut conn = sqlx::PgConnection::connect(&url).await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "SET search_path TO \"{}\", public",
            scratch.name()
        )))
        .execute(&mut conn)
        .await
        .unwrap();
        let (found, tainted) = ensure_search_index(&mut conn, SEARCH_EXTENSION).await;
        assert_eq!((found, tainted), (SearchIndex::Present, false));
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP INDEX {SEARCH_INDEX}")))
            .execute(&mut conn)
            .await
            .unwrap();
        let (found, tainted) = ensure_search_index(&mut conn, "no_such_extension_here").await;
        assert!(!tainted);
        match found {
            SearchIndex::Missing(cause) => {
                assert!(cause.contains("no_such_extension_here"), "{cause}")
            }
            other => panic!("expected a missing index, got {other:?}"),
        }
        let (found, _) = ensure_search_index(&mut conn, SEARCH_EXTENSION).await;
        assert_eq!(found, SearchIndex::Built);
        drop(conn);
    }
}

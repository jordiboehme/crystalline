//! The consolidation sweep: the `V` rule family behind `evolve`.
//!
//! `verify` answers "is this well formed?" and `doctor` answers "is the
//! machinery healthy?". Neither answers "is the knowledge still true, and is
//! it well organized?". This module is that third question, expressed as
//! detectors over prepared facts.
//!
//! Four families, four letters:
//!
//! - `V0xx` **temporal and lifecycle** - a validity window that closed, a
//!   staleness date that elapsed, a replacement that landed without the
//!   retirement being finished, work that has sat unshared past its window;
//! - `V1xx` **structural integrity** - unresolved references, one-sided
//!   reciprocal relations, orphans, stubs, oversized engrams, attachments
//!   nothing references, permalinks that drifted off their folder, links
//!   that spell a domain by a name only this machine uses and engrams an
//!   ingestion record fed that do not say where they came from;
//! - `V2xx` **redundancy and drift** - near-duplicate bodies, colliding titles,
//!   tag spellings that drifted apart;
//! - `V3xx` **meaning** - `V301`, two current engrams whose lead embeddings
//!   sit at or above the twin threshold: knowledge that says the same thing
//!   twice in different words; and `V302`, two observation lines a local NLI
//!   model read as a possible contradiction, from scores the daemon stored.
//!   `V302` names a possible contradiction the model read; `V301` still only
//!   says two engrams are about the same thing. Neither confirms one.
//!
//! # Detect and guide, never auto-consolidate
//!
//! Nothing in this module mutates anything. It returns a ranked queue with the
//! evidence for each item and a prescribed next action, and the existing write
//! tools stay the only way to act on it. Automatic consolidation of a memory
//! store degrades it: each pass rewrites the products of earlier passes and
//! small abstraction errors compound until utility falls below the no-memory
//! baseline. Selecting a bounded working region and handing it back for review
//! is the shape that holds up.
//!
//! Every finding therefore carries a server-computed [`Class`]:
//! [`Class::Mechanical`] completes intent the archive already records, so an
//! agent may just do it and summarize once, while [`Class::Judgment`] changes
//! what the archive claims and has to be proposed and agreed one at a time.
//! Classifying here rather than in prose is what makes that rule assertable.
//!
//! # Purity
//!
//! The detectors are pure functions over [`SweepInput`]. No store call, no
//! clock read, no file access: the engine assembles the facts and passes
//! `today` in, so a run is reproducible and every rule is unit testable. This
//! follows the tag clusterer, which is likewise a store-free detector library
//! living in the index crate because its inputs speak the index's vocabulary.

mod contradictions;
pub mod dedupe;
pub mod twins;
#[cfg(feature = "gpu-twins")]
pub mod twins_gpu;

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use crystalline_core::similarity::{CharPairs, normalize};
use crystalline_core::time::{self, Day};
use serde::Serialize;

use crate::nli::OrderAggregation;
use crate::store::{
    AttachmentRow, ContradictionRow, EdgeKind, EngramId, GraphEdge, GraphNode, GraphSlice,
    TagAlias, TagCount, is_current_status, is_retired_status,
};
use crate::vocab::{tag_clusters, tag_clusters_with_aliases};

// ---------------------------------------------------------------------------
// Thresholds
// ---------------------------------------------------------------------------

/// How old an engram must be, in days since `recorded_at`, before `V003` will
/// call it unverified. A high floor on purpose: `V003` is the rule most likely
/// to flood an evergreen archive on day one, so it only speaks about knowledge
/// nobody has looked at in half a year.
pub const DEFAULT_MIN_AGE_DAYS: i64 = 180;

/// How old an engram must be, in days since `recorded_at`, before `V104` will
/// call it an orphan. Short, because a freshly captured engram is expected to
/// be unlinked for a while: two weeks is long enough that the capture session
/// is over and nobody came back to wire it in.
pub const ORPHAN_MIN_AGE_DAYS: i64 = 14;

/// The bigram Dice score at or above which two bodies count as near-duplicates
/// for `V201`. Higher than verify's `Q004` section threshold because a whole
/// engram has far more room to agree by accident than one section does.
pub const DUP_THRESHOLD: f64 = 0.80;

/// The lead-vector cosine at or above which `V301` calls two engrams twins.
/// Re-derived for `granite-embedding-97m-multilingual-r2` in
/// `research/2026-09-22-granite-thresholds.md`: the old bge-small-en-v1.5
/// line of `0.88` sat at quantile 0.9528 of bge's nearest-other-engram lead
/// cosines on Jordi's domains (the scale corpus is degenerate for this
/// distribution, 96.75 percent of it already above 0.88 under bge) and at
/// quantile 0.0325 on the scale corpus; granite reads 0.9422 and 0.9326 at
/// those quantiles, and the higher, rounded to two decimals, is this value.
/// All twelve hand-written rewrites clear it, the weakest at 0.9416; on
/// Jordi's domains granite puts ordinary related neighbours at median
/// 0.8740, p95 0.9422 (bge: median 0.84, p95 0.90), so the line sits at the
/// top of that band, not above it: rounding down from 0.9422 doubles the
/// twin pairs there (three to six). The finding is judgment class and
/// pair-scoped, so a wrong one costs one acknowledgment.
pub const TWIN_THRESHOLD: f64 = 0.94;

/// The most lead vectors `V301` will compare in one domain. All pairs is
/// quadratic; above this the rule reports a truncation and skips.
pub const MAX_TWIN_VECTORS: usize = 5000;

/// The most lead vectors `V301` will compare on a dedicated graphics card, in a
/// build with the `gpu-twins` feature.
pub const MAX_GPU_TWIN_VECTORS: usize = 200_000;

/// The most pairs `V301`'s twin pass keeps while it scans, closest first. The
/// vector cap bounds the comparisons; this bounds what they produce, because a
/// scope dense enough that most pairs clear the threshold would otherwise
/// materialize millions of them to hand back ten.
///
/// Far above [`MAX_TWIN_FINDINGS`] on purpose. The `V201` suppression runs
/// after the pass returns, so the retained list has to carry enough clustered
/// pairs for ten unclustered ones to survive; a cluster of `k` members
/// contributes only `k * (k - 1) / 2` of them, so this slack covers any
/// plausible one and still costs about 24 KB.
pub const MAX_TWIN_PAIRS: usize = 1000;

/// The most `V301` findings one domain sweep emits, closest pairs first.
pub const MAX_TWIN_FINDINGS: usize = 10;

/// The lead-vector cosine at or above which two engrams are related enough for
/// the contradiction check to score their observation lines. Measured on the
/// probes corpus (research/2026-09-30-contradiction-measurement.md): 0.70 to
/// 0.85 gave identical results there, and a lower value adds scoring work
/// without a measured gain, so it stays at 0.80. Always below
/// [`TWIN_THRESHOLD`], so twins are scored too. The eval harness overrides it
/// with `CRYSTALLINE_NLI_RELATED`.
pub const RELATED_THRESHOLD: f64 = 0.80;

/// The most related pairs one domain keeps for scoring, highest cosine first.
/// The eval harness overrides it with `CRYSTALLINE_NLI_MAX_PAIRS`.
pub const MAX_RELATED_PAIRS: usize = 2000;

/// The safety cap on the observation line pairs the NLI model reads per
/// engram pair. Every line pair at or above the embedding model's
/// line-similarity floor (`crate::embed::line_similarity_floor`) is read,
/// every line of one engram against every line of the other; only when more
/// than this many stand above the floor are the most similar kept, and the
/// daemon logs once per walk how many engram pairs the cap bound on. An
/// earlier limit of four picked by similarity before scoring and dropped a
/// real contradiction ranked seventh among 24 same-subject line pairs
/// (research/2026-10-01-v302-line-filter-measurement.md); 32 only bounds the
/// worst case.
pub const MAX_LINE_PAIRS_PER_ENGRAM_PAIR: usize = 32;

/// A line pair is stored when its first reading order (the lower-id engram's
/// line as premise) is at or above this under `Min`, which is also the only
/// case where the second order is read at all: below it the minimum of both
/// orders can never reach a finding line (every model threshold is above 0.5,
/// pinned in `nli/models.rs`). Under `Mean` both orders are read and either
/// one at the floor stores the pair. The finding line can move without a
/// rescore as long as it stays above this.
pub const CONTRADICTION_STORE_FLOOR: f32 = 0.5;

/// How the two reading orders of a line pair combine into its score. `Min`
/// reached the same recall as `Mean` with higher precision for the `full`
/// model on the probes corpus (research/2026-09-30-contradiction-measurement.md).
/// Both raw orders are stored, so a change needs no rescore.
pub const ORDER_AGGREGATION: OrderAggregation = OrderAggregation::Min;

/// The most `V302` findings one domain sweep emits, one per engram pair,
/// highest score first.
pub const MAX_CONTRADICTION_FINDINGS: usize = 10;

/// The shortest normalized body `V201` will score. Below this the Dice
/// coefficient is dominated by common English bigrams and two unrelated stubs
/// look like twins.
pub const MIN_DUP_BODY_CHARS: usize = 200;

/// The share of a domain's engrams that must carry at least one resolved edge
/// before `V104` runs at all. Under this the domain simply is not a linked
/// graph, and calling every engram in it an orphan says nothing: a flat domain
/// is a style, not a defect.
pub const ORPHAN_DENSITY_GATE: f64 = 0.25;

/// How many `V003` findings one run may emit, oldest first. The rest are
/// reported as a truncation rather than dropped silently, so the next run over
/// the same scope surfaces the following batch once these are handled.
pub const V003_CAP: usize = 10;

/// The largest MinHash bucket `V201` will expand into candidate pairs. A
/// bucket bigger than this is shared boilerplate, not a duplicate set, and
/// expanding it costs a quadratic blowup for no findings.
pub const MAX_BUCKET: usize = 64;

/// The global ceiling on `V201` candidate pairs per run. The hard bound that
/// keeps a large corpus from turning near-duplicate detection into an
/// unbounded similarity pass.
pub const MAX_CANDIDATE_PAIRS: usize = 50_000;

/// How many hash functions make up one MinHash signature.
pub const MINHASH_HASHES: usize = 32;

/// How many bands the signature is split into for blocking. More bands means
/// more candidate pairs and higher recall at a higher cost.
pub const MINHASH_BANDS: usize = 8;

/// How many signature values make up one band. `MINHASH_BANDS *
/// MINHASH_BAND_ROWS` equals [`MINHASH_HASHES`]; 8 bands of 4 puts the
/// blocking S-curve's steep region a little under the Dice threshold, so a
/// true duplicate almost always reaches verification.
pub const MINHASH_BAND_ROWS: usize = 4;

/// The default approximate token budget for `V105`, matching verify's `Q002`
/// default so the two rules agree on what oversized means. `0` disables the
/// rule for an engram. A `type: source` engram is held to
/// `crystalline_core::verify::SOURCE_BUDGET_FACTOR` times this, since
/// verbatim capture is what a source engram is for.
pub const DEFAULT_TOKEN_BUDGET: usize = 2500;

/// The fewest non-blank body lines outside fenced code an engram needs before
/// `V106` stops calling it a stub. The same predicate as verify's `Q001`.
pub const MIN_CONTENT_LINES: usize = 3;

/// How similar an existing title must be to an unresolved link target before
/// `V102` calls the repair mechanical. Near-exact on purpose: at this score the
/// intended target is not in doubt, so completing the spelling changes nothing
/// the archive claims.
pub const TITLE_CANDIDATE_THRESHOLD: f64 = 0.90;

/// The resolved inbound degree at or above which an engram counts as a hub and
/// its findings gain [`HUB_BOOST`]. Wrong knowledge that many engrams cite
/// matters more than wrong knowledge nothing cites.
pub const HUB_INBOUND_DEGREE: usize = 3;

/// The priority a hub's finding gains.
pub const HUB_BOOST: i64 = 5;

/// The priority a finding gains when a person wrote the engram themselves.
/// Somebody bothering to sit down and capture it is a salience-like signal the
/// frontmatter rarely carries explicitly, so the queue treats human-authored
/// knowledge as worth more attention. Sized between the salience cap of
/// [`MAX_SALIENCE_BOOST`] and the [`HUB_BOOST`]: stronger than being widely
/// cited, weaker than a top salience score somebody set on purpose.
pub const HUMAN_AUTHORED_BOOST: i64 = 8;

/// The most salience alone can add to a finding's priority, reached at the top
/// of the 0 to 10 frontmatter salience scale.
pub const MAX_SALIENCE_BOOST: i64 = 10;

/// The priority ceiling. Base plus both boosts can exceed it, so the sum is
/// clamped.
pub const MAX_PRIORITY: u8 = 100;

/// Statuses that mark knowledge as not yet asserted: core's tentative list
/// ([`crystalline_core::TENTATIVE_STATUSES`]), reachable here under the name
/// the sweep has always used. These are exempt from the lifecycle rules: a
/// draft is allowed to be stale, unverified and out of date, because it never
/// claimed to be true in the first place.
pub use crystalline_core::TENTATIVE_STATUSES as SPECULATIVE_STATUSES;

/// Engram types the orphan rule never speaks about. A manifest and a schema are
/// structural files; being unlinked is their normal shape.
pub const ORPHAN_EXEMPT_TYPES: [&str; 2] = ["manifest", "schema"];

/// How long substantive work may sit unshared in a team domain before `V009`
/// asks for it, in days since the oldest changed file was written. A week: long
/// enough that a change made in the middle of a task is not chased the same
/// afternoon, short enough that the team's copy never drifts a sprint behind
/// what one machine knows.
pub const SHARE_STALE_DAYS: i64 = 7;

/// The reciprocal relation pairs `V103` checks, forward first. A resolved
/// forward edge without its converse is a half-wired relation.
///
/// The split pair reads the same way round as the other two: the engram that
/// was split out declares `derived_from` pointing at its source, so the source
/// is the engram that owes the `split_into` back-link and the finding attaches
/// there. `split_engram` writes both halves at once, so a one-sided split pair
/// only ever comes from a link somebody wrote by hand.
pub const RECIPROCAL_PAIRS: [(&str, &str); 3] = [
    ("supersedes", "superseded_by"),
    ("summarizes", "summarized_by"),
    ("derived_from", "split_into"),
];

// ---------------------------------------------------------------------------
// Vocabulary
// ---------------------------------------------------------------------------

/// The four detector families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    /// `V0xx`: validity windows, staleness and the supersede lifecycle.
    Temporal,
    /// `V1xx`: references, reciprocity, orphans, stubs and size.
    Structure,
    /// `V2xx`: duplicate content, colliding titles and tag drift.
    Redundancy,
    /// `V3xx`: what two engrams say. Semantic twins by embedding, and the
    /// observation lines a local model read as a possible contradiction.
    Meaning,
}

impl Family {
    /// Every family, in catalog order.
    pub const ALL: [Family; 4] = [
        Family::Temporal,
        Family::Structure,
        Family::Redundancy,
        Family::Meaning,
    ];

    /// The wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Family::Temporal => "temporal",
            Family::Structure => "structure",
            Family::Redundancy => "redundancy",
            Family::Meaning => "meaning",
        }
    }

    /// Parse a wire name, case-insensitively. `None` for an unknown value, so
    /// a caller can name the valid set in its error.
    pub fn parse(s: &str) -> Option<Family> {
        let s = s.trim().to_ascii_lowercase();
        Family::ALL.into_iter().find(|f| f.as_str() == s)
    }
}

impl std::fmt::Display for Family {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How much authority acting on a finding needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Class {
    /// The fix completes intent the archive already records. An agent may
    /// apply it directly and summarize once at the end.
    Mechanical,
    /// The fix changes what the archive claims. Read the engram, propose it and
    /// wait for a yes, one at a time.
    Judgment,
}

impl Class {
    /// The wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Mechanical => "mechanical",
            Class::Judgment => "judgment",
        }
    }
}

impl std::fmt::Display for Class {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One rule's fixed metadata: what it is called, which family it belongs to,
/// what it scores before ranking and the instruction the response repeats once
/// per rule in its legend rather than once per row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RuleInfo {
    /// The rule id, for example `V001`.
    pub id: &'static str,
    /// The family the rule belongs to.
    pub family: Family,
    /// The priority before the salience and hub boosts.
    pub base: u8,
    /// A few words naming what the rule detects.
    pub summary: &'static str,
    /// The prescribed action, written for the agent working the queue.
    pub instruction: &'static str,
}

/// The full rule catalog, in id order. The single place a base priority or a
/// prescribed action is written down.
pub const RULES: [RuleInfo; 27] = [
    RuleInfo {
        id: "V001",
        family: Family::Temporal,
        base: 85,
        summary: "expired window still current",
        instruction: "The validity window closed but the engram still reads as current. Read it. If it still holds extend or remove valid_to. If it ended retire it and wire the supersede pair when something replaced it.",
    },
    RuleInfo {
        id: "V002",
        family: Family::Temporal,
        base: 70,
        summary: "staleness elapsed",
        instruction: "The review date passed with no verification since. Re-check the claim. Unchanged: record a verified entry and push stale_after forward. Changed: reconcile in place or supersede with a replacement.",
    },
    RuleInfo {
        id: "V003",
        family: Family::Temporal,
        base: 25,
        summary: "aging never verified",
        instruction: "Old knowledge nobody has ever confirmed and with no staleness bound to make a future sweep notice. Confirm it still holds and record a verified entry or set a stale_after so the next sweep has a real date to compare.",
    },
    RuleInfo {
        id: "V004",
        family: Family::Temporal,
        base: 65,
        summary: "superseded without successor",
        instruction: "The engram says it was superseded but names no successor that resolves. Name the successor with a superseded_by relation or switch to a retirement status that implies none. Verify's T005 sees only the missing field; this also sees a relation that fails to resolve.",
    },
    RuleInfo {
        id: "V005",
        family: Family::Temporal,
        base: 90,
        summary: "supersedes target still current",
        instruction: "The replacement landed but the retirement was never finished. Complete it: set the old engram's status, append a superseded_by relation pointing at the replacement and set valid_to when the end date is known.",
    },
    RuleInfo {
        id: "V006",
        family: Family::Temporal,
        base: 50,
        summary: "human capture never reviewed",
        instruction: "A person captured this directly and nobody has reviewed it since. Read it and verify the claim, align its tags with the vocabulary and its aliases, wire relations both ways into the neighbourhood it belongs to, then record a verified entry. Propose any wording change and wait for a yes - the words are the human's.",
    },
    RuleInfo {
        id: "V007",
        family: Family::Temporal,
        base: 50,
        summary: "attachment never analyzed",
        instruction: "Read the attachment through the crystalline attachment resource (resources/read on crystalline://<domain>/<path>). Capture what it teaches as an engram, or confirm an engram embedding it already covers it. On that engram set analyzes: <path> and analyzed_hash to the attachment's current sha256, and wire relations into its neighbourhood. Creating or changing knowledge: ask before acting.",
    },
    RuleInfo {
        id: "V008",
        family: Family::Temporal,
        base: 60,
        summary: "attachment changed since analysis",
        instruction: "The attachment changed after this engram captured it. Re-read it, update the engram to match what it now shows, set analyzed_hash to the current hash and record a verified entry. Propose wording changes and wait for a yes.",
    },
    RuleInfo {
        id: "V009",
        family: Family::Temporal,
        base: 40,
        summary: "unshared work aging",
        instruction: "Knowledge written here has not reached the team's copy. Propose sharing it with share_changes (the CLI verb is `crystalline origin share`) so the domain owner can review it and the team's archive stays current, and wait for a yes. Sharing publishes somebody's work under review, so it is never done unasked. A generated folder listing never counts as a reason to share.",
    },
    RuleInfo {
        id: "V010",
        family: Family::Temporal,
        base: 55,
        summary: "carry-forward gap",
        instruction: "A retired engram holds observations that appear in no live engram of its domain, so whatever still holds in them retires with it. Read them. Move the ones that still hold into their own engram with split_engram, which writes the derived_from and split_into pair for you, or acknowledge the drop with evolve_ack when they expired along with the rest. The comparison is on text alone and never on meaning, so a fact somebody carried forward in different words looks missing here.",
    },
    RuleInfo {
        id: "V101",
        family: Family::Structure,
        base: 55,
        summary: "live reference to retired",
        instruction: "A current engram points at retired knowledge. Repoint it at the successor named in the evidence or keep the link deliberately as a historical citation and say so in the text.",
    },
    RuleInfo {
        id: "V102",
        family: Family::Structure,
        base: 50,
        summary: "unresolved reference",
        instruction: "A link points at nothing. Fix the spelling, add a domain prefix or capture the engram the link expects. Never auto-create the target.",
    },
    RuleInfo {
        id: "V103",
        family: Family::Structure,
        base: 35,
        summary: "one-sided reciprocal",
        instruction: "One half of a reciprocal relation pair is missing. Append the inverse relation on the counterpart so the graph reads the same from both ends.",
    },
    RuleInfo {
        id: "V104",
        family: Family::Structure,
        base: 30,
        summary: "orphan",
        instruction: "Nothing links to this engram and it links to nothing. Link it into the neighbourhood its tags suggest or confirm that standalone is intended.",
    },
    RuleInfo {
        id: "V105",
        family: Family::Structure,
        base: 60,
        summary: "oversized",
        instruction: "The engram is over its token budget. Which split helps depends on what is oversized, and the row's own fix says which one this engram needs: a distilled summary with the full text moved to a type source engram under sources/, sequential part engrams when the material is already verbatim, or a split by topic when the observations alone are over. A type source engram gets four times the budget, since verbatim capture is what it is for. Verify's Q002 flags the same size.",
    },
    RuleInfo {
        id: "V106",
        family: Family::Structure,
        base: 45,
        summary: "stub",
        instruction: "Almost no content beyond the frontmatter. Enrich it, fold it into the engram that owns the topic or retire it. Verify's Q001 flags the same shape.",
    },
    RuleInfo {
        id: "V107",
        family: Family::Structure,
        base: 45,
        summary: "dangling attachment reference",
        instruction: "The file is gone. Restore it (Fluid upload or archive import) or remove or correct the reference; either changes what the engram shows a reader, so ask first.",
    },
    RuleInfo {
        id: "V108",
        family: Family::Structure,
        base: 55,
        summary: "orphaned attachment",
        instruction: "An attachment without a reference from an engram should not exist. Delete it - or, if it should have been knowledge, analyze it into an engram that references and claims it first. Deleting is irreversible, so ask before acting. Delete with delete_engram using the assets/ path as the identifier, or in Fluid. One limit worth knowing: nothing records reference history, so a file nobody ever referenced and a file an edit stopped referencing look the same here, and the resolution is the same either way.",
    },
    RuleInfo {
        id: "V109",
        family: Family::Structure,
        base: 45,
        summary: "permalink off its folder",
        instruction: "The engram's permalink names a different folder than the one its file sits in, usually left over from an earlier reorganisation, so a build_context glob on the folder misses it. Repair it with move_engram, passing the engram's own current path as destination and permalink \"path\": the permalink becomes the path's own and every reference to the engram is rewritten with it. The new address breaks bookmarks outside Crystalline, so ask first. When the custom permalink is deliberate, acknowledge with evolve_ack V109; the acknowledgment holds until the permalink or the path changes.",
    },
    RuleInfo {
        id: "V110",
        family: Family::Structure,
        base: 40,
        summary: "domain spelled by a local-only name",
        instruction: "The link's domain prefix is a name only this machine uses - a local config key or a machine-local alias - rather than the domain's canonical name. Rewrite it with edit_engram operation find_replace, find_text the link as written and content the same link with the prefix replaced by the domain's canonical name, so the reference reads the same on every machine that has this domain. While a MANIFEST rename of that domain waits for a person, the finding is judgment: leave the link, because the person finishes the rename in Fluid or with crystalline doctor --fix, or keeps the links as they are.",
    },
    RuleInfo {
        id: "V111",
        family: Family::Structure,
        base: 40,
        summary: "ingested without resource",
        instruction: "An ingestion record names this engram as knowledge it fed, or the engram declares ingested_from, but it carries no resource, so an answer from it cannot say where the knowledge came from. Read the record and the source, then set resource to the most specific location it was distilled from with edit_engram set_frontmatter key resource: the page, or for a git source the file at the ingested commit (https://github.com/org/repo/blob/sha/path). Set source_date too where the source has one. Guessing a location writes a false citation, so ask first. When no single location fits, acknowledge with evolve_ack V111.",
    },
    RuleInfo {
        id: "V112",
        family: Family::Structure,
        base: 40,
        summary: "sibling folders with close names",
        instruction: "Two sibling folders carry names that read as one topic (atlas and atlas-work, note and notes, Plan_View and plan-view), usually two captures that each started a folder of their own, so a build_context glob on either folder misses half the topic. Read both. If they hold one topic, move the engrams of the smaller folder into the other with move_engram, which rewrites every reference, and keep one folder. If the topics differ, acknowledge with evolve_ack V112; the acknowledgment holds while both folder names stay the same.",
    },
    RuleInfo {
        id: "V201",
        family: Family::Redundancy,
        base: 80,
        summary: "near-duplicate content",
        instruction: "Several engrams say close to the same thing. Read them all, merge into the richest one, then supersede or delete the others after repointing every inbound link. Detection is lexical, so a pure paraphrase will not appear here.",
    },
    RuleInfo {
        id: "V202",
        family: Family::Redundancy,
        base: 55,
        summary: "near-duplicate title",
        instruction: "Two engrams in one domain carry near-identical titles, which makes both link resolution and recall ambiguous. Merge them or retitle for genuine disambiguation.",
    },
    RuleInfo {
        id: "V203",
        family: Family::Redundancy,
        base: 30,
        summary: "tag drift",
        instruction: "One concept is spelled several ways in the tag vocabulary. Hand the user the exact merge command and let them run it. Never bulk-rewrite tags across engrams.",
    },
    RuleInfo {
        id: "V301",
        family: Family::Meaning,
        base: 75,
        summary: "semantic twins",
        instruction: "These two current engrams say close to the same thing by meaning though their wording differs. Similarity is not a contradiction: V302 names a possible contradiction the model read; V301 still only says two engrams are about the same thing. Read both. If one owns the topic, merge into it and supersede the other after repointing every inbound link. If they disagree on a fact, reconcile per the capture skill's falsification test. If they are genuinely distinct, link them and acknowledge with evolve_ack V301 so the finding stops.",
    },
    RuleInfo {
        id: "V302",
        family: Family::Meaning,
        base: 85,
        summary: "possible contradiction",
        instruction: "The model read these two observations as contradicting each other. It can be wrong, and it cannot see dates. Read both engrams. If one is false going forward, supersede it per the capture skill's falsification test. If both held in different periods, the newer engram supersedes the older one: set the older one's valid_to to the real date, its status to superseded and the supersedes and superseded_by pair; closing the window alone leaves it reading as current, which V001 then reports. If only one line is stale and the rest of that engram still holds, correct the line instead. If they do not contradict, acknowledge it with edit_engram set_frontmatter evolve_ack 'V302 <note>' and it stays silent for these two lines. After a supersede, V010 may name the line the retirement dropped; acknowledge it there when the drop is intended.",
    },
];

/// The catalog entry for a rule id, or `None` when the id is unknown.
pub fn rule_info(id: &str) -> Option<&'static RuleInfo> {
    RULES.iter().find(|r| r.id == id)
}

/// The separator a scope joins its parts with. A scope is stored in an engram's
/// frontmatter and compared as one string, never rendered as a table cell, so
/// it uses the ordinary comma rather than the semicolon the evidence columns
/// avoid commas for.
const SCOPE_SEPARATOR: &str = ", ";

/// Whether `rule` is acknowledged **per pair** rather than per engram.
///
/// `V112`, `V301` and `V302` are the three, and the distinction is about what an
/// acknowledgment answers for rather than about how often a rule fires. Every
/// other rule's acknowledgment is the engram's answer about that rule:
/// re-acknowledging replaces the entry, and an entry whose scope no longer
/// matches is that answer gone stale, which is what `apply_acknowledgments`
/// reports. That holds even where such a rule fires more than once on one
/// engram, as `V103` does over the three [`RECIPROCAL_PAIRS`]: those findings
/// share the one answer, so acknowledging the second replaces the first and
/// leaves the other marked stale wearing its note. An engram that twins two
/// others carries two `V301` findings, and one whose lines read as
/// contradicting two others' carries two `V302` findings; neither is an
/// answer about the engram, so those acknowledgments are stored per pair (a
/// twin pair, or a pair of observation lines) and a pair with no entry of its
/// own is a plain finding rather than a stale one - nobody has answered it
/// yet. A `V112` acknowledgment answers a pair of folders: one folder close
/// to two siblings anchors two findings on one engram, and each pair keeps
/// its own entry.
///
/// Read by the sweep here and by the engine's `evolve_ack` write path, which
/// keys its entries the same way. One predicate, so the two cannot drift.
pub fn is_pair_scoped(rule: &str) -> bool {
    rule.eq_ignore_ascii_case("V301")
        || rule.eq_ignore_ascii_case("V302")
        || rule.eq_ignore_ascii_case("V112")
}

/// The stable discriminator for a finding: the evidence an acknowledgment was
/// given for, in a form that survives an unrelated edit and changes the moment
/// the evidence does.
///
/// One match for the whole catalog, deliberately. The rules that carry a scope
/// pass their material in and this decides the shape:
///
/// - `V010` (the normalized text of the observations that survive nowhere),
///   `V101` (the retired targets), `V102` (the unresolved targets), `V103` (the
///   counterparts), `V107` (the missing attachment paths), `V112` (the two
///   folder paths), `V201` (the cluster
///   members), `V202` (the colliding titles) and `V301` (the twin pair) are
///   **sets**, so the parts are sorted and deduplicated before joining:
///   reordering the links in a body must not re-raise an acknowledged finding,
///   while a new member must;
/// - `V007` and `V008` name **one attachment path**, and `V110` names **one
///   spelling**, so the first part is the whole scope: two different
///   local-only spellings on one engram are acknowledged separately, and
///   acknowledging one leaves an ack for the other reading as stale rather
///   than silently covering it;
/// - `V109` names **a pair**, the permalink and the file path in that order:
///   an acknowledgment of a deliberate custom permalink holds exactly as long
///   as neither changes, and re-filing the engram or renaming the permalink
///   asks the question again;
/// - `V302` names **a pair of lines**: the two engram addresses, lower first,
///   then the hash of each one's line in the same order. Joined as given and
///   never sorted, so each hash stays beside its engram and two swapped lines
///   are a different scope;
/// - every other rule's identity is just (engram, rule) - the plain temporal
///   rules, orphans, stubs, size, tag drift and the anchorless orphaned
///   attachment - and carries an empty scope, which matches whatever the engram
///   looks like next time.
fn scope_for(rule: &str, mut parts: Vec<String>) -> String {
    match rule {
        "V010" | "V101" | "V102" | "V103" | "V107" | "V112" | "V201" | "V202" | "V301" => {
            parts.sort();
            parts.dedup();
            parts.join(SCOPE_SEPARATOR)
        }
        "V007" | "V008" | "V110" => parts.into_iter().next().unwrap_or_default(),
        "V109" | "V302" => parts.join(SCOPE_SEPARATOR),
        _ => String::new(),
    }
}

// ---------------------------------------------------------------------------
// Input
// ---------------------------------------------------------------------------

/// One acknowledgment read off an engram's `evolve_ack` frontmatter: somebody
/// looked at a finding, ruled it intentional and said so in the engram itself.
///
/// The stamp the file also carries (`by` and `at`) is deliberately absent: the
/// detectors decide whether an acknowledgment still matches, never who wrote it
/// or when, and leaving provenance out of the fact keeps that honest.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AckEntry {
    /// The rule id the acknowledgment silences, for example `V101`.
    pub rule: String,
    /// The evidence it was given for, as `scope_for` renders it. `None` is
    /// the generous fallback a hand-written entry gets: it matches whatever the
    /// finding's scope turns out to be.
    pub scope: Option<String>,
    /// Why it is intentional, in the acknowledger's own words.
    pub note: Option<String>,
}

/// How many findings acknowledgments suppressed on one run, whole and per
/// family, so a sweep never silently shrinks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct AckCounts {
    /// Every suppressed finding.
    pub total: usize,
    /// Suppressed `V0xx` findings.
    pub temporal: usize,
    /// Suppressed `V1xx` findings.
    pub structure: usize,
    /// Suppressed `V2xx` findings.
    pub redundancy: usize,
    /// Suppressed `V3xx` findings.
    pub meaning: usize,
}

impl AckCounts {
    /// Count one suppressed finding of `family`.
    fn add(&mut self, family: Family) {
        self.total += 1;
        match family {
            Family::Temporal => self.temporal += 1,
            Family::Structure => self.structure += 1,
            Family::Redundancy => self.redundancy += 1,
            Family::Meaning => self.meaning += 1,
        }
    }
}

/// One observation bullet as `V010` reads it: where it sits and what it says.
///
/// The text is the parser's own [`crystalline_core::Observation::content`],
/// which already has the `[category]` token and the trailing `#tags` taken off,
/// so the rule compares what the bullet asserts rather than how it was
/// decorated. Normalizing is the detector's job, not the assembler's, so the
/// fact stays the verbatim line a reader would recognize.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactObservation {
    /// The one-based line in the source file, the number `read_engram` reports
    /// and `split_engram` accepts.
    pub line: usize,
    /// The observation's content, tags and category already stripped.
    pub text: String,
}

/// Everything the rules read about one engram, resolved once by the engine so
/// no detector ever touches a store or a file.
///
/// The engine builds this from the parsed engram plus graph data. Two notes
/// bind that assembly:
///
/// - the temporal fields are the **effective** values, read through the
///   frontmatter accessors that fold the legacy spellings (`written_at`,
///   `stale_on`, `latest_verified`), never the raw keys;
/// - [`EngramFacts::inbound`] and [`EngramFacts::outbound`] are whole-index
///   resolved degrees, not degrees within whatever graph slice accompanies
///   them, so chunking the slice never turns a linked engram into an orphan.
#[derive(Debug, Clone, PartialEq)]
pub struct EngramFacts {
    /// The engram's index id, the key every graph edge speaks in.
    pub id: EngramId,
    /// The domain the engram lives in.
    pub domain: String,
    /// The domain-relative permalink.
    pub permalink: String,
    /// The title.
    pub title: String,
    /// The domain-relative file path, for a human pointing an editor at it.
    pub path: String,
    /// Whose row this fact was assembled from: the empty string for the base
    /// row - the engram as the domain's files or its database hold it - and an
    /// actor key for that actor's own draft of the same path.
    ///
    /// No rule reads it as a condition today. It is here so a fact says which
    /// dimension it came out of, which is what the `V301` path skip below is
    /// about and what the contradiction scorer will need when it pairs an
    /// actor's drafts against the engrams they are drafts of.
    pub actor: String,
    /// The exact frontmatter `status`, lowercased.
    pub status: String,
    /// The frontmatter `type`, lowercased.
    pub engram_type: String,
    /// The skill name when this is a `type: skill` engram whose `name` is a
    /// string. A skill engram owns its whole asset folder, so `V108` and
    /// `V007` leave the files under it alone while the engram exists.
    pub skill_name: Option<String>,
    /// The tags in use on this engram.
    pub tags: Vec<String>,
    /// The raw `salience` frontmatter value, `None` when absent. Feeds the
    /// ranking boost only.
    pub salience: Option<f64>,
    /// `recorded_at`, the date every age comparison uses. An engram without one
    /// has no knowable age and is never flagged for being old.
    pub recorded_at: Option<Day>,
    /// Start of the validity window. Absent means always valid, and absence is
    /// never itself a finding.
    pub valid_from: Option<Day>,
    /// End of the validity window. Absent means valid forever, and absence is
    /// never itself a finding.
    pub valid_to: Option<Day>,
    /// The effective staleness date: `stale_after`, falling back to the legacy
    /// `review_after`.
    pub stale_on: Option<Day>,
    /// The date of the newest verification, from the `verified` trail or the
    /// legacy `last_verified` date.
    pub verified_on: Option<Day>,
    /// The body text, frontmatter excluded.
    pub body: String,
    /// The engram's top-level observation bullets, in file order. `V010`
    /// reads them for its own purpose; `V105` also sums their stripped text
    /// as a floor on what a granularity split can save, since no split moves
    /// a bullet somewhere smaller. Every other rule that looks at content
    /// looks at [`EngramFacts::body`].
    pub observations: Vec<FactObservation>,
    /// The approximate token count, `body.chars() / 4`, the same estimate
    /// verify's `Q002` uses.
    pub tokens: usize,
    /// The resolved token budget for this engram: a per-file override, then the
    /// domain default, then [`DEFAULT_TOKEN_BUDGET`]. `0` disables `V105`.
    pub token_budget: usize,
    /// Resolved inbound edge count across the whole index.
    pub inbound: usize,
    /// Resolved outbound edge count across the whole index.
    pub outbound: usize,
    /// The verbatim `generated.by` frontmatter actor, `None` for an engram
    /// captured before write provenance was recorded or imported from
    /// somewhere that never wrote it. Absence fails quiet everywhere: no rule
    /// treats an unknown author as a finding.
    pub generated_by: Option<String>,
    /// The `assets/` path the engram's `analyzes` frontmatter key claims, with
    /// the reserved folder segment already folded to its canonical spelling.
    /// Setting it is the agent's act of saying "I read this file and this
    /// engram is what it teaches".
    pub analyzes: Option<String>,
    /// The `analyzed_hash` frontmatter key: the attachment's sha256 as it was
    /// when the engram captured it. Absent means the claim never recorded a
    /// hash, which `V008` reads as nothing to compare rather than as a change.
    pub analyzed_hash: Option<String>,
    /// The `resource` frontmatter key: the location the knowledge was taken
    /// from, trimmed, `None` when absent or blank. `V111` reads it.
    pub resource: Option<String>,
    /// The distinct `assets/` paths the body links to, from
    /// `crystalline_core::find_asset_refs`: fenced code skipped, fragments
    /// stripped, in order of first appearance.
    pub asset_refs: Vec<String>,
    /// The `evolve_ack` entries the engram carries: the findings somebody ruled
    /// intentional. Malformed entries never reach here - the engine skips them
    /// rather than failing a sweep over a hand-edited line.
    pub acks: Vec<AckEntry>,
    /// The embedding of the engram's first chunk for the active model, when
    /// one is stored. `None` keeps the engram out of `V301` and nothing else;
    /// the engine leaves it `None` when no provider is installed.
    pub lead_vector: Option<Vec<f32>>,
}

impl EngramFacts {
    /// A minimal fact set: a stable engram with no dates, no tags, no body and
    /// the default token budget. The engine overwrites the fields it knows and
    /// the tests build fixtures from it.
    pub fn new(
        id: EngramId,
        domain: impl Into<String>,
        permalink: impl Into<String>,
    ) -> EngramFacts {
        let permalink = permalink.into();
        EngramFacts {
            id,
            domain: domain.into(),
            title: permalink.clone(),
            path: format!("{permalink}.md"),
            permalink,
            actor: String::new(),
            status: "stable".to_string(),
            engram_type: "engram".to_string(),
            skill_name: None,
            tags: Vec::new(),
            salience: None,
            recorded_at: None,
            valid_from: None,
            valid_to: None,
            stale_on: None,
            verified_on: None,
            body: String::new(),
            observations: Vec::new(),
            tokens: 0,
            token_budget: DEFAULT_TOKEN_BUDGET,
            inbound: 0,
            outbound: 0,
            generated_by: None,
            analyzes: None,
            analyzed_hash: None,
            resource: None,
            asset_refs: Vec::new(),
            acks: Vec::new(),
            lead_vector: None,
        }
    }

    /// Whether `generated.by` names a person (`human:<name>`, the OKF actor
    /// convention). Absence is never itself a finding. The prefix is taken with
    /// `get`, so an actor whose sixth byte lands inside a multi-byte character
    /// simply does not match instead of panicking.
    pub fn is_human_authored(&self) -> bool {
        self.generated_by
            .as_deref()
            .and_then(|by| by.get(..6))
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("human:"))
    }

    /// Whether the status says this is what holds now.
    pub fn is_current(&self) -> bool {
        is_current_status(&self.status)
    }

    /// Whether the status says the knowledge has been retired. Retirement is
    /// terminal: only `V004` ever speaks about a retired engram.
    pub fn is_retired(&self) -> bool {
        is_retired_status(&self.status)
    }

    /// Whether the status says the knowledge was never asserted in the first
    /// place, which exempts it from the lifecycle rules. Core's tentative
    /// check ([`crystalline_core::is_tentative_status`]), so case is ignored.
    pub fn is_speculative(&self) -> bool {
        crystalline_core::is_tentative_status(&self.status)
    }

    /// Days between `recorded_at` and `today`, or `None` when the engram
    /// records no date to measure from.
    pub fn age_days(&self, today: Day) -> Option<i64> {
        self.recorded_at.map(|d| d.days_until(today))
    }

    /// The `domain/permalink` address, the form findings cite.
    pub fn address(&self) -> String {
        format!("{}/{}", self.domain, self.permalink)
    }
}

/// A reference whose domain prefix is one of the spellings a caller asked
/// about: the input of the finding that flags a link spelled with a name only
/// this machine uses. The store fills it from
/// [`crate::ReadStore::spelled_references`], base rows only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpelledRef {
    /// The engram the reference was written in.
    pub from: EngramId,
    /// The one-based line the reference sits on (0 when the parser had none).
    pub line: usize,
    /// The domain prefix as written: one of the spellings asked about.
    pub spelling: String,
    /// The bracket text exactly as it was written, colon and all.
    pub raw: String,
    /// The display text of a `[[target|text]]` reference, `None` without one.
    pub alias: Option<String>,
    /// The target with its `#heading` as the parse read it before the
    /// fragment split, `None` when nothing was split off.
    pub whole: Option<String>,
}

impl SpelledRef {
    /// The bracket text before any `|`, as the file holds it: [`SpelledRef::raw`]
    /// with its `#heading` put back.
    pub fn written(&self) -> String {
        let target = self.raw.split_once(':').map_or("", |(_, rest)| rest.trim());
        with_fragment(&self.raw, target, self.whole.as_deref())
    }
}

/// `raw`, which ends in the split `target`, with the `#heading` of `whole`
/// (the target as it read before the split) put back after it: the target
/// part of the bracket text as the file holds it, trimmed. `raw` unchanged
/// when nothing was split off.
fn with_fragment(raw: &str, target: &str, whole: Option<&str>) -> String {
    match whole.and_then(|whole| whole.strip_prefix(target)) {
        Some(tail) if raw.ends_with(target) => format!("{raw}{tail}"),
        _ => raw.to_string(),
    }
}

/// A reference that names a target the index could not resolve: the `V102`
/// input. The engine fills this from the store's unresolved-reference query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedRef {
    /// The engram the reference was written in.
    pub from: EngramId,
    /// The relation type, or `links_to` for a prose wikilink.
    pub rel_type: String,
    /// Whether the reference is a relation bullet or a prose wikilink.
    pub kind: EdgeKind,
    /// The `[[domain:Target]]` prefix as written, when the reference carried
    /// one.
    pub target_domain: Option<String>,
    /// The target text exactly as written inside the brackets. Findings quote
    /// it verbatim so a repair never has to guess the string to replace.
    pub target: String,
    /// The bracket text exactly as it was written, colon and all. What the
    /// resolver falls back to when the prefix names no registered domain, so
    /// V102's repair can be scored against the same string the resolver read.
    pub raw: String,
    /// The display text of a `[[target|text]]` reference, `None` without one.
    /// A repair quotes it on both sides, so its left side is the text the file
    /// holds and following it keeps the author's words.
    pub alias: Option<String>,
    /// The target with its `#heading` as the parse read it before the
    /// fragment split, `None` when nothing was split off. A finding quotes the
    /// link with it.
    pub whole: Option<String>,
    /// The one-based line the reference sits on, when known.
    pub line: Option<usize>,
}

impl UnresolvedRef {
    /// The bracket text before any `|`, as the file holds it: [`UnresolvedRef::raw`]
    /// with its `#heading` put back, or the split target with it for a row
    /// written before `to_raw` existed.
    pub fn written(&self) -> String {
        let raw = if self.raw.is_empty() {
            self.target.as_str()
        } else {
            self.raw.as_str()
        };
        with_fragment(raw, &self.target, self.whole.as_deref())
    }

    /// The target with its `#heading`, without a domain prefix: what a
    /// finding names the link by.
    pub fn named(&self) -> &str {
        self.whole.as_deref().unwrap_or(&self.target)
    }
}

/// Every threshold the sweep uses, so a caller can tune a run without editing
/// the catalog. [`SweepOptions::default`] carries the documented constants.
#[derive(Debug, Clone, PartialEq)]
pub struct SweepOptions {
    /// See [`DEFAULT_MIN_AGE_DAYS`].
    pub min_age_days: i64,
    /// See [`ORPHAN_MIN_AGE_DAYS`].
    pub orphan_min_age_days: i64,
    /// See [`DUP_THRESHOLD`].
    pub dup_threshold: f64,
    /// See [`MIN_DUP_BODY_CHARS`].
    pub min_dup_body_chars: usize,
    /// See [`ORPHAN_DENSITY_GATE`].
    pub orphan_density_gate: f64,
    /// See [`V003_CAP`].
    pub v003_cap: usize,
    /// See [`MAX_BUCKET`].
    pub max_bucket: usize,
    /// See [`MAX_CANDIDATE_PAIRS`].
    pub max_candidate_pairs: usize,
    /// See [`MINHASH_HASHES`].
    pub minhash_hashes: usize,
    /// See [`MINHASH_BANDS`]. `minhash_bands * minhash_rows` should equal
    /// `minhash_hashes`; a shorter product simply leaves the tail of the
    /// signature out of blocking.
    pub minhash_bands: usize,
    /// See [`MINHASH_BAND_ROWS`].
    pub minhash_rows: usize,
    /// See [`SHARE_STALE_DAYS`].
    pub share_stale_days: i64,
    /// See [`TWIN_THRESHOLD`].
    pub twin_threshold: f64,
    /// See [`MAX_TWIN_VECTORS`].
    pub max_twin_vectors: usize,
    /// See [`MAX_GPU_TWIN_VECTORS`]. Read only with the `gpu-twins` feature.
    pub gpu_max_twin_vectors: usize,
    /// See [`MAX_TWIN_PAIRS`]. Keep it above `max_twin_findings`: it bounds
    /// what the pass retains, and the `V201` suppression eats into that
    /// afterwards.
    pub max_twin_pairs: usize,
    /// See [`MAX_TWIN_FINDINGS`].
    pub max_twin_findings: usize,
    /// The `V302` finding line for the aggregated score: the configured
    /// model's `threshold` from the NLI table.
    pub contradiction_threshold: f32,
    /// See [`ORDER_AGGREGATION`].
    pub order_aggregation: OrderAggregation,
    /// See [`MAX_CONTRADICTION_FINDINGS`].
    pub max_contradiction_findings: usize,
}

impl Default for SweepOptions {
    fn default() -> SweepOptions {
        SweepOptions {
            min_age_days: DEFAULT_MIN_AGE_DAYS,
            orphan_min_age_days: ORPHAN_MIN_AGE_DAYS,
            dup_threshold: DUP_THRESHOLD,
            min_dup_body_chars: MIN_DUP_BODY_CHARS,
            orphan_density_gate: ORPHAN_DENSITY_GATE,
            v003_cap: V003_CAP,
            max_bucket: MAX_BUCKET,
            max_candidate_pairs: MAX_CANDIDATE_PAIRS,
            minhash_hashes: MINHASH_HASHES,
            minhash_bands: MINHASH_BANDS,
            minhash_rows: MINHASH_BAND_ROWS,
            share_stale_days: SHARE_STALE_DAYS,
            twin_threshold: TWIN_THRESHOLD,
            max_twin_vectors: MAX_TWIN_VECTORS,
            gpu_max_twin_vectors: MAX_GPU_TWIN_VECTORS,
            max_twin_pairs: MAX_TWIN_PAIRS,
            max_twin_findings: MAX_TWIN_FINDINGS,
            contradiction_threshold: crate::nli::NLI_MODELS[0].threshold,
            order_aggregation: ORDER_AGGREGATION,
            max_contradiction_findings: MAX_CONTRADICTION_FINDINGS,
        }
    }
}

/// What a domain owes its team origin, assembled by the caller because it is
/// the one sweep fact that lives in the working tree rather than in the index.
///
/// A domain with no origin has none of this ([`SweepInput::share`] stays
/// `None`) and `V009` never speaks about it: there is nowhere to share to, so
/// unshared is not a state it can be in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShareFacts {
    /// How many SUBSTANTIVE changes stand between the working tree and the
    /// base snapshot - knowledge somebody wrote, never a regenerated folder
    /// listing. The assembler applies that filter, so a delta made only of
    /// listings arrives here as zero and `V009` stays quiet on it.
    pub unshared: usize,
    /// The date the oldest of those changes was last written, from the file's
    /// own mtime. `None` when no changed file has one to read - a delta made
    /// only of deletions, or a tree this process could not stat - and the rule
    /// then stays quiet rather than guessing an age.
    pub oldest_change: Option<Day>,
}

/// One domain's assembled sweep input.
///
/// Scoped to a single domain because two rules are domain-relative: `V104`'s
/// density gate measures one domain's link density and `V202` only calls a
/// title collision within one domain. An unscoped sweep runs this once per
/// domain, which also bounds memory.
#[derive(Debug, Clone, PartialEq)]
pub struct SweepInput {
    /// The domain being swept.
    pub domain: String,
    /// The date every temporal rule compares against. Passed in rather than
    /// read from the clock so a run is reproducible and testable.
    pub today: Day,
    /// The engrams in scope. Findings only ever attach to one of these.
    pub engrams: Vec<EngramFacts>,
    /// The resolved graph around them. Nodes may include targets in other
    /// domains, which is how a cross-domain reference gets a status.
    pub graph: GraphSlice,
    /// References whose target did not resolve.
    pub unresolved: Vec<UnresolvedRef>,
    /// The domain's tag vocabulary, for `V203`.
    pub tags: Vec<TagCount>,
    /// The declared tag aliases, folded out before clustering so a pair an
    /// alias already explains is not reported again.
    pub tag_aliases: Vec<TagAlias>,
    /// Every registered domain name. `V102` uses it to tell an unregistered
    /// target domain apart from a target that simply does not exist.
    pub known_domains: Vec<String>,
    /// Every `(spelling, canonical name)` pair the engine's name table would
    /// rewrite on write - the same set [`crystalline_core::names::NameTable::normalize`] answers
    /// `Some` for, one entry per spelling. A spelling that is already
    /// canonical, resolves nowhere, or is shadowed or contested is never in
    /// here, and neither is one that resolves to a domain hidden from the
    /// acting scope: the engine builds this list the way it builds
    /// `known_domains`, filtered before the sweep ever sees it, so `V110`
    /// never names a hidden domain's canonical name. Empty on a machine
    /// where every domain's local name already is its canonical one.
    pub respell: Vec<(String, String)>,
    /// The spellings among [`SweepInput::respell`] whose domain's MANIFEST
    /// rename still waits for a person's answer on this instance. A link
    /// spelled with one is that person's to respell (they finish the rename
    /// or keep the links), so `V110` speaks about it as judgment.
    pub renames_asked: Vec<String>,
    /// This domain's own references whose written prefix is one of
    /// [`SweepInput::respell`]'s spellings, base rows only, from
    /// [`crate::ReadStore::spelled_references`]. `V110`'s whole input: a
    /// reference here names a domain by a name only this machine uses, and
    /// `respell` says what its canonical name is.
    pub spelled_refs: Vec<SpelledRef>,
    /// Every attachment the domain holds, metadata only. The attachment rules
    /// compare this list against what the engrams reference and claim, in both
    /// directions.
    pub attachments: Vec<AttachmentRow>,
    /// Attachment paths the domain's own rows reference or claim at the paths
    /// the facts above no longer speak for: what an actor is drafting, and
    /// what they have drafted a deletion of. Empty for a sweep that is nobody's
    /// in particular, where the facts already carry every reference the domain
    /// holds.
    ///
    /// Read by `V108` alone, and that is the whole of the asymmetry: an
    /// attachment is shared state and deleting one is a shared act, so "does
    /// anything reference this file" is asked of the union - what this reader
    /// sees plus what the domain still holds - or one author's unreviewed edit
    /// becomes an argument for deleting a file the reviewed text still shows.
    /// `V107`, which is about a reference pointing at nothing, stays the
    /// reader's own: that one is about their text, not about the file.
    pub shadowed_asset_refs: Vec<String>,
    /// The skill names of the domain's own skill engrams at the paths this
    /// sweep's facts replaced or removed, the skill-folder twin of
    /// [`SweepInput::shadowed_asset_refs`]: a draft that renames, retypes or
    /// deletes a base skill engram must not make the team's folder look
    /// ownerless. Empty unless the listing was shadowed.
    pub shadowed_skill_names: Vec<String>,
    /// What this domain owes its team origin, or `None` for a domain with no
    /// origin (and for one whose origin state could not be read, which is the
    /// same thing as far as a detector is concerned: nothing is known to be
    /// unshared).
    pub share: Option<ShareFacts>,
    /// The stored contradiction rows for the configured NLI model, `V302`'s
    /// input. Empty when the check is off, which keeps the rule silent.
    pub contradictions: Vec<ContradictionRow>,
    /// The short id of the model the rows came from, for the evidence.
    pub contradiction_model: String,
    /// No walk of the daemon's has counted the domain as it stands now (a
    /// write since the last walk, or a process that never walked), so the
    /// counts below are unknown rather than zero. A truncation line of its
    /// own: an unknown count never reads as a clean domain.
    pub contradictions_uncounted: bool,
    /// The configured model could not be loaded and the daemon waits for the
    /// setting to be set again, so the lines above name that and point at
    /// `status` and `doctor` rather than promise a pass that will not run.
    pub contradiction_model_unavailable: bool,
    /// The daemon serves read-only and refuses a set setting, so the line for
    /// an unavailable model names a restart as the one way to retry.
    pub contradiction_read_only: bool,
    /// Related pairs the daemon has not scored yet; a non-zero count is a
    /// truncation line, so a quiet `V302` never reads as a clean domain.
    pub contradictions_pending: usize,
    /// The domain's MANIFEST says `reflection: on`. While engrams still sit
    /// under `reflections/` the switch is pending and `V112` leaves
    /// that root folder out of every pair, so it never advises moving
    /// engrams into the folder the switch waits on to empty.
    pub reflection_pending: bool,
    /// The related pairs reached the per-domain cap, so the least related are
    /// never scored.
    pub contradiction_candidates_capped: bool,
    /// Current engrams with observations that have no lead vector yet: they
    /// can take part in a related pair once embedded, so a non-zero count is
    /// a truncation line too (lesson 37: partial coverage never reads as a
    /// clean domain).
    pub contradiction_unembedded: usize,
    /// How many lead vectors the candidate walk met when the scope is over
    /// [`SweepOptions::max_twin_vectors`] and nothing was compared, reported
    /// the way `V301` reports its own skip. `None` when the walk ran.
    pub contradiction_vectors_capped: Option<usize>,
    /// The embedding model id when it has no measured line-similarity floor:
    /// `V302` does not run and one truncation line says why.
    pub contradiction_no_line_floor: Option<String>,
    /// Return the findings acknowledgments suppressed anyway, each marked
    /// [`Finding::acknowledged`] with the scope and note that silenced it. An
    /// audit view: the queue a run hands out drops them.
    pub include_acknowledged: bool,
    /// The thresholds for this run.
    pub options: SweepOptions,
}

impl SweepInput {
    /// An empty input for `domain` evaluated as of `today`, with default
    /// options.
    pub fn new(domain: impl Into<String>, today: Day) -> SweepInput {
        SweepInput {
            domain: domain.into(),
            today,
            engrams: Vec::new(),
            graph: GraphSlice::default(),
            unresolved: Vec::new(),
            tags: Vec::new(),
            tag_aliases: Vec::new(),
            known_domains: Vec::new(),
            respell: Vec::new(),
            renames_asked: Vec::new(),
            spelled_refs: Vec::new(),
            attachments: Vec::new(),
            shadowed_asset_refs: Vec::new(),
            shadowed_skill_names: Vec::new(),
            share: None,
            contradictions: Vec::new(),
            contradiction_model: String::new(),
            contradictions_uncounted: false,
            contradiction_model_unavailable: false,
            contradiction_read_only: false,
            contradictions_pending: 0,
            reflection_pending: false,
            contradiction_candidates_capped: false,
            contradiction_unembedded: 0,
            contradiction_vectors_capped: None,
            contradiction_no_line_floor: None,
            include_acknowledged: false,
            options: SweepOptions::default(),
        }
    }
}

// ---------------------------------------------------------------------------
// Output
// ---------------------------------------------------------------------------

/// One item in the queue: what is wrong, on what evidence and what to do.
///
/// Every text field is a flat scalar so the whole queue renders as one tabular
/// block. The fields avoid commas by convention and separate list items with
/// semicolons, which keeps the rendered cells unquoted and cheap.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Finding {
    /// The rule id, for example `V005`.
    pub rule: &'static str,
    /// The family the rule belongs to.
    pub family: Family,
    /// The ranked priority, 0 to 100. See [`priority`].
    pub priority: u8,
    /// How much authority acting on this needs.
    pub class: Class,
    /// The domain the finding is about.
    pub domain: String,
    /// The engram the finding attaches to. Empty for a domain-level finding
    /// such as `V203`, which is about the vocabulary rather than one engram.
    pub permalink: String,
    /// The engram title. Empty alongside an empty permalink.
    pub title: String,
    /// The one-based line the finding points at, when it has one.
    pub line: Option<usize>,
    /// What is wrong, in one clause.
    pub finding: String,
    /// The facts the rule fired on, so the reader can check the call without
    /// opening the file.
    pub evidence: String,
    /// The one variable piece of the fix: the field assignment, the verbatim
    /// link text or the exact command. The prose instruction usually lives
    /// once per rule in [`RuleInfo::instruction`] rather than being repeated
    /// here; a rule whose remedy differs by case (`V105`) instead puts the
    /// case's own sentence here and leaves `instruction` as the frame that
    /// says a row's own fix names which one applies.
    pub fix: String,
    /// The evidence discriminator an acknowledgment is matched against, per
    /// `scope_for`. It exists so an acknowledgment can hold while the
    /// evidence holds.
    ///
    /// Skipped by the derived serialization, and rendered as a column by one
    /// surface only: the queue row of a [pair-scoped](is_pair_scoped) rule,
    /// where it is what tells two findings on one engram apart and so what a
    /// caller sends back to acknowledge the one it read. Every other rule
    /// answers for its engram alone, so its scope stays the internal
    /// discriminator it always was.
    #[serde(skip)]
    pub scope: String,
    /// An acknowledgment matched and this finding is only here because the
    /// caller asked for the suppressed ones.
    pub acknowledged: bool,
    /// An acknowledgment for this rule exists on the engram but was given for
    /// different evidence, so it no longer matches. The finding is returned as
    /// usual: an acknowledgment that stopped applying is worth saying out loud
    /// rather than pretending it never happened.
    pub ack_stale: bool,
    /// The note the matching or stale acknowledgment carries, when it has one.
    pub ack_note: Option<String>,
    /// The evidence the matching or stale acknowledgment was **given for**,
    /// which is a different thing from [`Finding::scope`]: on a stale row the
    /// two disagree, and that disagreement is the whole story ("acknowledged
    /// for this, firing on that"). `None` when no acknowledgment spoke to this
    /// finding, or when the one that did carries no scope and so acknowledged
    /// nothing in particular.
    pub ack_scope: Option<String>,
    /// The other engram of a pair finding. `V302` fills it; every other rule
    /// leaves `None`. Skipped by the derived serialization: the engine renders
    /// it as flat queue columns.
    #[serde(skip)]
    pub counterpart: Option<Counterpart>,
}

/// The other engram of a `V302` finding, flat, so a renderer can link it and
/// show the score without parsing the evidence column.
#[derive(Debug, Clone, PartialEq)]
pub struct Counterpart {
    /// The other engram's permalink, in the finding's own domain.
    pub permalink: String,
    /// Its title.
    pub title: String,
    /// The one-based line of its observation.
    pub line: usize,
    /// The aggregated contradiction probability, rounded to two decimals:
    /// the same number the finding's text quotes.
    pub probability: f64,
    /// The line similarity of the evidence pair, rounded to two decimals.
    pub similarity: f64,
    /// The anchor engram's line, cut to about 200 characters.
    pub anchor_text: String,
    /// The other engram's line, cut the same way.
    pub text: String,
    /// The other standing, unacknowledged line pairs of the same two engrams
    /// at or above the finding line.
    pub more_line_pairs: usize,
}

impl Finding {
    /// A finding about `fact`, with family and base priority taken from the
    /// catalog and the ranking boosts already applied.
    fn about(rule: &'static str, fact: &EngramFacts) -> Finding {
        let info = rule_info(rule).expect("every emitted rule is in the catalog");
        Finding {
            rule: info.id,
            family: info.family,
            priority: priority(
                info.base,
                fact.salience,
                fact.inbound,
                fact.is_human_authored(),
            ),
            class: Class::Judgment,
            domain: fact.domain.clone(),
            permalink: fact.permalink.clone(),
            title: fact.title.clone(),
            line: None,
            finding: String::new(),
            evidence: String::new(),
            fix: String::new(),
            scope: String::new(),
            acknowledged: false,
            ack_stale: false,
            ack_note: None,
            ack_scope: None,
            counterpart: None,
        }
    }

    /// A finding about a domain rather than an engram: no permalink, no title
    /// and no ranking boost to draw on.
    fn about_domain(rule: &'static str, domain: &str) -> Finding {
        let info = rule_info(rule).expect("every emitted rule is in the catalog");
        Finding {
            rule: info.id,
            family: info.family,
            priority: priority(info.base, None, 0, false),
            class: Class::Judgment,
            domain: domain.to_string(),
            permalink: String::new(),
            title: String::new(),
            line: None,
            finding: String::new(),
            evidence: String::new(),
            fix: String::new(),
            scope: String::new(),
            acknowledged: false,
            ack_stale: false,
            ack_note: None,
            ack_scope: None,
            counterpart: None,
        }
    }

    /// A finding about an attachment rather than an engram: the path is the
    /// subject and the permalink stays empty, because no engram is the thing
    /// the reader has to open. Fabricating one would be a link to knowledge
    /// that does not exist, which is exactly what the finding is about.
    fn about_attachment(rule: &'static str, domain: &str, path: &str) -> Finding {
        Finding {
            title: path.to_string(),
            ..Finding::about_domain(rule, domain)
        }
    }

    /// Fill in the class and the three text columns.
    fn with(mut self, class: Class, finding: String, evidence: String, fix: String) -> Finding {
        self.class = class;
        self.finding = finding;
        self.evidence = evidence;
        self.fix = fix;
        self
    }

    /// Point the finding at a source line.
    fn at_line(mut self, line: Option<usize>) -> Finding {
        self.line = line;
        self
    }

    /// Record the evidence this finding fired on, which [`scope_for`] shapes
    /// into the scope an acknowledgment is matched against. A rule that says
    /// nothing here keeps the empty scope, which any acknowledgment matches.
    fn scoped(mut self, parts: impl IntoIterator<Item = String>) -> Finding {
        self.scope = scope_for(self.rule, parts.into_iter().collect());
        self
    }

    /// Set a scope the caller already shaped with [`scope_for`], so a
    /// detector that tested it against the acknowledgments first carries the
    /// very same bytes.
    fn scoped_as(mut self, scope: String) -> Finding {
        self.scope = scope;
        self
    }

    /// Name the other engram of a pair finding.
    fn with_counterpart(mut self, counterpart: Counterpart) -> Finding {
        self.counterpart = Some(counterpart);
        self
    }
}

/// The outcome of one domain's sweep: the ranked queue plus whatever a cap cut
/// out of it.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SweepReport {
    /// How many engrams were examined.
    pub engrams_scanned: usize,
    /// The findings, already ranked by [`rank`].
    pub findings: Vec<Finding>,
    /// One line per cap that fired, phrased for a reader: what was cut and how
    /// much of it there was. Empty on a complete run.
    pub truncations: Vec<String>,
    /// How many findings acknowledgments suppressed, whole and per family. A
    /// suppressed finding leaves this trace whether or not
    /// [`SweepInput::include_acknowledged`] put it back in the queue.
    pub acknowledged: AckCounts,
}

// ---------------------------------------------------------------------------
// Ranking
// ---------------------------------------------------------------------------

/// A finding's priority:
/// `clamp(base + salience_boost + hub_boost + human_boost, 0, 100)`.
///
/// `salience_boost` is `clamp(round(salience), 0, 10)`, so a highly salient
/// engram's problems rise without a low-base rule ever outranking a high-base
/// one by more than the boost. `hub_boost` adds [`HUB_BOOST`] once the resolved
/// inbound degree reaches [`HUB_INBOUND_DEGREE`]. `human_boost` adds
/// [`HUMAN_AUTHORED_BOOST`] when a person wrote the engram, whatever the rule
/// that fired. A non-finite or negative salience contributes nothing.
pub fn priority(base: u8, salience: Option<f64>, inbound: usize, human_authored: bool) -> u8 {
    let raw = salience.unwrap_or(0.0);
    let boost = if raw.is_finite() {
        raw.round().clamp(0.0, MAX_SALIENCE_BOOST as f64) as i64
    } else {
        0
    };
    let hub = if inbound >= HUB_INBOUND_DEGREE {
        HUB_BOOST
    } else {
        0
    };
    let human = if human_authored {
        HUMAN_AUTHORED_BOOST
    } else {
        0
    };
    (i64::from(base) + boost + hub + human).clamp(0, i64::from(MAX_PRIORITY)) as u8
}

/// Sort findings into queue order: priority descending, then rule and domain
/// ascending, then a `V302` row's probability descending (its findings are
/// sorted by score, highest first), then permalink ascending. The sort is
/// stable, so findings a rule emitted in a deterministic order keep that order
/// when every key ties.
///
/// **That stability is load-bearing, not a convenience.** Two `V301` findings
/// on one engram tie on every key here, and two `V302` findings on one engram
/// (same anchor, so the same priority) tie when their probabilities are equal;
/// otherwise they order by probability, which is the detector's own emission
/// order. The engine's `evolve_ack` write path acknowledges "the first finding
/// still standing" for a rule on an engram, so it lands on the strongest open
/// line pair. A switch to `sort_unstable_by` would make which pair an
/// acknowledgment lands on depend on the sort's internals for the exact ties,
/// so keep the stable sort and let each detector's deterministic emission
/// order (`find_twins`' for `V301`, highest score first for `V302`) settle
/// them.
pub fn rank(findings: &mut [Finding]) {
    findings.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| a.rule.cmp(b.rule))
            .then_with(|| a.domain.cmp(&b.domain))
            // Only `V302` carries a counterpart, and the rule is compared
            // first, so two rows reaching here either both carry one or
            // neither does.
            .then_with(|| match (&a.counterpart, &b.counterpart) {
                (Some(x), Some(y)) => y.probability.total_cmp(&x.probability),
                _ => std::cmp::Ordering::Equal,
            })
            .then_with(|| a.permalink.cmp(&b.permalink))
    });
}

// ---------------------------------------------------------------------------
// Detection
// ---------------------------------------------------------------------------

/// Run every rule over one domain's facts and return the ranked queue.
///
/// Pure: no store, no clock, no files. Given the same input the output is
/// byte-identical every time.
pub fn detect(input: &SweepInput) -> SweepReport {
    let mut report = SweepReport {
        engrams_scanned: input.engrams.len(),
        ..SweepReport::default()
    };
    let graph = Graph::build(input);

    detect_lifecycle(input, &graph, &mut report);
    detect_structure(input, &graph, &mut report);
    detect_redundancy(input, &mut report);
    contradictions::detect_contradictions(input, &mut report);
    detect_attachments(input, &mut report);

    apply_acknowledgments(input, &mut report);
    rank(&mut report.findings);
    report
}

/// The entry among `entries` that silences `finding`: one for its rule whose
/// scope is absent or equals the finding's. The generous match wins over a
/// stale one, so an engram carrying both a scope-less entry and an outdated
/// scoped one is acknowledged. One predicate for [`apply_acknowledgments`]
/// and for [`FindingCap`], so the cap and the suppression cannot disagree
/// about which findings are silenced.
fn matching_ack<'a>(entries: &'a [AckEntry], finding: &Finding) -> Option<&'a AckEntry> {
    matching_ack_scope(entries, finding.rule, &finding.scope)
}

/// [`matching_ack`] for a rule and scope, so a detector can ask before it
/// builds the finding (`V302` picks its evidence line pair this way).
fn matching_ack_scope<'a>(
    entries: &'a [AckEntry],
    rule: &str,
    scope: &str,
) -> Option<&'a AckEntry> {
    entries
        .iter()
        .filter(|a| a.rule.eq_ignore_ascii_case(rule))
        .find(|a| a.scope.as_deref().is_none_or(|s| s == scope))
}

/// The per-domain cap of a pair rule (`V301`, `V302`), applied with the
/// acknowledgments in view. A finding its anchor already acknowledges is
/// emitted without taking a slot - [`apply_acknowledgments`] then counts and
/// suppresses it - so once the highest pairs are acknowledged the next ones
/// still surface. Capping before acknowledgments were known would hide every
/// later pair behind ten silenced ones for ever.
struct FindingCap {
    /// Slots left for findings nobody has acknowledged.
    left: usize,
    /// An unacknowledged finding was dropped, which is a truncation line.
    cut: bool,
}

impl FindingCap {
    fn new(cap: usize) -> FindingCap {
        FindingCap {
            left: cap,
            cut: false,
        }
    }

    /// Emit `finding` about `anchor` unless the cap is spent and nothing on
    /// `anchor` acknowledges it.
    fn push(&mut self, report: &mut SweepReport, anchor: &EngramFacts, finding: Finding) {
        if matching_ack(&anchor.acks, &finding).is_some() {
            report.findings.push(finding);
        } else if self.left > 0 {
            self.left -= 1;
            report.findings.push(finding);
        } else {
            self.cut = true;
        }
    }
}

/// Drop the findings an acknowledgment silences, count them, and mark the ones
/// whose acknowledgment no longer matches.
///
/// The three outcomes for a finding whose anchor engram carries an `evolve_ack`
/// for its rule:
///
/// - the entry's scope is absent, or equals the finding's scope: **suppressed**,
///   counted, and returned only when the caller asked for the suppressed ones;
/// - the engram's one entry for the rule has a different scope: **returned**,
///   flagged [`Finding::ack_stale`] and carrying the old note, because
///   "somebody ruled this intentional and the evidence has since changed" is a
///   different thing to read than a fresh finding. One entry is what a rule
///   acknowledged per engram always has, since the write path replaces it;
/// - nothing matches and the rule is pair-scoped ([`is_pair_scoped`], which is
///   `V112`, `V301` and `V302`): **returned plain**. A twin or line-pair
///   acknowledgment answers one pair, so a pair with no entry of its own is
///   unanswered rather than stale, and lending it another pair's note would
///   tell a reader they have seen evidence they have not;
/// - nothing matches and the engram carries several entries for the rule, which
///   only a hand-edited file can hold for a rule acknowledged per engram:
///   **returned plain**, since which of them went stale is unknowable;
/// - no entry for the rule: untouched.
///
/// A finding with no anchor engram - `V203`'s vocabulary, `V108`'s attachment -
/// has nowhere to hang an acknowledgment and passes through.
///
/// `V112` is looked up wider than its anchor: its anchor is the first engram
/// of the smaller folder, which moves when a folder gains an engram that sorts
/// first or the smaller folder outgrows the other, while the answer is about
/// the two folder names. So an entry for the pair on any engram in either
/// folder silences it, and the finding still comes back the moment a folder
/// is renamed, since that is another pair.
///
/// A `V112` entry with no pair (hand-written, or recorded before the write
/// path resolved one for every acknowledgment) is read narrower: it answers
/// only for a pair one of whose folders is the very folder its engram sits in
/// ([`in_own_folder`]). Read at every ancestor level it would also silence a
/// pair one level up that nobody answered, and every close pair that appears
/// above it later.
fn apply_acknowledgments(input: &SweepInput, report: &mut SweepReport) {
    let acks: HashMap<&str, &[AckEntry]> = input
        .engrams
        .iter()
        .filter(|f| !f.acks.is_empty())
        .map(|f| (f.permalink.as_str(), f.acks.as_slice()))
        .collect();
    if acks.is_empty() {
        return;
    }
    // Every `V112` entry with the folder path of the engram that carries it.
    let folder_acks: Vec<(&str, &AckEntry)> = input
        .engrams
        .iter()
        .flat_map(|f| {
            f.acks
                .iter()
                .filter(|a| a.rule.eq_ignore_ascii_case("V112"))
                .map(move |a| (f.path.as_str(), a))
        })
        .collect();

    let mut counts = AckCounts::default();
    let include = input.include_acknowledged;
    report.findings.retain_mut(|finding| {
        if finding.rule == "V112" {
            let held = folder_acks
                .iter()
                .find(|(path, ack)| match ack.scope.as_deref() {
                    Some(scope) => scope == finding.scope && in_scoped_folder(path, &finding.scope),
                    None => in_own_folder(path, &finding.scope),
                });
            if let Some((_, ack)) = held {
                counts.add(finding.family);
                finding.acknowledged = true;
                finding.ack_note = ack.note.clone();
                finding.ack_scope = ack.scope.clone();
                return include;
            }
            return true;
        }
        let Some(entries) = acks.get(finding.permalink.as_str()) else {
            return true;
        };
        if let Some(ack) = matching_ack(entries, finding) {
            counts.add(finding.family);
            finding.acknowledged = true;
            finding.ack_note = ack.note.clone();
            finding.ack_scope = ack.scope.clone();
            return include;
        }
        // Nothing matches, so the question is whether this finding is the
        // drifted self of an acknowledgment or one nobody has answered yet. A
        // pair-scoped rule is always the second: its entries answer one pair
        // each, and the pair in front of us has none. Any other rule is
        // acknowledged per engram and the write path keeps exactly one entry
        // for it, so a lone entry that no longer matches is this finding's own
        // answer gone stale. Several entries there means a hand-edited file,
        // and which one drifted is unknowable, so none of them lends a note.
        if is_pair_scoped(finding.rule) {
            return true;
        }
        let mut for_rule = entries
            .iter()
            .filter(|a| a.rule.eq_ignore_ascii_case(finding.rule));
        if let (Some(stale), None) = (for_rule.next(), for_rule.next()) {
            finding.ack_stale = true;
            finding.ack_note = stale.note.clone();
            // The entry's own scope, not the finding's: a stale row exists
            // precisely because those two have drifted apart, and the row is
            // where a reader compares them.
            finding.ack_scope = stale.scope.clone();
        }
        true
    });
    report.acknowledged = counts;
}

/// Whether the engram at `path` sits in one of the two folders a `V112` scope
/// names, at any depth. Asked of the folders above the path rather than by
/// splitting the scope, so a folder name holding the separator cannot cut it
/// in the wrong place.
///
/// Public because the take-back of a `V112` acknowledgment has to reach every
/// engram this suppression reads, and only the same test can promise that.
pub fn in_scoped_folder(path: &str, scope: &str) -> bool {
    let Some((folder, _)) = path.rsplit_once('/') else {
        return false;
    };
    folder
        .char_indices()
        .filter(|(_, c)| *c == '/')
        .map(|(i, _)| &folder[..i])
        .chain([folder])
        .any(|level| {
            scope.starts_with(&format!("{level}{SCOPE_SEPARATOR}"))
                || scope.ends_with(&format!("{SCOPE_SEPARATOR}{level}"))
        })
}

/// Whether one of the two folders a `V112` scope names is the folder `path`
/// sits in directly, not an ancestor of it. The reach of a `V112` entry that
/// carries no pair (see `apply_acknowledgments`), and public for the same
/// reason [`in_scoped_folder`] is: the take-back has to find exactly the
/// entries this suppression reads.
pub fn in_own_folder(path: &str, scope: &str) -> bool {
    let Some((folder, _)) = path.rsplit_once('/') else {
        return false;
    };
    scope.starts_with(&format!("{folder}{SCOPE_SEPARATOR}"))
        || scope.ends_with(&format!("{SCOPE_SEPARATOR}{folder}"))
}

/// The edge and node lookups every rule shares, built once per run.
struct Graph<'a> {
    facts: HashMap<i64, &'a EngramFacts>,
    nodes: HashMap<i64, &'a GraphNode>,
    outbound: HashMap<i64, Vec<&'a GraphEdge>>,
    inbound: HashMap<i64, Vec<&'a GraphEdge>>,
}

impl<'a> Graph<'a> {
    fn build(input: &'a SweepInput) -> Graph<'a> {
        let mut facts = HashMap::new();
        for f in &input.engrams {
            facts.insert(f.id.0, f);
        }
        let mut nodes = HashMap::new();
        for n in &input.graph.nodes {
            nodes.insert(n.id.0, n);
        }
        let mut outbound: HashMap<i64, Vec<&GraphEdge>> = HashMap::new();
        let mut inbound: HashMap<i64, Vec<&GraphEdge>> = HashMap::new();
        for e in &input.graph.edges {
            outbound.entry(e.from.0).or_default().push(e);
            inbound.entry(e.to.0).or_default().push(e);
        }
        Graph {
            facts,
            nodes,
            outbound,
            inbound,
        }
    }

    /// The resolved edges leaving an engram, in input order.
    fn outbound_of(&self, id: EngramId) -> &[&'a GraphEdge] {
        self.outbound.get(&id.0).map_or(&[], |v| v.as_slice())
    }

    /// The resolved edges arriving at an engram, in input order.
    fn inbound_of(&self, id: EngramId) -> &[&'a GraphEdge] {
        self.inbound.get(&id.0).map_or(&[], |v| v.as_slice())
    }

    /// The status of an engram, from the in-scope facts when it is one and from
    /// the graph nodes otherwise. `None` when the id is outside both.
    fn status(&self, id: EngramId) -> Option<&str> {
        self.facts
            .get(&id.0)
            .map(|f| f.status.as_str())
            .or_else(|| self.nodes.get(&id.0).map(|n| n.status.as_str()))
    }

    /// The `type` of an engram, from either table.
    fn engram_type(&self, id: EngramId) -> Option<&str> {
        self.facts
            .get(&id.0)
            .map(|f| f.engram_type.as_str())
            .or_else(|| self.nodes.get(&id.0).map(|n| n.engram_type.as_str()))
    }

    /// The `domain/permalink` address of an engram, from either table.
    fn address(&self, id: EngramId) -> String {
        if let Some(f) = self.facts.get(&id.0) {
            return f.address();
        }
        match self.nodes.get(&id.0) {
            Some(n) => format!("{}/{}", n.domain, n.permalink),
            None => format!("id {}", id.0),
        }
    }

    /// The `[[Target]]` text that addresses `id` from inside `domain`: bare
    /// when both sit in the same domain, prefixed when they do not.
    ///
    /// By permalink, which is what every relation the engine writes for itself
    /// now names. A title is prose and may carry a colon, and `[[...]]` reads
    /// the first colon as a cross-domain prefix (issue #65), so a suggestion
    /// spelled with a title is a suggestion to write a link that may not
    /// resolve. This is the surface that tells an agent how to wire a relation
    /// by hand, so it prescribes the spelling that always works.
    fn link_text(&self, id: EngramId, domain: &str) -> String {
        let (d, permalink) = if let Some(f) = self.facts.get(&id.0) {
            (f.domain.as_str(), f.permalink.as_str())
        } else if let Some(n) = self.nodes.get(&id.0) {
            (n.domain.as_str(), n.permalink.as_str())
        } else {
            return format!("id {}", id.0);
        };
        if d == domain {
            format!("[[{permalink}]]")
        } else {
            format!("[[{d}:{permalink}]]")
        }
    }

    /// Whether a resolved relation edge of `rel_type` leaves `id`.
    fn has_outbound_rel(&self, id: EngramId, rel_type: &str) -> bool {
        self.outbound_of(id)
            .iter()
            .any(|e| e.kind == EdgeKind::Relation && e.rel_type == rel_type)
    }

    /// The engrams that declare `rel_type` pointing at `id`.
    fn inbound_rel_sources(&self, id: EngramId, rel_type: &str) -> Vec<EngramId> {
        self.inbound_of(id)
            .iter()
            .filter(|e| e.kind == EdgeKind::Relation && e.rel_type == rel_type)
            .map(|e| e.from)
            .collect()
    }

    /// The successor of a retired engram, from either direction of the
    /// supersede pair.
    fn successor(&self, id: EngramId) -> Option<EngramId> {
        if let Some(src) = self.inbound_rel_sources(id, "supersedes").first() {
            return Some(*src);
        }
        self.outbound_of(id)
            .iter()
            .find(|e| e.kind == EdgeKind::Relation && e.rel_type == "superseded_by")
            .map(|e| e.to)
    }
}

/// The `V0xx` family.
fn detect_lifecycle(input: &SweepInput, graph: &Graph<'_>, report: &mut SweepReport) {
    let today = input.today;

    for fact in &input.engrams {
        // V004 is the one rule that speaks about retired knowledge, so it runs
        // before the retirement guard.
        if fact.status == "superseded" && !graph.has_outbound_rel(fact.id, "superseded_by") {
            let dangling = input.unresolved.iter().find(|u| {
                u.from == fact.id && u.rel_type == "superseded_by" && u.kind == EdgeKind::Relation
            });
            let (evidence, line) = match dangling {
                Some(u) => (
                    format!(
                        "status=superseded; superseded_by [[{}]] does not resolve",
                        u.named()
                    ),
                    u.line,
                ),
                None => (
                    "status=superseded; no superseded_by relation on the engram".to_string(),
                    None,
                ),
            };
            report.findings.push(
                Finding::about("V004", fact)
                    .with(
                        Class::Judgment,
                        "retired as superseded but names no successor that resolves".to_string(),
                        evidence,
                        "add `- superseded_by [[Successor]]` or set_frontmatter status=deprecated"
                            .to_string(),
                    )
                    .at_line(line),
            );
        }

        if fact.is_retired() {
            continue;
        }

        // V005: the replacement landed, the retirement did not.
        if fact.is_current() {
            let sources = graph.inbound_rel_sources(fact.id, "supersedes");
            if !sources.is_empty() {
                let addrs = join_semis(sources.iter().map(|s| graph.address(*s)));
                report.findings.push(Finding::about("V005", fact).with(
                    Class::Mechanical,
                    format!("still {} but already superseded by {addrs}", fact.status),
                    format!(
                        "status={}; superseded by {addrs}; inbound refs {}",
                        fact.status, fact.inbound
                    ),
                    "set_frontmatter status=superseded".to_string(),
                ));
            }
        }

        // V001: the window closed but the status did not. Suppressed when an
        // inbound supersedes exists, because V005 already owns that engram and
        // one engram must never draw two findings for one underlying fact.
        if let Some(valid_to) = fact.valid_to
            && valid_to < today
            && fact.is_current()
            && graph.inbound_rel_sources(fact.id, "supersedes").is_empty()
        {
            let (valid_to, today) = (valid_to.ymd(), today.ymd());
            report.findings.push(Finding::about("V001", fact).with(
                Class::Judgment,
                format!(
                    "validity window ended {valid_to} but the status is still {}",
                    fact.status
                ),
                format!(
                    "valid_to={valid_to}; today={today}; status={}; inbound refs {}",
                    fact.status, fact.inbound
                ),
                "set_frontmatter valid_to=<later date> or status=superseded".to_string(),
            ));
        }

        // A tentative engram is exempt from what follows, with one narrow
        // exception: an `open` question still draws V002, because an author
        // who set a review date on an open question wants the nudge. (V006
        // below asks for a current status, which `open` never is.)
        if fact.is_speculative() && !fact.status.trim().eq_ignore_ascii_case("open") {
            continue;
        }

        // V002: the review date elapsed with no verification since.
        if let Some(stale_on) = fact.stale_on
            && stale_on <= today
            && fact.verified_on.is_none_or(|v| v < stale_on)
        {
            let seen = match fact.verified_on {
                Some(v) => format!("last verified {}", v.ymd()),
                None => "never verified".to_string(),
            };
            let (stale_on, today) = (stale_on.ymd(), today.ymd());
            report.findings.push(Finding::about("V002", fact).with(
                Class::Judgment,
                format!("stale since {stale_on} with no verification recorded since"),
                format!("stale_after={stale_on}; today={today}; {seen}"),
                "set_frontmatter verified=<actor> or stale_after=<later date>".to_string(),
            ));
        }

        // V006: a person captured it and nobody has looked at it since. An
        // engram written today is left alone because it is still being worked
        // on. Once it passes the age floor V003 may speak about the same
        // engram: that overlap is accepted rather than suppressed, because the
        // two prescribe different work and V006 outranks V003 in the queue.
        if fact.is_human_authored()
            && fact.is_current()
            && fact.verified_on.is_none()
            && fact.recorded_at.is_some_and(|d| d < today)
        {
            let evidence = format!(
                "generated.by {}; recorded {}; no verified entry",
                fact.generated_by.as_deref().unwrap_or(""),
                fact.recorded_at.map(|d| d.ymd()).unwrap_or_default(),
            );
            report.findings.push(
                Finding::about("V006", fact).with(
                    Class::Judgment,
                    "captured by a person and never reviewed".to_string(),
                    evidence,
                    "review, then record a verified entry (edit_engram set_frontmatter verified)"
                        .to_string(),
                ),
            );
        }
    }

    detect_aging(input, report);
    detect_carry_forward(input, graph, report);
    detect_unshared(input, report);
}

/// `V010`: a retired engram whose observations survive nowhere current.
///
/// Validity is set per engram rather than per bullet, so an engram that mixed
/// lifecycles takes its still-valid facts down with it when the one fact that
/// expired retires the whole file. This rule is what notices that: for every
/// retired engram, the observations whose text appears in no live engram of the
/// same domain.
///
/// **Text only, never meaning.** Both sides go through
/// [`crystalline_core::similarity::normalize`] - ASCII case folded, punctuation
/// turned into spaces, whitespace runs collapsed - and the needle is then looked
/// for inside the haystack with a space on either end, so a bullet matches a
/// run of whole words and `mix b` does not find itself inside `mix boron`. The
/// needle is the parsed observation content, which already has the `[category]`
/// token and the trailing `#tags` off it; the haystack is the whole body of
/// each live engram, so a fact carried forward as prose counts as carried
/// forward just as much as one carried forward as a bullet. A fact reworded on
/// its way into the successor looks missing here, which the instruction says
/// out loud: the fix for a false positive is one `evolve_ack`.
///
/// **One quiet condition, and it is the archive's own record.** A retired
/// engram that declares a resolved `split_into` has already been through this:
/// it was split, so what remains is what somebody chose to leave behind.
/// Reporting it again would fight the split the rule asks for. What the check
/// establishes is that the decision was made, not that it was made about every
/// bullet - a second still-valid fact stranded by a partial split stays quiet
/// here, and that is the price of not flooding every clean retirement. Retirement with a successor is deliberately NOT a quiet condition:
/// a successor that failed to carry the facts forward is exactly the case this
/// rule exists to catch.
///
/// One finding per engram rather than per bullet: the fix is a single
/// `split_engram` call naming the lines, so a queue row per line would be one
/// action split into many.
///
/// **What it costs.** Nothing at all in a domain with no retired engram
/// carrying observations, which is checked before anything is normalized. Past
/// that, one normalized copy of the domain's live bodies plus a set of their
/// normalized observation texts, and then one hash lookup per retired bullet -
/// so a bullet carried forward as a bullet is O(1). Only a bullet that misses
/// that set is scanned against the corpus, which bounds the substring work at
/// (bullets carried as prose or missing entirely) x (corpus bytes).
fn detect_carry_forward(input: &SweepInput, graph: &Graph<'_>, report: &mut SweepReport) {
    // Nothing retired that carries observations means nothing to compare
    // against, so the corpus is never built. A domain with no retirements is
    // the common case and pays nothing for this rule.
    let subjects: Vec<&EngramFacts> = input
        .engrams
        .iter()
        .filter(|f| {
            f.is_retired()
                && !f.observations.is_empty()
                && !graph.has_outbound_rel(f.id, "split_into")
        })
        .collect();
    if subjects.is_empty() {
        return;
    }

    // Two haystacks, cheapest first. A bullet carried forward as a bullet - the
    // ordinary case, and what `split_engram` itself writes - is answered by one
    // hash lookup. Only a bullet that misses that set reaches the substring
    // scan, which is where a fact carried forward inside prose is found and
    // which costs (missing bullets) x (corpus bytes).
    let mut carried: BTreeSet<String> = BTreeSet::new();
    let mut live: Vec<String> = Vec::new();
    for fact in input.engrams.iter().filter(|f| !f.is_retired()) {
        carried.extend(fact.observations.iter().map(|o| normalize(&o.text)));
        live.push(format!(" {} ", normalize(&fact.body)));
    }

    for fact in subjects {
        let missing: Vec<(&FactObservation, String)> = fact
            .observations
            .iter()
            .filter_map(|o| {
                let needle = normalize(&o.text);
                if needle.is_empty() || carried.contains(&needle) {
                    return None;
                }
                let padded = format!(" {needle} ");
                live.iter()
                    .all(|body| !body.contains(&padded))
                    .then_some((o, needle))
            })
            .collect();
        let Some((first, _)) = missing.first() else {
            continue;
        };
        let count = missing.len();
        let lines = missing
            .iter()
            .map(|(o, _)| o.line.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        let evidence = join_semis(
            missing
                .iter()
                .map(|(o, _)| format!("line {}: `{}`", o.line, ellipsize(&o.text)))
                .chain(std::iter::once(format!(
                    "status={}; matched as text never as meaning",
                    fact.status
                ))),
        );
        report.findings.push(
            Finding::about("V010", fact)
                .with(
                    Class::Judgment,
                    format!(
                        "{} in no live engram of {}",
                        crystalline_core::text::plural(
                            count,
                            "observation appears",
                            "observations appear"
                        ),
                        fact.domain
                    ),
                    evidence,
                    format!("split_engram observations={lines}"),
                )
                .at_line(Some(first.line))
                // The bullets themselves, so acknowledging this drop says
                // nothing about the next observation that goes missing.
                .scoped(missing.into_iter().map(|(_, needle)| needle)),
        );
    }
}

/// An observation's text for an evidence cell: whole when it is short, cut at
/// a word boundary with an ellipsis when it is not, so one long bullet never
/// takes a queue row apart.
fn ellipsize(text: &str) -> String {
    const MAX: usize = 80;
    let text = text.trim();
    if text.chars().count() <= MAX {
        return text.replace(';', ",");
    }
    let cut: String = text.chars().take(MAX).collect();
    let head = match cut.rsplit_once(' ') {
        Some((head, _)) => head,
        None => cut.as_str(),
    };
    format!("{}...", head.replace(';', ","))
}

/// `V009`: substantive work that has sat unshared in a team domain past
/// [`SweepOptions::share_stale_days`].
///
/// A domain-level finding, because the subject is the delta rather than any one
/// engram in it, and judgment class for the plainest of reasons: sharing
/// publishes somebody's work to a team under review, so it is proposed and
/// agreed rather than done.
///
/// Three ways it stays quiet, each a real state rather than a defensive check:
/// a domain with no origin carries no [`SweepInput::share`] at all; a delta made
/// only of regenerated folder listings arrives with `unshared` zero, because the
/// assembler counts substantive changes only; and a delta whose age cannot be
/// read carries no `oldest_change`, and an age this rule cannot establish is one
/// it will not assert.
///
/// A fourth silence comes from the caller rather than from here, and is stated
/// so nobody hunts for it as a bug: the engine assembles `share` first, before
/// it lists the domain, and drops it when the listing is empty. So a team
/// domain with nothing indexed yet - freshly connected or mid-reindex - never
/// reaches this rule at all. That is the wanted behaviour rather than a gap. A
/// domain the archive cannot yet read is a domain whose delta nobody has
/// reviewed, and a nudge to publish it would be a nudge made in the dark.
fn detect_unshared(input: &SweepInput, report: &mut SweepReport) {
    let Some(share) = input.share else {
        return;
    };
    if share.unshared == 0 {
        return;
    }
    let Some(oldest) = share.oldest_change else {
        return;
    };
    let age = oldest.days_until(input.today);
    if age < input.options.share_stale_days {
        return;
    }
    let changes = share.unshared;
    report
        .findings
        .push(Finding::about_domain("V009", &input.domain).with(
            Class::Judgment,
            format!(
                "{} unshared for {age} days",
                crystalline_core::text::plural(changes, "change has been", "changes have been")
            ),
            format!(
                "{}; oldest change {}; today={}; threshold {} days",
                crystalline_core::text::plural(
                    changes,
                    "substantive local change",
                    "substantive local changes"
                ),
                oldest.ymd(),
                input.today.ymd(),
                input.options.share_stale_days
            ),
            format!("share_changes domain={}", input.domain),
        ));
}

/// `V003`, which needs the whole domain in hand before it can pick the oldest.
fn detect_aging(input: &SweepInput, report: &mut SweepReport) {
    let mut candidates: Vec<(i64, &EngramFacts)> = Vec::new();
    for fact in &input.engrams {
        if !fact.is_current() || fact.is_speculative() {
            continue;
        }
        if fact.verified_on.is_some() || fact.stale_on.is_some() {
            continue;
        }
        let Some(age) = fact.age_days(input.today) else {
            continue;
        };
        if age > input.options.min_age_days {
            candidates.push((age, fact));
        }
    }
    // Oldest first, ties broken by address so the cut is deterministic.
    candidates.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.address().cmp(&b.1.address()))
    });

    let total = candidates.len();
    let cap = input.options.v003_cap;
    if total > cap {
        report
            .truncations
            .push(format!("V003 capped at the {cap} oldest of {total}"));
    }
    for (age, fact) in candidates.into_iter().take(cap) {
        let recorded = fact
            .recorded_at
            .map(|d| d.ymd())
            .unwrap_or_else(|| "unknown".to_string());
        report.findings.push(Finding::about("V003", fact).with(
            Class::Judgment,
            format!("{age} days old with no verification and no staleness bound"),
            format!("recorded_at={recorded}; age {age} days; no verified entry; no stale_after"),
            "set_frontmatter verified=<actor> or stale_after=<date>".to_string(),
        ));
    }
}

/// The `V1xx` family.
fn detect_structure(input: &SweepInput, graph: &Graph<'_>, report: &mut SweepReport) {
    let linked = input
        .engrams
        .iter()
        .filter(|f| f.inbound + f.outbound > 0)
        .count();
    // A domain nobody links inside is a style, not a defect, so V104 is skipped
    // whole rather than firing on every engram in it.
    let density = if input.engrams.is_empty() {
        0.0
    } else {
        linked as f64 / input.engrams.len() as f64
    };
    let orphans_enabled = density >= input.options.orphan_density_gate;

    for fact in &input.engrams {
        if fact.is_retired() {
            continue;
        }

        // V105: over the token budget. `type: source` gets
        // `SOURCE_BUDGET_FACTOR` times it, from the same core constant verify's
        // Q002 reads, so the two rules flag the same size and V105's own remedy
        // does not trip V105.
        let budget =
            crystalline_core::verify::effective_token_budget(&fact.engram_type, fact.token_budget);
        if budget > 0 && fact.tokens > budget {
            // The observations alone, on their stripped text: category prefix,
            // trailing tags and context group are already off, so this
            // undercounts the literal lines. Undercounting is the safe
            // direction - the case only fires when even the stripped text is
            // over, so it never calls an engram two engrams over its markup.
            let observed: usize = fact
                .observations
                .iter()
                .map(|o| o.text.chars().count())
                .sum::<usize>()
                / 4;
            let fix = if observed > budget {
                "The observations alone exceed the budget, so no split by granularity helps: this is two engrams. Split it by topic with split_engram.".to_string()
            } else if fact.engram_type.eq_ignore_ascii_case("source") {
                "Verbatim material does not compress: split it into sequential part engrams in the same sources/ folder, each linked back the way the capture skill describes.".to_string()
            } else {
                "split: keep the distilled summary and move the full text to sources/".to_string()
            };
            report.findings.push(Finding::about("V105", fact).with(
                Class::Judgment,
                format!("about {} tokens over the {budget} token budget", fact.tokens),
                format!(
                    "tokens={}; budget={budget}; observations={observed}; same size verify Q002 flags",
                    fact.tokens
                ),
                fix,
            ));
        }

        // V101: a live engram pointing at retired knowledge.
        if fact.is_current() {
            let mut seen: BTreeSet<i64> = BTreeSet::new();
            let mut targets: Vec<String> = Vec::new();
            // The retired engrams themselves, which is what an acknowledgment
            // of this finding was given for: a link repointed or a new retired
            // target added changes it, rewording the paragraph around it does
            // not.
            let mut retired: Vec<String> = Vec::new();
            let mut repoint: Option<String> = None;
            for edge in graph.outbound_of(fact.id) {
                if edge.rel_type == "supersedes" || edge.to == fact.id {
                    continue;
                }
                let Some(status) = graph.status(edge.to) else {
                    continue;
                };
                if !is_retired_status(status) || !seen.insert(edge.to.0) {
                    continue;
                }
                let successor = graph.successor(edge.to);
                retired.push(graph.address(edge.to));
                targets.push(format!(
                    "{} is {status} via {}{}",
                    graph.address(edge.to),
                    edge.rel_type,
                    match successor {
                        Some(s) => format!(" replaced by {}", graph.address(s)),
                        None => " with no known successor".to_string(),
                    }
                ));
                if repoint.is_none()
                    && let Some(s) = successor
                {
                    repoint = Some(graph.link_text(s, &fact.domain));
                }
            }
            if !targets.is_empty() {
                let count = targets.len();
                report.findings.push(
                    Finding::about("V101", fact)
                        .with(
                            Class::Judgment,
                            format!(
                                "references {} while still current",
                                crystalline_core::text::plural(
                                    count,
                                    "retired engram",
                                    "retired engrams"
                                )
                            ),
                            join_semis(targets.into_iter()),
                            match repoint {
                                Some(link) => format!("repoint at {link}"),
                                None => {
                                    "repoint at the successor or keep it as a historical citation"
                                        .to_string()
                                }
                            },
                        )
                        .scoped(retired),
                );
            }
        }

        // V106: almost nothing beyond the frontmatter.
        let lines = content_line_count(&fact.body);
        if lines < MIN_CONTENT_LINES {
            let counted = crystalline_core::text::plural(
                lines,
                "non-blank body line",
                "non-blank body lines",
            );
            let evidence = format!(
                "content lines {lines}; need at least {MIN_CONTENT_LINES}; \
                 same shape verify Q001 flags"
            );
            report.findings.push(Finding::about("V106", fact).with(
                Class::Judgment,
                format!("only {counted} beyond the frontmatter"),
                evidence,
                "enrich it; fold it into the engram that owns the topic or retire it".to_string(),
            ));
        }

        // V109: a permalink whose folder is not the file's folder.
        if let Some(finding) = permalink_off_its_folder(fact) {
            report.findings.push(finding);
        }

        // V104: nothing points here and it points nowhere.
        if orphans_enabled
            && fact.inbound + fact.outbound == 0
            && !ORPHAN_EXEMPT_TYPES.contains(&fact.engram_type.as_str())
            && let Some(age) = fact.age_days(input.today)
            && age > input.options.orphan_min_age_days
        {
            let recorded = fact
                .recorded_at
                .map(|d| d.ymd())
                .unwrap_or_else(|| "unknown".to_string());
            let tags = if fact.tags.is_empty() {
                "no tags".to_string()
            } else {
                join_semis(fact.tags.iter().map(|t| format!("#{t}")))
            };
            report.findings.push(Finding::about("V104", fact).with(
                Class::Judgment,
                format!("no resolved links in or out after {age} days"),
                format!("recorded_at={recorded}; age {age} days; tags {tags}"),
                match fact.tags.first() {
                    Some(tag) => format!("link it to a neighbour tagged #{tag}"),
                    None => "link it or confirm standalone is intended".to_string(),
                },
            ));
        }
    }

    detect_unresolved(input, graph, &Titles::new(input, graph), report);
    detect_reciprocal(input, graph, report);
    detect_local_spellings(input, graph, report);
    detect_unsourced_ingest(input, graph, report);
    detect_close_folders(input, report);
}

/// `V109`: the permalink's folder part differs from the folder the file sits
/// in - `velog/alpha` for a file at `projects/velog/alpha.md`, or a flat
/// `alpha` for a file inside a folder.
///
/// The drift a `build_context` glob on the folder silently misses, since a glob
/// matches permalinks and not paths. Compared on the slugified folder, the
/// derivation a permalink is made by, so `Projects/Velog/` and
/// `projects/velog` are one folder, and on the folder alone: a permalink whose
/// last segment differs from the file name is a rename, which no glob misses.
///
/// Two shapes never fire. A root-level file has no folder a glob could be
/// anchored on, so whatever its permalink says is not drift from one; and the
/// reserved files (`MANIFEST.md`, the generated `index.md` listings, `log.md`)
/// are structure, answering to the names Crystalline gives them.
///
/// Judgment class, although the repair is one call: the new address is what
/// every bookmark and every reference outside Crystalline knows the engram by,
/// and nothing redirects from the old one.
fn permalink_off_its_folder(fact: &EngramFacts) -> Option<Finding> {
    if !fact.path.contains('/') || crystalline_core::is_reserved_path(&fact.path) {
        return None;
    }
    let derived = crystalline_core::path_permalink(&fact.path);
    let file_folder = crystalline_core::permalink_folder(&derived);
    let link_folder = crystalline_core::permalink_folder(&fact.permalink);
    if file_folder == link_folder {
        return None;
    }
    let named = |folder: &str| match folder {
        "" => "the domain root".to_string(),
        folder => format!("{folder}/"),
    };
    Some(
        Finding::about("V109", fact)
            .with(
                Class::Judgment,
                format!(
                    "permalink sits in {} while the file sits in {}",
                    named(link_folder),
                    named(file_folder)
                ),
                format!("permalink={}; path={}", fact.permalink, fact.path),
                format!(
                    "move_engram with destination {} and permalink \"path\", which makes it {derived} and rewrites every reference",
                    fact.path
                ),
            )
            .scoped([fact.permalink.clone(), fact.path.clone()]),
    )
}

/// `V110`: a link whose domain prefix is a name only this machine uses -
/// its local config key or a machine-local alias - rather than the domain's
/// canonical name.
///
/// Pure over what the engine already filtered: [`SweepInput::respell`] holds
/// only the spellings [`crystalline_core::names::NameTable::normalize`]
/// would rewrite (never one that is already canonical, resolves nowhere, is
/// shadowed or contested, or resolves to a domain hidden from the acting
/// scope), and [`SweepInput::spelled_refs`] holds only this domain's base
/// references whose written prefix is one of those spellings. So a finding
/// here can never name a hidden domain's canonical name, and an empty
/// `respell` - a machine where every domain's local name already is its
/// canonical one - answers with nothing to look at, whatever `spelled_refs`
/// carries.
///
/// Mechanical: the reference already resolves through the local name (local
/// names always win), so rewriting the prefix to the canonical spelling
/// changes nothing the archive claims. Judgment while the spelling's domain
/// has a MANIFEST rename waiting for a person ([`SweepInput::renames_asked`]):
/// respelling the links is how that person finishes the rename, so an agent
/// leaves it to them and the fix names the two ways they do it.
///
/// Scoped by the spelling alone ([`scope_for`]'s one-path arm, shared with
/// `V007`/`V008`): an engram naming two different local-only domains draws
/// two findings, and acknowledging one leaves the other's ack reading stale
/// rather than silently covering it too.
fn detect_local_spellings(input: &SweepInput, graph: &Graph<'_>, report: &mut SweepReport) {
    if input.respell.is_empty() {
        return;
    }
    let canonical_of: HashMap<&str, &str> = input
        .respell
        .iter()
        .map(|(spelling, canonical)| (spelling.as_str(), canonical.as_str()))
        .collect();

    let mut same: HashMap<(i64, String, Option<&str>), Vec<usize>> = HashMap::new();
    for reference in &input.spelled_refs {
        same.entry((
            reference.from.0,
            reference.written(),
            reference.alias.as_deref(),
        ))
        .or_default()
        .push(reference.line);
    }
    for reference in &input.spelled_refs {
        let Some(canonical) = canonical_of.get(reference.spelling.as_str()) else {
            continue;
        };
        let Some(fact) = graph.facts.get(&reference.from.0) else {
            continue;
        };
        let prefix = format!("{}:", reference.spelling);
        let Some(rest) = reference.raw.strip_prefix(prefix.as_str()) else {
            // The stored raw does not carry the spelling it was matched on -
            // a row from before `to_raw` existed. Nothing to quote a repair
            // against, so the reference is left for a human to notice by
            // other means rather than guessing the text to replace.
            continue;
        };
        let new_raw = format!("{canonical}:{rest}");
        let alias = reference.alias.as_deref();
        let ordinal = same
            .get(&(reference.from.0, reference.written(), alias))
            .map_or(0, |lines| ordinal_of(lines, reference.line));
        let (written, respelled) = as_written(
            &fact.body,
            &reference.raw,
            reference.whole.as_deref(),
            alias,
            &new_raw,
            ordinal,
        );
        let spelling = &reference.spelling;
        let finding = if input.renames_asked.contains(spelling) {
            Finding::about("V110", fact).with(
                Class::Judgment,
                format!("link spells domain `{spelling}` by the name its MANIFEST renamed"),
                format!(
                    "`{written}` names domain `{spelling}`, which its MANIFEST now names \
                     `{canonical}`; the rename waits for a person to finish it or to keep the \
                     links as they are"
                ),
                "leave this link to a person: they finish the rename in Fluid or with \
                 crystalline doctor --fix, or keep the links as they are"
                    .to_string(),
            )
        } else {
            Finding::about("V110", fact).with(
                Class::Mechanical,
                format!("link spells domain `{spelling}` by a name only this machine uses"),
                format!(
                    "`{written}` names domain `{spelling}`, a name only this machine uses; the \
                     domain's name is `{canonical}`"
                ),
                format!(
                    "edit_engram with operation find_replace, find_text \"{written}\" and content \"{respelled}\""
                ),
            )
        };
        report.findings.push(
            finding
                .at_line((reference.line > 0).then_some(reference.line))
                .scoped([reference.spelling.clone()]),
        );
    }
}

/// Types `V111` never speaks about: the record itself and the structural files.
const V111_EXEMPT_TYPES: [&str; 3] = ["ingestion", "manifest", "schema"];

/// `V111`: an engram an ingestion record fed - one the record links, or one
/// that declares `ingested_from` - that names no `resource`, so nothing says
/// which page or file it was distilled from.
///
/// Judgment class: the location is recorded nowhere in the archive, and a
/// repair that guessed it would write a false citation.
///
/// The evidence quotes a record's own `resource` verbatim. A URL holding a
/// comma makes the renderer quote that cell, which is correct and only costs
/// bytes.
fn detect_unsourced_ingest(input: &SweepInput, graph: &Graph<'_>, report: &mut SweepReport) {
    for fact in &input.engrams {
        if fact.is_retired()
            || fact.resource.is_some()
            || V111_EXEMPT_TYPES
                .iter()
                .any(|t| fact.engram_type.eq_ignore_ascii_case(t))
        {
            continue;
        }
        let mut records: Vec<EngramId> = graph
            .inbound_of(fact.id)
            .iter()
            .filter(|e| {
                graph
                    .engram_type(e.from)
                    .is_some_and(|t| t.eq_ignore_ascii_case("ingestion"))
            })
            .map(|e| e.from)
            .chain(
                graph
                    .outbound_of(fact.id)
                    .iter()
                    .filter(|e| e.kind == EdgeKind::Relation && e.rel_type == "ingested_from")
                    .map(|e| e.to),
            )
            .collect();
        records.sort_by_key(|id| id.0);
        records.dedup();
        let dangling: Vec<String> = input
            .unresolved
            .iter()
            .filter(|r| r.from == fact.id && r.rel_type == "ingested_from")
            .map(UnresolvedRef::written)
            .collect();
        if records.is_empty() && dangling.is_empty() {
            continue;
        }
        let mut named: Vec<String> = records.iter().map(|id| graph.address(*id)).collect();
        named.extend(dangling.iter().map(|t| format!("[[{t}]]")));
        let mut evidence: Vec<String> = records
            .iter()
            .map(|id| {
                // A resolved `ingested_from` target that is not typed
                // `ingestion` is labelled by the relation, not as a record.
                let is_record = graph
                    .engram_type(*id)
                    .is_some_and(|t| t.eq_ignore_ascii_case("ingestion"));
                let record = if is_record {
                    format!("ingestion record {}", graph.address(*id))
                } else {
                    format!("ingested_from {}", graph.address(*id))
                };
                match graph.facts.get(&id.0).and_then(|f| f.resource.as_deref()) {
                    Some(url) => format!("{record} resource {url}"),
                    None => record,
                }
            })
            .collect();
        evidence.extend(dangling.iter().map(|t| format!("ingested_from [[{t}]]")));
        evidence.push("no resource".to_string());
        report.findings.push(Finding::about("V111", fact).with(
            Class::Judgment,
            format!("ingested from {} but carries no resource", join_semis(named.iter())),
            evidence.join("; "),
            "edit_engram set_frontmatter key resource value <the page or file it was distilled from>"
                .to_string(),
        ));
    }
}

/// `V112`: two sibling folders whose names read as one topic, by
/// [`crystalline_core::folders::closeness`] - the matcher the write receipt's
/// `close_folders` hint asks too.
///
/// One finding per pair, anchored on the first engram by permalink of the
/// folder with fewer engrams (a tie goes to the later folder name), so the
/// acknowledgment lands on an engram the fix would move. Pair-scoped
/// ([`is_pair_scoped`]): the anchor can move, so [`apply_acknowledgments`]
/// reads the pair's entry off any engram in either folder. Counts are
/// recursive and leave the reserved files out, the same counting the receipt
/// uses. Retired engrams count: they are files in the folder all the same.
///
/// Judgment class: whether two folders hold one topic is a reading of their
/// content, not something the names settle. Scoped by the two folder paths,
/// so an acknowledgment holds while neither folder is renamed; a renamed one is
/// a new pair and comes back plain, as every pair-scoped rule does.
fn detect_close_folders(input: &SweepInput, report: &mut SweepReport) {
    use crystalline_core::folders::{closeness, folder_counts, folder_parent};

    let mut by_path: BTreeMap<&str, &EngramFacts> = BTreeMap::new();
    for fact in &input.engrams {
        by_path.entry(fact.path.as_str()).or_insert(fact);
    }
    let counts = folder_counts(by_path.keys().copied());
    if counts.len() < 2 {
        return;
    }
    // The first engram of each folder by permalink, the anchor a finding
    // about that folder lands on.
    let first_in = |folder: &str| -> Option<&EngramFacts> {
        let prefix = format!("{folder}/");
        by_path
            .iter()
            .filter(|(path, _)| {
                path.starts_with(&prefix) && !crystalline_core::is_reserved_path(path)
            })
            .map(|(_, fact)| *fact)
            .min_by(|a, b| a.permalink.cmp(&b.permalink))
    };
    let mut by_parent: BTreeMap<&str, Vec<(&str, usize)>> = BTreeMap::new();
    for (folder, count) in &counts {
        by_parent
            .entry(folder_parent(folder))
            .or_default()
            .push((folder.as_str(), *count));
    }
    let engrams = |n: usize| crystalline_core::text::plural(n, "engram", "engrams");
    for siblings in by_parent.values() {
        for (i, &(a, a_count)) in siblings.iter().enumerate() {
            for &(b, b_count) in &siblings[i + 1..] {
                if input.reflection_pending
                    && [a, b].iter().any(|folder| {
                        folder_parent(folder).is_empty()
                            && folder
                                .eq_ignore_ascii_case(crystalline_core::reflection::REFLECTIONS_DIR)
                    })
                {
                    continue;
                }
                let Some(close) = closeness(a, b) else {
                    continue;
                };
                // `a` sorts before `b`, so a tie goes to `b`, the later name.
                let ((small, small_count), (large, large_count)) = if a_count < b_count {
                    ((a, a_count), (b, b_count))
                } else {
                    ((b, b_count), (a, a_count))
                };
                let Some(anchor) = first_in(small) else {
                    continue;
                };
                report.findings.push(
                    Finding::about("V112", anchor)
                        .with(
                            Class::Judgment,
                            format!("folders {small}/ and {large}/ have close names"),
                            format!(
                                "{large} holds {}; {small} holds {}; names {}",
                                engrams(large_count),
                                engrams(small_count),
                                close.describe()
                            ),
                            format!(
                                "move_engram the engrams of {small}/ into {large}/ if they are one topic; otherwise acknowledge with evolve_ack V112"
                            ),
                        )
                        .scoped([small.to_string(), large.to_string()]),
                );
            }
        }
    }
}

/// `V102`: references the index could not resolve.
///
/// The rule emits one finding per broken reference, but every finding on one
/// engram carries the **same** scope: that engram's whole set of unresolved
/// targets. One acknowledgment therefore covers what is broken now - which is
/// what a person ruling "these links point outside on purpose" means - and stops
/// matching the moment the set changes, so a newly broken link is raised rather
/// than swallowed by an older entry.
fn detect_unresolved(
    input: &SweepInput,
    graph: &Graph<'_>,
    titles: &Titles<'_>,
    report: &mut SweepReport,
) {
    let mut targets: HashMap<i64, Vec<String>> = HashMap::new();
    // The lines of each engram's references by raw text and display text,
    // so a repair quotes the occurrence on its own line.
    let mut same: HashMap<(i64, String, Option<&str>), Vec<usize>> = HashMap::new();
    for reference in &input.unresolved {
        targets
            .entry(reference.from.0)
            .or_default()
            .push(reference.target.clone());
        same.entry((
            reference.from.0,
            reference.written(),
            reference.alias.as_deref(),
        ))
        .or_default()
        .push(reference.line.unwrap_or(0));
    }

    for reference in &input.unresolved {
        let Some(fact) = graph.facts.get(&reference.from.0) else {
            continue;
        };
        let ordinal = same
            .get(&(
                reference.from.0,
                reference.written(),
                reference.alias.as_deref(),
            ))
            .map_or(0, |lines| ordinal_of(lines, reference.line.unwrap_or(0)));
        if fact.is_retired() {
            continue;
        }
        let unregistered = reference
            .target_domain
            .as_ref()
            .filter(|d| !input.known_domains.iter().any(|k| k == *d));

        // A relative note link (`[p](../pumps/p-12.md)`) is stored as the path
        // it lands on, and no row records its form; a path is what ends in
        // `.md`, which a permalink never does. It names a file, not a title,
        // so a title is no repair for it, and a wikilink swap would replace
        // text the engram does not hold: which file was meant is a person's
        // call.
        if reference.target_domain.is_none()
            && reference.target.to_ascii_lowercase().ends_with(".md")
        {
            let written = reference.written();
            report.findings.push(
                Finding::about("V102", fact)
                    .with(
                        Class::Judgment,
                        format!("unresolved reference `{written}`"),
                        format!(
                            "rel_type={}; no engram at `{}` in {}",
                            reference.rel_type, reference.target, fact.domain
                        ),
                        format!("repoint or remove the link to `{written}`"),
                    )
                    .at_line(reference.line)
                    .scoped(targets.get(&reference.from.0).cloned().unwrap_or_default()),
            );
            continue;
        }

        let (evidence, class, fix) = match unregistered {
            // A prefix nobody registered is not a prefix: the resolver reads
            // the whole bracket text as a title in this engram's own domain, so
            // that is what the repair scores against too, and the nearest local
            // title is named for whoever decides.
            //
            // **Judgment even with a candidate, and that is the whole of the
            // arm.** The score cannot tell the designed case - a local engram
            // whose own title holds a colon - from a cross-domain reference
            // into a domain nobody has connected on this machine yet, because
            // `normalize` turns the colon into a space and a short prefix is
            // nearly free: `[[ops:Incident Response Checklist]]` scores 0.93
            // against a local `Incident Response Checklist`. Mechanical is the
            // class an agent applies without asking, and applying it here drops
            // the domain the author named and repoints the reference at
            // something local. Naming the candidate is the help; taking the
            // decision is not ours.
            Some(domain) => match titles.nearest(&fact.domain, &reference.raw) {
                Some((_, candidate)) => (
                    format!(
                        "rel_type={}; target domain `{domain}` is not a registered domain and \
                         nothing in {} is titled `{}`; nearest is `{candidate}`",
                        reference.rel_type, fact.domain, reference.raw
                    ),
                    Class::Judgment,
                    {
                        let (left, right) = as_written(
                            &fact.body,
                            &reference.raw,
                            reference.whole.as_deref(),
                            reference.alias.as_deref(),
                            candidate,
                            ordinal,
                        );
                        format!("{left} -> {right}")
                    },
                ),
                None => (
                    format!(
                        "rel_type={}; target domain `{domain}` is not a registered domain",
                        reference.rel_type
                    ),
                    Class::Judgment,
                    format!("[[{}]]", reference.named()),
                ),
            },
            None => {
                // Either there is no prefix, or the prefix names a domain that
                // IS registered. Both ways the reference's own domain is where
                // the candidate has to come from.
                let scope = reference
                    .target_domain
                    .as_deref()
                    .unwrap_or(fact.domain.as_str());
                // The bracket text as the file carries it. A row written
                // before `to_raw` existed has none, so the split target stands
                // in - the same degradation the resolver takes on a NULL.
                let written = if reference.raw.is_empty() {
                    reference.target.as_str()
                } else {
                    reference.raw.as_str()
                };
                match titles.nearest(scope, &reference.target) {
                    Some((candidate_domain, candidate)) => (
                        format!(
                            "rel_type={}; nothing titled `{}` in {scope}; nearest is `{candidate}`",
                            reference.rel_type, reference.target
                        ),
                        // Mechanical only while the repair stays inside the
                        // domain the reference named: completing a spelling in
                        // place records intent the archive already holds, while
                        // moving a reference from one domain to another drops
                        // the domain its author chose and needs a yes.
                        if reference
                            .target_domain
                            .as_deref()
                            .is_none_or(|named| named == candidate_domain)
                        {
                            Class::Mechanical
                        } else {
                            Class::Judgment
                        },
                        // Both sides carry whatever prefix the file carries. A
                        // left side without it names a string that does not
                        // occur in the engram, so a literal replace finds
                        // nothing; a right side without it silently repoints
                        // the reference at the writing engram's own domain.
                        // A display text rides along on both sides for the
                        // same reason: it is part of the text the file holds,
                        // and the author's words for a reader.
                        {
                            let (left, right) = as_written(
                                &fact.body,
                                written,
                                reference.whole.as_deref(),
                                reference.alias.as_deref(),
                                &prefixed(reference.target_domain.as_deref(), candidate),
                                ordinal,
                            );
                            format!("{left} -> {right}")
                        },
                    ),
                    None => (
                        format!(
                            "rel_type={}; nothing titled `{}` in {scope}; no near match",
                            reference.rel_type, reference.target
                        ),
                        Class::Judgment,
                        format!("[[{}]]", reference.named()),
                    ),
                }
            }
        };

        report.findings.push(
            Finding::about("V102", fact)
                .with(
                    class,
                    format!("unresolved reference [[{}]]", reference.named()),
                    evidence,
                    fix,
                )
                .at_line(reference.line)
                .scoped(targets.get(&reference.from.0).cloned().unwrap_or_default()),
        );
    }
}

/// A repair target written the way the reference that needs it was written:
/// with the domain prefix when the reference carried one, bare when it did not.
///
/// A permalink and a title can both hold characters a prefix cannot, but the
/// prefix itself is a domain name, so re-attaching it is a join rather than a
/// parse and cannot go wrong the way splitting can.
fn prefixed(domain: Option<&str>, target: &str) -> String {
    match domain {
        Some(domain) => format!("{domain}:{target}"),
        None => target.to_string(),
    }
}

/// A reference written back as the file holds it: `[[text]]`, or
/// `[[text|alias]]` for a reference with display text. The stand-in for
/// [`as_written`] when the body holds no wikilink that reads as the
/// reference.
fn bracketed(text: &str, alias: Option<&str>) -> String {
    match alias {
        Some(alias) => format!("[[{text}|{alias}]]"),
        None => format!("[[{text}]]"),
    }
}

/// A repair's two sides for the reference `raw` (with display text `alias`,
/// and `whole` the target as it read before a `#heading` was split off) in
/// `body`, the left side quoted exactly as the file holds it, spaces and
/// an empty display text included, and the right side the same text with
/// `raw` replaced by `new_raw`. The index keeps a reference trimmed (`[[ a |
/// b ]]` is `a` with `b`), so a quote rebuilt from it would name text a find
/// and replace never finds, or a different `[[a]]` in the same file.
///
/// `ordinal` says which of the engram's references with this `raw` and
/// `alias` this one is, in line order. The index keeps one per line, so it
/// is quoted from the `ordinal`-th body line that holds such a wikilink, and
/// two spellings of one reference in one file each get their own quote.
/// Falls back to the first line that holds one, and to [`bracketed`] when
/// no wikilink in the body reads as the reference.
fn as_written(
    body: &str,
    raw: &str,
    whole: Option<&str>,
    alias: Option<&str>,
    new_raw: &str,
    ordinal: usize,
) -> (String, String) {
    let matching: Vec<String> = crystalline_core::wikilinks_by_line(body)
        .into_iter()
        .filter_map(|inners| {
            inners.into_iter().find(|inner| {
                crystalline_core::LinkTarget::wikilink(inner).is_some_and(|target| {
                    target.raw == raw
                        && target.whole.as_deref() == whole
                        && target.alias.as_deref() == alias
                })
            })
        })
        .collect();
    let Some(inner) = matching.get(ordinal).or_else(|| matching.first()) else {
        // The `#heading` the file holds after `raw`, kept on both sides.
        let target = crystalline_core::LinkTarget::parse(raw).target;
        let tail = whole
            .and_then(|whole| whole.strip_prefix(target.as_str()))
            .unwrap_or("");
        return (
            bracketed(&format!("{raw}{tail}"), alias),
            bracketed(&format!("{new_raw}{tail}"), alias),
        );
    };
    let (left, rest) = match inner.split_once('|') {
        Some((left, rest)) => (left, Some(rest)),
        None => (inner.as_str(), None),
    };
    let left = left.replacen(raw, new_raw, 1);
    let new_inner = match rest {
        Some(rest) => format!("{left}|{rest}"),
        None => left,
    };
    (format!("[[{inner}]]"), format!("[[{new_inner}]]"))
}

/// Which of the references `same` (those of one engram with one raw text and
/// display text, by line) the one at `line` is, in line order.
fn ordinal_of(same: &[usize], line: usize) -> usize {
    same.iter().filter(|other| **other < line).count()
}

/// One engram whose title a broken link may have meant.
struct Title<'a> {
    domain: &'a str,
    title: &'a str,
    /// The character pairs of the normalised title.
    title_pairs: CharPairs,
    /// The character pairs of the normalised permalink.
    permalink_pairs: CharPairs,
}

/// Every title of the sweep, prepared for [`Titles::nearest`] when the first
/// broken link asks and kept for the others: normalising all of them again for
/// each link was the largest part of a sweep.
struct Titles<'a> {
    input: &'a SweepInput,
    graph: &'a Graph<'a>,
    prepared: OnceCell<Vec<Title<'a>>>,
    /// How many titles were normalised so far.
    #[cfg(test)]
    normalised: std::cell::Cell<usize>,
}

impl<'a> Titles<'a> {
    fn new(input: &'a SweepInput, graph: &'a Graph<'a>) -> Titles<'a> {
        Titles {
            input,
            graph,
            prepared: OnceCell::new(),
            #[cfg(test)]
            normalised: std::cell::Cell::new(0),
        }
    }

    /// The swept engrams in input order, then the graph nodes that are none of
    /// them. An engram without a title is no candidate and is left out.
    fn prepare(&self) -> Vec<Title<'a>> {
        let facts = self
            .input
            .engrams
            .iter()
            .map(|f| (&f.domain, &f.title, &f.permalink));
        let nodes = self
            .input
            .graph
            .nodes
            .iter()
            .filter(|n| !self.graph.facts.contains_key(&n.id.0))
            .map(|n| (&n.domain, &n.title, &n.permalink));
        facts
            .chain(nodes)
            .filter(|(_, title, _)| !title.is_empty())
            .map(|(domain, title, permalink)| {
                #[cfg(test)]
                self.normalised.set(self.normalised.get() + 1);
                Title {
                    domain,
                    title,
                    title_pairs: CharPairs::new(&normalize(title)),
                    permalink_pairs: CharPairs::new(&normalize(permalink)),
                }
            })
            .collect()
    }

    /// The nearest existing title to an unresolved target inside `scope`, when
    /// it is near enough that the intended target is not in doubt, as
    /// `(its domain, its title)`. Of equal scores the title that sorts first
    /// wins.
    ///
    /// The domain rides along rather than being assumed from `scope`, so a
    /// caller deciding whether a repair may be applied without asking can read
    /// where the candidate actually came from. A repair that crosses a domain
    /// boundary is a change to what the archive claims, never a spelling
    /// completion, and the caller must be able to tell the two apart from the
    /// value rather than from this function's screen staying what it is today.
    fn nearest(&self, scope: &str, target: &str) -> Option<(&'a str, &'a str)> {
        let wanted = normalize(target);
        if wanted.is_empty() {
            return None;
        }
        let wanted = CharPairs::new(&wanted);
        let mut best: Option<(f64, &Title<'a>)> = None;
        for candidate in self.prepared.get_or_init(|| self.prepare()) {
            if candidate.domain != scope {
                continue;
            }
            let score = wanted
                .dice(&candidate.title_pairs)
                .max(wanted.dice(&candidate.permalink_pairs));
            if score >= TITLE_CANDIDATE_THRESHOLD
                && best.is_none_or(|(b, t)| score > b || (score == b && candidate.title < t.title))
            {
                best = Some((score, candidate));
            }
        }
        best.map(|(_, found)| (found.domain, found.title))
    }
}

/// `V103`: a reciprocal relation wired from one end only.
fn detect_reciprocal(input: &SweepInput, graph: &Graph<'_>, report: &mut SweepReport) {
    for fact in &input.engrams {
        if fact.is_retired() {
            continue;
        }
        for (forward, inverse) in RECIPROCAL_PAIRS {
            // A current engram with an inbound supersedes is V005's, and V005
            // already prescribes appending the back-link, so the supersede half
            // stays quiet rather than drawing a second finding for one fact. A
            // retired one is V004's and never reaches here at all.
            if forward == "supersedes" && fact.is_current() {
                continue;
            }
            let sources: Vec<EngramId> = graph
                .inbound_rel_sources(fact.id, forward)
                .into_iter()
                .filter(|src| {
                    !graph.outbound_of(fact.id).iter().any(|e| {
                        e.kind == EdgeKind::Relation && e.rel_type == inverse && e.to == *src
                    })
                })
                .collect();
            let Some(first) = sources.first() else {
                continue;
            };
            let counterparts: Vec<String> = sources.iter().map(|s| graph.address(*s)).collect();
            let addrs = join_semis(counterparts.iter());
            report.findings.push(
                Finding::about("V103", fact)
                    .with(
                        Class::Mechanical,
                        format!(
                            "{addrs} declares {forward} but the {inverse} back-link is missing"
                        ),
                        format!(
                            "{addrs} -{forward}-> {}; no {inverse} pointing back",
                            fact.address()
                        ),
                        format!(
                            "append `- {inverse} {}`",
                            graph.link_text(*first, &fact.domain)
                        ),
                    )
                    // The counterpart is the pair, so acknowledging a one-sided
                    // relation says nothing about the next one.
                    .scoped(counterparts),
            );
        }
    }
}

/// The `V2xx` family.
fn detect_redundancy(input: &SweepInput, report: &mut SweepReport) {
    // Retired engrams are excluded from both duplicate rules: a supersede pair
    // is supposed to say close to the same thing, and reporting it as
    // redundancy would fight the retirement that already happened.
    let live: Vec<&EngramFacts> = input.engrams.iter().filter(|f| !f.is_retired()).collect();

    let bodies: Vec<&str> = live.iter().map(|f| f.body.as_str()).collect();
    let dupes = dedupe::cluster_near_duplicates(&bodies, &input.options);
    if dupes.skipped_buckets > 0 {
        report.truncations.push(format!(
            "V201 skipped {} over {} members",
            crystalline_core::text::plural(
                dupes.skipped_buckets,
                "candidate block",
                "candidate blocks"
            ),
            input.options.max_bucket
        ));
    }
    if dupes.capped {
        report.truncations.push(format!(
            "V201 candidate pairs capped at {}",
            input.options.max_candidate_pairs
        ));
    }

    // Which cluster each live engram landed in, for V202's suppression.
    let mut cluster_of: HashMap<usize, usize> = HashMap::new();
    for (cid, members) in dupes.clusters.iter().enumerate() {
        for m in members {
            cluster_of.insert(*m, cid);
        }
    }

    for members in &dupes.clusters {
        let Some(lead) = leader(&live, members) else {
            continue;
        };
        let others: Vec<String> = members
            .iter()
            .filter(|m| live[**m].id != live[lead].id)
            .map(|m| live[*m].address())
            .collect();
        // The whole cluster, the lead included, so the scope reads the same
        // whichever member the finding happened to hang on.
        let cluster: Vec<String> = members.iter().map(|m| live[*m].address()).collect();
        report.findings.push(
            Finding::about("V201", live[lead])
                .with(
                    Class::Judgment,
                    format!(
                        "near-duplicate of {}",
                        crystalline_core::text::plural(
                            others.len(),
                            "other engram",
                            "other engrams"
                        )
                    ),
                    format!(
                        "dice at or above {:.2}; also in the cluster: {}",
                        input.options.dup_threshold,
                        join_semis(others.into_iter())
                    ),
                    "merge the others into this one then supersede them".to_string(),
                )
                .scoped(cluster),
        );
    }

    detect_twins(&live, &cluster_of, input, report);
    detect_title_collisions(&live, &cluster_of, report);
    detect_tag_drift(input, report);
}

/// `V301`: pairs of eligible engrams whose lead vectors sit at or above the
/// twin threshold and that `V201` did not already put in one cluster - a
/// cluster already prescribes the merge, so a twin finding on top would be two
/// findings for one fact. Indexed over `live` so the cluster map lines up.
///
/// A pair whose two facts stand at one path is skipped as well: those are one
/// engram's versions - a draft and the row it is a draft of, or two actors'
/// drafts of the same path - and the merge a twin finding prescribes is
/// meaningless between them.
fn detect_twins(
    live: &[&EngramFacts],
    cluster_of: &HashMap<usize, usize>,
    input: &SweepInput,
    report: &mut SweepReport,
) {
    let vectors: Vec<Option<&[f32]>> = live
        .iter()
        .map(|f| {
            if f.is_speculative() {
                None
            } else {
                f.lead_vector.as_deref()
            }
        })
        .collect();
    let found = twins::find_twins(&vectors, &input.options);
    if found.capped {
        report.truncations.push(format!(
            "V301 skipped: {} lead vectors over the {} cap",
            found.compared, found.cap
        ));
        return;
    }
    // Capped after the acknowledgments are known, as `V302` is: an
    // acknowledged pair takes no slot, so ten acknowledged twins never hide
    // the eleventh.
    let mut cap = FindingCap::new(input.options.max_twin_findings);
    for pair in &found.pairs {
        // Two rows standing at one path are one engram's versions, not two
        // engrams: a draft and the row it is a draft of say close to the same
        // thing by construction, and so do two actors' drafts of one path. A
        // twin finding on such a pair would tell an author to merge their own
        // rewrite into the version they are rewriting. Path rather than actor,
        // because it is the path that says the rows are about one engram.
        if live[pair.a].domain == live[pair.b].domain && live[pair.a].path == live[pair.b].path {
            continue;
        }
        if let (Some(ca), Some(cb)) = (cluster_of.get(&pair.a), cluster_of.get(&pair.b))
            && ca == cb
        {
            continue;
        }
        let Some(lead) = leader(live, &[pair.a, pair.b]) else {
            continue;
        };
        let other = if lead == pair.a { pair.b } else { pair.a };
        cap.push(
            report,
            live[lead],
            Finding::about("V301", live[lead])
                .with(
                    Class::Judgment,
                    format!("semantic twin of {}", live[other].address()),
                    format!(
                        "lead-vector cosine {:.2} at or above {:.2}; twin: {}",
                        pair.cosine,
                        input.options.twin_threshold,
                        live[other].address()
                    ),
                    "read both then merge and supersede or link and acknowledge".to_string(),
                )
                // The pair is the evidence, so acknowledging one twin says
                // nothing about the next.
                .scoped(vec![live[pair.a].address(), live[pair.b].address()]),
        );
    }
    if cap.cut {
        report.truncations.push(format!(
            "V301 findings capped at {}",
            input.options.max_twin_findings
        ));
    }
}

/// `V202`: same-domain titles that collide after the vocabulary fold.
fn detect_title_collisions(
    live: &[&EngramFacts],
    cluster_of: &HashMap<usize, usize>,
    report: &mut SweepReport,
) {
    // Group by normalized title first, so exact collisions are found even
    // though the tag clusterer only reports multi-name groups.
    let mut by_title: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, fact) in live.iter().enumerate() {
        let key = normalize(&fact.title);
        if key.is_empty() {
            continue;
        }
        by_title.entry(key).or_default().push(i);
    }

    // Then run the same separator and plural fold the tag vocabulary uses over
    // the distinct titles, so `Deploy pipeline` and `Deploy pipelines` join one
    // group too.
    let names: Vec<String> = by_title.keys().cloned().collect();
    let counts: Vec<TagCount> = names
        .iter()
        .map(|n| TagCount {
            name: n.clone(),
            engrams: 1,
            observations: 0,
        })
        .collect();
    let mut group_of: HashMap<String, usize> = HashMap::new();
    for (i, name) in names.iter().enumerate() {
        group_of.insert(name.clone(), i);
    }
    for cluster in tag_clusters(&counts) {
        let Some(root) = cluster.tags.first().and_then(|t| group_of.get(t).copied()) else {
            continue;
        };
        for name in cluster.tags {
            group_of.insert(name, root);
        }
    }

    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for name in &names {
        let root = group_of[name];
        groups
            .entry(root)
            .or_default()
            .extend(by_title[name].iter().copied());
    }

    for members in groups.values() {
        if members.len() < 2 {
            continue;
        }
        // Suppressed when V201 already reported the whole group as one
        // duplicate cluster: the merge it prescribes covers the titles too.
        let first_cluster = cluster_of.get(&members[0]);
        if first_cluster.is_some() && members.iter().all(|m| cluster_of.get(m) == first_cluster) {
            continue;
        }
        let Some(lead) = leader(live, members) else {
            continue;
        };
        let listed = join_semis(
            members
                .iter()
                .map(|m| format!("{} ({})", live[*m].title, live[*m].address())),
        );
        report.findings.push(
            Finding::about("V202", live[lead])
                .with(
                    Class::Judgment,
                    format!(
                        "title collides with {}",
                        crystalline_core::text::plural(
                            members.len() - 1,
                            "other engram",
                            "other engrams"
                        )
                    ),
                    listed,
                    "merge them or retitle for disambiguation".to_string(),
                )
                // The colliding titles: retitling one ends the collision this
                // acknowledgment was about, a third engram joining starts a new
                // one.
                .scoped(members.iter().map(|m| live[*m].title.clone())),
        );
    }
}

/// `V203`: tag spellings that drifted apart, straight from the vocabulary
/// clusterer the `vocabulary` tool and `crystalline doctor` already use.
///
/// Usage is the tag's total: the engrams carrying it on their frontmatter plus
/// the observations carrying it inline. A tag used only on observations has an
/// engram count of zero, and counting only engrams would both print evidence
/// reading `on 0 engram(s)` and hand the canonical pick to an arbitrary member,
/// pointing the prescribed merge the wrong way.
fn detect_tag_drift(input: &SweepInput, report: &mut SweepReport) {
    let usage: HashMap<&str, i64> = input
        .tags
        .iter()
        .map(|t| (t.name.as_str(), t.engrams + t.observations))
        .collect();
    for cluster in tag_clusters_with_aliases(&input.tags, &input.tag_aliases) {
        // The most used spelling wins; ties go to the lexicographically first,
        // which the cluster's own sort already provides.
        let Some(canonical) = cluster
            .tags
            .iter()
            .max_by_key(|t| {
                (
                    usage.get(t.as_str()).copied().unwrap_or(0),
                    std::cmp::Reverse(t.as_str()),
                )
            })
            .cloned()
        else {
            continue;
        };
        let others: Vec<&String> = cluster.tags.iter().filter(|t| **t != canonical).collect();
        if others.is_empty() {
            continue;
        }
        report.findings.push(
            Finding::about_domain("V203", &input.domain).with(
                Class::Judgment,
                format!(
                    "{} tag spellings look like one tag ({})",
                    cluster.tags.len(),
                    cluster.reason
                ),
                join_semis(cluster.tags.iter().map(|t| {
                    format!(
                        "#{t} used {}",
                        crystalline_core::text::plural(
                            usize::try_from(usage.get(t.as_str()).copied().unwrap_or(0))
                                .unwrap_or(0),
                            "time",
                            "times"
                        )
                    )
                })),
                join_semis(
                    others
                        .into_iter()
                        .map(|t| format!("crystalline tags merge {t} {canonical}")),
                ),
            ),
        );
    }
}

/// The four attachment rules: `V007` and `V008` in the temporal family,
/// `V107` and `V108` in the structural one.
///
/// One pass rather than two halves filed under their families, because all
/// four read the same pair of indexes - which engram references or claims
/// which path, and which paths the domain actually holds - and building that
/// twice would be bookkeeping no reader benefits from.
///
/// Who counts as a referent is the load-bearing part, and it matches what the
/// engine's move already decides when it works out whether an attachment may
/// leave a domain:
///
/// - a body reference is what [`crystalline_core::find_asset_refs`] found in
///   the body and a claim is the `analyzes` frontmatter key, compared as exact
///   paths;
/// - **`V108` counts live and retired engrams alike.** Retired knowledge is
///   still knowledge, and a file its text shows a reader is part of somebody's
///   teaching whatever the status says;
/// - every rule that asks an agent to act on an engram - `V007`'s anchor,
///   `V008` and `V107` - speaks only about a live one, since prescribing work
///   on retired knowledge is what retirement already answered;
/// - **a skill engram claims its whole folder.** A path under
///   `assets/skills/<name>/` of a skill engram that exists, live or retired,
///   draws neither `V108` nor `V007`, linked or not. The folder is read as
///   [`crystalline_core::skill_engram::skill_file_of_asset`] reads it, so
///   `assets/Skills/Name/` is the folder of `name` and `assets/skills/ab/`
///   is never the folder of `a`. `V107` is unchanged.
///
/// `V007` and `V108` are disjoint by construction: `V007` needs a live body
/// reference, `V108` needs no reference of any kind. Both wait until the
/// attachment's modified date is behind `today`, so an upload is never nagged
/// about in the minutes between the file arriving and the engram that embeds
/// it being saved.
fn detect_attachments(input: &SweepInput, report: &mut SweepReport) {
    let rows: BTreeMap<&str, &AttachmentRow> = input
        .attachments
        .iter()
        .map(|row| (row.path.as_str(), row))
        .collect();

    // Every path anything references or claims, whatever its status, plus the
    // two live-only views the acting rules need.
    //
    // Seeded with the references the domain still holds at the paths this
    // sweep's facts replaced or removed, so `V108` asks its question of the
    // union rather than of one reader's view. Empty unless the listing was
    // shadowed.
    let mut referenced: BTreeSet<&str> = input
        .shadowed_asset_refs
        .iter()
        .map(String::as_str)
        .collect();
    let mut claimed_live: BTreeSet<&str> = BTreeSet::new();
    // The skill names whose folders skill engrams own, live and retired
    // alike, plus the ones the caller's drafts shadow, folded the way a
    // path's skill name is.
    let mut owned: BTreeSet<String> = input
        .shadowed_skill_names
        .iter()
        .map(|name| name.to_ascii_lowercase())
        .collect();
    let mut first_referent: BTreeMap<&str, &EngramFacts> = BTreeMap::new();

    for fact in &input.engrams {
        let claim = fact.analyzes.as_deref();
        if let Some(name) = &fact.skill_name {
            owned.insert(name.to_ascii_lowercase());
        }
        for path in fact.asset_refs.iter().map(String::as_str).chain(claim) {
            referenced.insert(path);
        }
        if fact.is_retired() {
            continue;
        }
        if let Some(claim) = claim {
            claimed_live.insert(claim);
        }
        for path in &fact.asset_refs {
            // Input order decides the anchor, so the same domain always hangs
            // the finding on the same engram.
            first_referent.entry(path.as_str()).or_insert(fact);
        }

        // V107: a reference or a claim naming a file the domain does not hold.
        // One finding per engram rather than per path, because the work is one
        // pass over that engram's references.
        let mut missing: BTreeMap<&str, (bool, bool)> = BTreeMap::new();
        for path in &fact.asset_refs {
            if !rows.contains_key(path.as_str()) {
                missing.entry(path.as_str()).or_default().0 = true;
            }
        }
        // A claim on its own counts, not only a claim beside a body reference:
        // an `analyzes` pointing at nothing is a promise the engram cannot
        // keep, and the evidence below names the claim as where the missing
        // path was written, which is what tells the two cases apart.
        if let Some(claim) = claim
            && !rows.contains_key(claim)
        {
            missing.entry(claim).or_default().1 = true;
        }
        if !missing.is_empty() {
            let listed = join_semis(missing.iter().map(|(path, (body, claimed))| {
                let how = match (body, claimed) {
                    (true, true) => "referenced in the body and claimed by analyzes",
                    (true, false) => "referenced in the body",
                    _ => "claimed by analyzes",
                };
                format!("{path} {how}")
            }));
            let (found, held) = if missing.len() == 1 {
                (
                    "points at an attachment that is not there".to_string(),
                    format!("nothing in {} holds that path", fact.domain),
                )
            } else {
                (
                    format!("points at {} attachments that are not there", missing.len()),
                    format!("nothing in {} holds those paths", fact.domain),
                )
            };
            report.findings.push(
                Finding::about("V107", fact)
                    .with(
                        Class::Judgment,
                        found,
                        format!("{listed}; {held}"),
                        join_semis(missing.keys()),
                    )
                    .scoped(missing.keys().map(|p| (*p).to_string())),
            );
        }

        // V008: the engram captured one version of the file and the file has
        // moved on. A claim with no recorded hash is nothing to compare, never
        // a change.
        if let Some(claim) = claim
            && let Some(row) = rows.get(claim)
            && let Some(recorded) = fact
                .analyzed_hash
                .as_deref()
                .map(str::trim)
                .filter(|h| !h.is_empty())
            && !recorded.eq_ignore_ascii_case(&row.sha256)
        {
            report.findings.push(
                Finding::about("V008", fact)
                    .with(
                        Class::Judgment,
                        "the attachment changed after this engram captured it".to_string(),
                        format!(
                            "analyzes {claim}; analyzed_hash {}.. but the attachment is now {}..",
                            short_hash(recorded),
                            short_hash(&row.sha256)
                        ),
                        format!("analyzed_hash: {}", row.sha256),
                    )
                    // The path, not the hash: acknowledging "this engram is
                    // allowed to lag this file" should survive the file
                    // changing again, and stop when the claim moves.
                    .scoped([claim.to_string()]),
            );
        }
    }

    for (path, row) in &rows {
        // A stamp nobody can read is a stamp no grace period can measure, so
        // the file is left alone rather than called stale on a guess.
        let Some(modified) = attachment_date(&row.modified) else {
            continue;
        };
        if modified >= input.today {
            continue;
        }
        let described = format!(
            "{path}; {}, {} bytes; modified {}",
            row.mime,
            row.size,
            modified.ymd()
        );

        // A skill engram owns its folder: its files are neither orphans nor
        // unanalyzed while the engram exists.
        if crystalline_core::skill_engram::skill_name_of_asset(path)
            .is_some_and(|name| owned.contains(&name))
        {
            continue;
        }

        // V108: nothing in the domain says this file is part of its teaching.
        if !referenced.contains(path) {
            report
                .findings
                .push(Finding::about_attachment("V108", &input.domain, path).with(
                    Class::Judgment,
                    "no engram references or claims this attachment".to_string(),
                    format!("{described}; no engram references or claims it"),
                    format!("delete {path} or analyze it into an engram that references it"),
                ));
            continue;
        }

        // V007: an engram shows the file to a reader but nothing says anybody
        // read it into knowledge.
        if claimed_live.contains(path) {
            continue;
        }
        let Some(anchor) = first_referent.get(path) else {
            continue;
        };
        report.findings.push(
            Finding::about("V007", anchor)
                .with(
                    Class::Judgment,
                    "shown to a reader but never captured as knowledge".to_string(),
                    format!("{described}; no engram claims it via analyzes"),
                    format!("analyzes: {path} and analyzed_hash: {}", row.sha256),
                )
                .scoped([(*path).to_string()]),
        );
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// The date an attachment's RFC 3339 `modified` stamp falls on, or `None` when
/// the stamp does not parse. Absence fails quiet: a row nobody can date is
/// never called orphaned or unanalyzed.
fn attachment_date(modified: &str) -> Option<Day> {
    time::parse_rfc3339(modified.trim()).map(|dt| dt.day())
}

/// The first eight characters of a hash, which is as much as evidence needs to
/// show that two hashes differ. Shorter input is quoted whole rather than
/// padded, so a hand-written `analyzed_hash` reads back as what was written.
fn short_hash(hex: &str) -> String {
    hex.chars().take(8).collect()
}

/// The member a cluster finding attaches to: the highest salience, ties broken
/// by the lowest address so the pick is deterministic. Returns an index into
/// `live`.
fn leader(live: &[&EngramFacts], members: &[usize]) -> Option<usize> {
    members.iter().copied().max_by(|a, b| {
        let sa = live[*a].salience.filter(|s| s.is_finite()).unwrap_or(0.0);
        let sb = live[*b].salience.filter(|s| s.is_finite()).unwrap_or(0.0);
        sa.total_cmp(&sb)
            .then_with(|| live[*b].address().cmp(&live[*a].address()))
    })
}

/// Join items with `; `, the separator every list-bearing cell uses. Commas
/// are avoided so a rendered table cell stays unquoted.
fn join_semis(items: impl Iterator<Item = impl std::fmt::Display>) -> String {
    items.map(|i| i.to_string()).collect::<Vec<_>>().join("; ")
}

/// The `Q001` predicate: non-blank body lines outside fenced code, with the
/// core parser's fence rule ([`crystalline_core::FenceTracker`]).
///
/// Public because `V106` is not its only reader: `split_engram` refuses a
/// selection that would leave the source below [`MIN_CONTENT_LINES`], and that
/// refusal has to count lines exactly the way the rule that would flag the
/// result counts them.
pub fn content_line_count(body: &str) -> usize {
    let mut fence = crystalline_core::FenceTracker::new();
    body.split('\n')
        .map(|raw| raw.trim_end_matches('\r'))
        .filter(|text| !fence.in_fence(text) && !text.trim().is_empty())
        .count()
}

#[cfg(test)]
mod tests;

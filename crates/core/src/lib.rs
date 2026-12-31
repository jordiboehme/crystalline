//! `crystalline-core` holds the parts of Crystalline that must stay static:
//! the Engram markdown format, permalink and address logic, the Manifest
//! model, Picoschema and configuration types. This crate intentionally has
//! no async, database or ML dependencies, so `crystalline verify` and
//! `crystalline prompt system` can run without a service, a socket or a
//! network connection.
//!
//! The format is Google OKF v0.2 (markdown plus YAML frontmatter, only
//! `type` required, unknown keys preserved, write provenance recorded as
//! `generated: { by, at }` with the legacy v0.1 `timestamp` still read)
//! extended with Crystalline observations, relations, cross-domain wikilinks
//! and temporal metadata.

// A failed print is a panic, and these crates run in the daemon: use
// `say_err!` or a log line.
#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

/// The crate version, re-exported from the value Cargo embeds at build
/// time so callers do not need to depend on `env!` directly.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod account;
pub mod addon;
pub mod address;
pub mod attachment;
pub mod automation;
pub mod base;
pub mod config;
pub mod conventional;
pub mod desktop_extension;
pub mod desktop_record;
pub mod emit;
pub mod engram;
pub mod file_stat;
pub mod folders;
pub mod frontmatter;
pub mod harness;
mod headings;
pub mod import;
pub mod index;
pub mod jsonc_edit;
pub mod kept;
pub mod kind;
pub mod layout;
pub mod line_endings;
pub mod linked;
mod lock_file;
pub mod log_format;
pub mod log_limit;
pub mod manifest;
pub mod manifest_view;
pub mod markdown;
pub mod metrics;
pub mod names;
pub mod owner_only;
pub mod parse;
pub mod path;
pub mod program;
pub mod prompt;
pub mod provision;
pub mod reflection;
pub mod relink;
pub mod say;
pub mod schema;
pub mod secret_env;
pub mod served_skill;
pub mod similarity;
pub mod skill_count;
pub mod skill_engram;
pub mod skills;
pub mod tags;
pub mod temporal;
pub mod text;
pub mod thread_env;
pub mod threads;
pub mod time;
pub mod tree;
pub mod update;
pub mod verify;
pub mod version;
pub mod yaml;

pub use address::{
    CrystallineUrl, LinkResolver, LookupTable, Resolution, ResolvedRef, path_permalink,
    permalink_folder, slugify, validate_permalink,
};
pub use attachment::{
    ASSETS_FOLDER, ASSETS_PREFIX, AssetPathError, AssetSkip, MAX_ATTACHMENT_BYTES, asset_mime,
    attachment_mime, canonical_asset_path, find_asset_refs, indexed_asset_path,
    is_inline_attachment_mime, is_text_attachment_mime, is_under_assets, validate_asset_path,
};
pub use emit::emit_engram;
pub use engram::{
    EVOLVE_ACK_KEY, Engram, EvolveAck, Frontmatter, Generated, Heading, LinkForm, LinkTarget,
    META_KEY_MAX_BYTES, META_VALUE_MAX_BYTES, Observation, RECOMMENDED_STATUSES, RECOMMENDED_TYPES,
    RETIRED_STATUSES, Relation, SchemaDef, TENTATIVE_STATUSES, Verification, Verified, WikiLink,
    is_retired_status, is_tentative_status, meta_value_text,
};
pub use harness::profile::{
    CommandSpelling, EntryShape, HarnessRoots, HookDialect, HostSignal, McpStyle, PathSpec,
    PointerStyle, SessionFormat, TimeoutUnit,
};
pub use harness::{DeliveryEvidence, SkillDelivery, SkillDeliveryOverride};
pub use harness::{HarnessKind, HarnessPaths, HarnessProfile, artifact_base, harness_paths};
pub use index::{
    INDEX_FILE, IndexEntry, LOG_FILE, OKF_VERSION, is_generated_index, is_index_file,
    is_index_path, is_reserved_file, is_reserved_path, render_index,
};
pub use kind::ContentKind;
pub use layout::{
    DomainLayout, EngramRow, PathClass, ReflectionMode, is_pending_engram, slash_rel,
};
pub use line_endings::{NotUtf8, to_lf, utf8_to_lf, with_line_endings_of};
pub use manifest::{
    ArtifactType, DOMAIN_NAME_KEY, EVOLVE_HOME_KEY, EVOLVE_TRIGGER_KEY, GENERATED_INDEXES_KEY,
    GeneratedIndexes, Manifest, PROVISIONING_KEY, PolicyKey, PolicyKind, PolicyRole, ProblemKind,
    ProvisioningDecl, ProvisioningDefault, ProvisioningProblem, ProvisioningSection, READ_ONLY_KEY,
    REFLECT_TRIGGER_KEY, REFLECTION_HOME_KEY, REFLECTION_KEY, ReadOnly, ReflectionSwitch,
    SHARING_KEY, Sharing, StarterStanza, TEAM_KEY, TagAliasDecl, TagAliasProblem,
    TagAliasProblemKind, TagAliasSection, TeamForge, Trigger, append_tag_alias,
    changed_policy_keys, domain_name_at, domain_name_of_source, evolve_home_at,
    evolve_home_of_source, generated_indexes_at, in_root_artifact_dirs, manifest_template,
    policy_registry, provisioning_default_at, read_only_at, read_only_of_source, reflection_at,
    reflection_home_at, set_team_marker, settle_evolve_home_claim, sharing_at, starter_stanzas,
    tag_alias_pairs, team_at, team_of_source, validate_evolve_home, validate_reflection_home,
};
pub use markdown::{
    CALLOUT_KINDS, MarkdownFinding, STATUS_COLOURS, lint_engram_source, lint_markdown,
};
pub use names::{NameInput, NameTable};
pub use parse::{
    FenceTracker, LosslessEngram, PARSE_GENERATION, ParseError, parse_engram,
    parse_engram_lossless, wikilinks_by_line,
};
pub use path::fold_path_case;
pub use prompt::{
    CONNECTOR_SNIPPET, INSTRUCTIONS_BUDGET, PromptDomain, PromptOutput, TOON_INSTRUCTIONS_NOTE,
    behavior_bullets, generate_prompt, generate_prompt_unscoped, render_instructions, render_json,
    render_minimal_instructions, render_text, scope_hint,
};
pub use provision::{
    ActionStatus, Agent, ArtifactAction, ArtifactFile, Command, DeferringMcpRunner, DeliveryRow,
    DesiredFile, DesiredMcp, DesiredPayload, DesiredSet, DomainArtifacts, DomainSources,
    HarnessState, InstalledFile, InstalledMcp, McpArtifact, McpOutcome, McpRunner,
    ProvisionReceipt, SourceStamp, delivery_row, desired_set, harness_supports,
    harnesses_with_hooks, harnesses_with_mcp_skills, is_plain_component, lock_install_receipt,
    reconcile_harness, record_skills_list_seen, resolve_source_roots, scan_domain, skill_delivery,
};
pub use schema::{
    FieldDecl, FieldType, ScalarType, Schema, SchemaDrift, SchemaIssue, ValidationMode,
};
pub use served_skill::{BUILT_IN_SKILL_PREFIX, ServedSkill, SkillFile, SkillOrigin};
pub use similarity::{
    WORD_BIGRAM_FLOOR, dice_coefficient, near_duplicate, normalize, word_bigram_dice,
};
pub use skills::{SKILL_ASSETS, SkillAsset, skill};
pub use tags::{fold_tag, is_lower_hyphen, retag};
pub use temporal::{
    DATE_FIELDS, DateFieldError, VerifiedFieldError, normalize_temporal_fields, normalize_verified,
};
pub use text::plural;
pub use verify::{Issue, Severity, VerifyOptions, VerifyReport, verify_paths};
pub use yaml::YamlValue;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_non_empty() {
        assert!(!VERSION.is_empty());
    }

    #[test]
    fn recommended_sets_are_populated() {
        assert!(RECOMMENDED_TYPES.contains(&"engram"));
        assert!(RECOMMENDED_STATUSES.contains(&"current"));
    }

    /// The tentative check ignores case and surrounding blanks, since a
    /// status is free form and `Proposed` says what `proposed` says.
    #[test]
    fn the_tentative_check_ignores_case() {
        for status in ["proposed", "Proposed", "OPEN", " poc ", "Idea", "draft"] {
            assert!(is_tentative_status(status), "{status:?}");
        }
        for status in ["stable", "Stable", "deprecated", "", "drafted", "opened"] {
            assert!(!is_tentative_status(status), "{status:?}");
        }
    }

    /// Every tentative status is a recommended one, so the write_engram
    /// description suggests it and verify's `T002` stays quiet about it.
    #[test]
    fn every_tentative_status_is_recommended() {
        for status in TENTATIVE_STATUSES {
            assert!(RECOMMENDED_STATUSES.contains(&status), "{status}");
        }
    }
}

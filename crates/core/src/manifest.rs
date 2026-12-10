//! The Manifest model.
//!
//! A MANIFEST Engram sits at a domain root and drives routing. It must carry an
//! H2 `Scope` and an H2 `When to Use` section (matched case-insensitively after
//! trimming whitespace). Each section contributes its zero-indent bullets;
//! `When to Use` bullets are the routing input, falling back to `Scope`.

use std::path::{Path, PathBuf};

use indexmap::IndexMap;

use crate::automation::Loop;
use crate::config::registration::validate_domain_name;
use crate::engram::Engram;
use crate::parse::{FenceTracker, body_lines, locate, parse_engram, parse_heading};
use crate::tags::is_lower_hyphen;
use crate::yaml::YamlValue;

const SCOPE: &str = "scope";
const WHEN_TO_USE: &str = "when to use";
const PROVISIONING: &str = "provisioning";
const TAG_ALIASES: &str = "tag aliases";

/// The MANIFEST frontmatter key a domain declares its generated-index policy
/// under. A switch rather than a list, which is why it lives in the
/// frontmatter instead of beside the four H2 sections.
pub const GENERATED_INDEXES_KEY: &str = "generated_indexes";

/// The `generated_indexes` value that keeps the listings at home.
const GENERATED_INDEXES_LOCAL: &str = "local";

/// The `generated_indexes` value that lets the listings travel.
const GENERATED_INDEXES_SHARED: &str = "shared";

/// The MANIFEST frontmatter key a domain declares how a share reaches the
/// team under: a proposal the team reviews, or a commit straight onto the
/// connected branch. A switch, like [`GENERATED_INDEXES_KEY`], which is why
/// it lives in the frontmatter rather than beside the H2 sections.
pub const SHARING_KEY: &str = "sharing";

/// The `sharing` value that opens a proposal for review: the default.
const SHARING_PROPOSAL: &str = "proposal";

/// The `sharing` value that commits straight onto the connected branch.
const SHARING_DIRECT: &str = "direct";

/// The MANIFEST frontmatter key a domain declares its canonical name under:
/// the name this domain is known by everywhere, which content addresses it
/// with regardless of what any one machine calls it locally. Free text
/// rather than a switch, which is why it needs [`PolicyKind::Text`] beside
/// the choice kind the switches in the registry use.
pub const DOMAIN_NAME_KEY: &str = "domain_name";

/// The MANIFEST frontmatter key a domain switches its Reflection on with: a
/// tree of documents for people under `reflections/`, written at the level
/// the domain's `PACT.md` agrees on. A switch, like [`SHARING_KEY`].
pub const REFLECTION_KEY: &str = "reflection";

/// The `reflection` value that keeps the folder an ordinary folder: the default.
const REFLECTION_OFF: &str = "off";

/// The `reflection` value that turns `reflections/` into the domain's Reflection.
const REFLECTION_ON: &str = "on";

/// The MANIFEST frontmatter key naming the one instance a shared domain's
/// Reflection lives on: that instance's `service.public_url`, as an origin.
/// Written by the engine when Reflection is switched on for a domain
/// connected to GitHub; never typed by hand.
pub const REFLECTION_HOME_KEY: &str = "reflection_home";

/// The MANIFEST frontmatter key naming the one instance whose scheduled
/// evolve runs work a team domain: that instance's `service.public_url`, as
/// an origin, in the spelling [`validate_evolve_home`] holds it to. Written
/// by the engine when the first scheduled evolve run takes its lease at an
/// instance with an address, and carried by that run's pull request; never
/// typed by hand. Every other clone of the team domain refuses a scheduled
/// run and names the home, so five laptops with a copy each do not open
/// five pull requests for the same findings. A local or virtual domain
/// ignores it.
pub const EVOLVE_HOME_KEY: &str = "evolve_home";

/// Declare `name` as the domain's canonical name in MANIFEST `source`: an
/// existing [`DOMAIN_NAME_KEY`] key, however it is spelled, is rewritten in
/// place, a missing one goes right after `title`, where a person adding it
/// by hand usually puts it. Two writers that pick the same place leave a
/// merge nothing to reconcile. A frontmatter that cannot be cut into key
/// blocks (flow style) is left as it is; see
/// [`crate::emit::set_frontmatter_field_after`].
pub fn set_declared_name(source: &str, name: &str) -> String {
    crate::emit::set_frontmatter_field_after(source, DOMAIN_NAME_KEY, name, "title")
}

/// Whether [`set_declared_name`] can write a name into MANIFEST `source`:
/// true when it has no frontmatter (a block is created) or one that cuts
/// into key blocks, false for flow style and anything else it leaves as it
/// is.
pub fn can_declare_name(source: &str) -> bool {
    crate::frontmatter::split_frontmatter(source)
        .is_none_or(|parts| crate::frontmatter::key_blocks(parts.yaml).is_some())
}

/// The MANIFEST frontmatter key a domain declares itself read-only under. A
/// switch, like [`SHARING_KEY`]: while it says `on`, every change to the
/// domain through Crystalline is refused, whoever asks, and the only change
/// accepted is its owner switching it back to `off`. Pulls from the team
/// still apply, since the team repository stays the authority.
pub const READ_ONLY_KEY: &str = "read_only";

/// The `read_only` value that leaves the domain open: the default.
const READ_ONLY_OFF: &str = "off";

/// The `read_only` value that refuses every change.
const READ_ONLY_ON: &str = "on";

/// The MANIFEST frontmatter key a domain switches the reflect loop's webhook
/// on with: while it says `webhook`, the instance sends a signed webhook when
/// reflect work is waiting. A switch, like [`SHARING_KEY`].
pub const REFLECT_TRIGGER_KEY: &str = "reflect_trigger";

/// The MANIFEST frontmatter key that does the same for the evolve loop, when
/// maintenance findings pile up.
pub const EVOLVE_TRIGGER_KEY: &str = "evolve_trigger";

/// The trigger value that sends nothing: the default.
const TRIGGER_OFF: &str = "off";

/// The trigger value that sends the signed webhook.
const TRIGGER_WEBHOOK: &str = "webhook";

/// The MANIFEST frontmatter key that marks a domain as a team domain shared
/// through a forge: the value names the forge ([`TeamForge`]), and an absent
/// key is a domain nobody declared shared. Written by the engine, like
/// [`REFLECTION_HOME_KEY`], and never typed by hand: the next share from an
/// instance connected to GitHub adds it, into the folder of a domain that
/// takes changes directly and into the proposal of one that reviews
/// changes, where it goes through the review like any other line.
///
/// It exists for one reader that cannot ask the instance which domains are
/// connected: a plain clone of the team repository, registered as a local
/// domain. Such a clone has no origin, so nothing else tells it that its
/// Reflection belongs to the team server, and a personal backup repository
/// of a local domain (a `.git` folder with a GitHub remote, but no marker)
/// must keep working exactly as before. The engine refuses to switch
/// Reflection on, and the Reflection gate refuses to serve one, for a domain
/// that carries this marker and is not connected here.
pub const TEAM_KEY: &str = "team";

/// The `team` value of a domain shared through GitHub.
const TEAM_GITHUB: &str = "github";

/// The MANIFEST frontmatter key that says what a person who made no
/// provisioning decision gets. A switch, like [`SHARING_KEY`]: while it says
/// `allow`, the domain counts as allowed for everybody who did not decide,
/// exactly as `crystalline provision allow` would. A person's own decision
/// always wins. Not the `## Provisioning` section, which names the folders
/// the domain ships ([`Manifest::provisioning`]).
pub const PROVISIONING_KEY: &str = "provisioning";

/// The `provisioning` value that waits for each person's decision: the
/// default.
const PROVISIONING_ASK: &str = "ask";

/// The `provisioning` value that allows what the domain ships until a person
/// decides otherwise.
const PROVISIONING_ALLOW: &str = "allow";

/// The starter MANIFEST engram for a new domain: valid frontmatter and the two
/// required routing sections (`Scope`, `When to Use`) plus a `Notes for Agents`
/// section, all as prompts to fill in. `today` is a pre-formatted `%Y-%m-%d`
/// date so this stays free of a time dependency. Shared by `domain init`,
/// `domain add --virtual` and the MCP `add_domain` tool so every scaffold looks
/// the same.
pub fn manifest_template(name: &str, today: &str) -> String {
    let text = format!(
        "---\n\
type: manifest\n\
title: {name}\n\
permalink: manifest\n\
tags:\n  - manifest\n\
status: stable\n\
recorded_at: {today}\n\
---\n\n\
# {name}\n\n\
## Scope\n\n\
- Describe the knowledge this domain covers\n\n\
## When to Use\n\n\
- Describe when an agent should route here\n\n\
## Notes for Agents\n\n\
- Add guidance for agents working in this domain\n\
- Note the folder layout new engrams should reuse\n"
    );
    if validate_domain_name(name).is_ok() {
        set_declared_name(&text, name)
    } else {
        text
    }
}

/// A parsed Manifest: the H2 sections and their top-level bullets, plus the
/// frontmatter switches a domain declares.
#[derive(Debug, Clone, PartialEq)]
pub struct Manifest {
    /// Canonical H2 section key (lowercased, whitespace-collapsed) to its
    /// zero-indent bullets, in document order. The first of any duplicate H2
    /// wins.
    pub sections: IndexMap<String, Vec<String>>,
    /// The [`GENERATED_INDEXES_KEY`] frontmatter value as written, rendered
    /// to text, or `None` when the key is absent. Private because reading it
    /// raw is almost never what a caller wants: go through
    /// [`Manifest::generated_indexes`] for the effective policy, and through
    /// [`Manifest::declared_generated_indexes`] only to report on what the
    /// MANIFEST literally says.
    generated_indexes: Option<String>,
    /// The [`SHARING_KEY`] frontmatter value as written, or `None` when the
    /// key is absent. Private for the reason `generated_indexes` is: go
    /// through [`Manifest::sharing`] for the policy in force and through
    /// [`Manifest::declared_sharing`] only to report on the text.
    sharing: Option<String>,
    /// The [`READ_ONLY_KEY`] frontmatter value as written, or `None` when the
    /// key is absent. Private for the reason `sharing` is: go through
    /// [`Manifest::read_only`] for the switch in force and through
    /// [`Manifest::declared_read_only`] only to report on the text.
    read_only: Option<String>,
    /// The [`DOMAIN_NAME_KEY`] frontmatter value as written, rendered to
    /// text, or `None` when the key is absent. Private for the reason
    /// `generated_indexes` is: go through [`Manifest::domain_name`] for the
    /// name a caller may actually use and through
    /// [`Manifest::declared_domain_name`] only to report on the text.
    declared_domain_name: Option<String>,
    /// The [`DOMAIN_NAME_KEY`] value, but only when it was written as a YAML
    /// string (not a bare number, boolean or null that happens to look like
    /// one) and it passes [`validate_domain_name`]. `None` otherwise -
    /// absent, the wrong shape or an invalid name are all indistinguishable
    /// to a caller that only wants a usable name.
    domain_name: Option<String>,
    /// Whether a declared `domain_name` was written as a YAML string at all,
    /// valid or not. Crate-private: the only reader is the M008 verify rule,
    /// which needs to tell "declared as text but not a valid name" (echo
    /// [`validate_domain_name`]'s own sentence) apart from "declared as
    /// something other than text" (a number, boolean, null, list or
    /// mapping), and [`Manifest::domain_name`] collapses both to `None`.
    domain_name_is_string: bool,
    /// The [`REFLECTION_KEY`] value as written, or `None` when absent. Read
    /// through [`Manifest::reflection`].
    reflection: Option<String>,
    /// The [`REFLECTION_HOME_KEY`] value as written, or `None` when absent.
    /// Read through [`Manifest::reflection_home`].
    reflection_home: Option<String>,
    /// The [`REFLECT_TRIGGER_KEY`] value as written, or `None` when absent.
    /// Read through [`Manifest::trigger`].
    reflect_trigger: Option<String>,
    /// The [`EVOLVE_TRIGGER_KEY`] value as written, or `None` when absent.
    /// Read through [`Manifest::trigger`].
    evolve_trigger: Option<String>,
    /// The [`TEAM_KEY`] value as written, or `None` when absent. Read
    /// through [`Manifest::team`].
    team: Option<String>,
    /// The [`EVOLVE_HOME_KEY`] value as written, or `None` when absent.
    /// Read through [`Manifest::evolve_home`].
    evolve_home: Option<String>,
    /// The [`PROVISIONING_KEY`] value as written, or `None` when absent.
    /// Read through [`Manifest::provisioning_default`].
    provisioning_default: Option<String>,
}

impl Manifest {
    /// Build a Manifest from an Engram and its source text.
    pub fn from_engram(engram: &Engram, source: &str) -> Manifest {
        let (_, _, body_start) = locate(source);
        let body = &source[body_start..];
        let body_line_start = source[..body_start].bytes().filter(|b| *b == b'\n').count() + 1;
        // Frontmatter VALIDATION belongs to verify; the switches a domain
        // declares there are read here, verbatim, and interpreted by the
        // accessors below.
        let generated_indexes = engram
            .frontmatter
            .extra
            .get(GENERATED_INDEXES_KEY)
            .map(scalar_text);
        let sharing = engram.frontmatter.extra.get(SHARING_KEY).map(scalar_text);
        let read_only = engram.frontmatter.extra.get(READ_ONLY_KEY).map(scalar_text);
        let reflection = engram
            .frontmatter
            .extra
            .get(REFLECTION_KEY)
            .map(scalar_text);
        let reflection_home = engram
            .frontmatter
            .extra
            .get(REFLECTION_HOME_KEY)
            .map(scalar_text);
        let reflect_trigger = engram
            .frontmatter
            .extra
            .get(REFLECT_TRIGGER_KEY)
            .map(scalar_text);
        let evolve_trigger = engram
            .frontmatter
            .extra
            .get(EVOLVE_TRIGGER_KEY)
            .map(scalar_text);
        let team = engram.frontmatter.extra.get(TEAM_KEY).map(scalar_text);
        let evolve_home = engram
            .frontmatter
            .extra
            .get(EVOLVE_HOME_KEY)
            .map(scalar_text);
        let provisioning_default = engram
            .frontmatter
            .extra
            .get(PROVISIONING_KEY)
            .map(scalar_text);
        let domain_name_extra = engram.frontmatter.extra.get(DOMAIN_NAME_KEY);
        let declared_domain_name = domain_name_extra.map(scalar_text);
        let domain_name_is_string = matches!(domain_name_extra, Some(YamlValue::String(_)));
        let domain_name = domain_name_extra.and_then(|value| match value {
            YamlValue::String(s) if validate_domain_name(s).is_ok() => Some(s.clone()),
            _ => None,
        });

        let mut sections: IndexMap<String, Vec<String>> = IndexMap::new();
        let mut current: Option<String> = None;

        for bl in body_lines(body, body_line_start) {
            if bl.in_fence {
                continue;
            }
            if let Some((level, text)) = parse_heading(bl.text) {
                if level == 2 {
                    let key = section_key(&text);
                    if sections.contains_key(&key) {
                        // First duplicate H2 wins: ignore the later section.
                        current = None;
                    } else {
                        sections.insert(key.clone(), Vec::new());
                        current = Some(key);
                    }
                } else if level < 2 {
                    // A new top-level section ends bullet collection.
                    current = None;
                }
                continue;
            }
            if let Some(key) = &current
                && let Some(bullet) = zero_indent_bullet(bl.text)
                && let Some(list) = sections.get_mut(key)
            {
                list.push(bullet.to_string());
            }
        }

        Manifest {
            sections,
            generated_indexes,
            sharing,
            read_only,
            declared_domain_name,
            domain_name,
            domain_name_is_string,
            reflection,
            reflection_home,
            reflect_trigger,
            evolve_trigger,
            team,
            evolve_home,
            provisioning_default,
        }
    }

    /// The `Scope` bullets, if the section is present.
    pub fn scope(&self) -> &[String] {
        self.sections
            .get(SCOPE)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// The `When to Use` bullets, if the section is present.
    pub fn when_to_use(&self) -> &[String] {
        self.sections
            .get(WHEN_TO_USE)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// The routing bullets: `When to Use` bullets, falling back to `Scope` when
    /// `When to Use` is absent or empty.
    pub fn routing_bullets(&self) -> &[String] {
        let wtu = self.when_to_use();
        if wtu.is_empty() { self.scope() } else { wtu }
    }

    /// Whether the required `Scope` section is present.
    pub fn has_scope(&self) -> bool {
        self.sections.contains_key(SCOPE)
    }

    /// Whether the required `When to Use` section is present.
    pub fn has_when_to_use(&self) -> bool {
        self.sections.contains_key(WHEN_TO_USE)
    }

    /// The required sections that are missing, by canonical name.
    pub fn missing_required_sections(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if !self.has_scope() {
            missing.push("Scope");
        }
        if !self.has_when_to_use() {
            missing.push("When to Use");
        }
        missing
    }

    /// The `Provisioning` section, if present. `None` means the section is
    /// absent from the MANIFEST; `Some` means it is present, even when empty
    /// or made entirely of problem bullets. Parsing a bullet never fails: one
    /// that cannot become a [`ProvisioningDecl`] is kept as a
    /// [`ProvisioningProblem`] instead, so a caller can surface it without a
    /// MANIFEST-wide parse error.
    pub fn provisioning(&self) -> Option<ProvisioningSection> {
        let bullets = self.sections.get(PROVISIONING)?;
        let mut decls: Vec<ProvisioningDecl> = Vec::new();
        let mut problems: Vec<ProvisioningProblem> = Vec::new();

        for bullet in bullets {
            match parse_provisioning_bullet(bullet) {
                Ok(decl) => {
                    if decls.iter().any(|d| d.kind == decl.kind) {
                        problems.push(ProvisioningProblem {
                            kind: ProblemKind::DuplicateType,
                            bullet: bullet.clone(),
                            reason: format!(
                                "duplicate `{}` declaration, the first one wins",
                                decl.kind.id()
                            ),
                        });
                    } else {
                        decls.push(decl);
                    }
                }
                Err((kind, reason)) => problems.push(ProvisioningProblem {
                    kind,
                    bullet: bullet.clone(),
                    reason,
                }),
            }
        }

        Some(ProvisioningSection { decls, problems })
    }

    /// The `Tag Aliases` section, if present. `None` means the section is
    /// absent from the MANIFEST; `Some` means it is present, even when empty
    /// or made entirely of problem bullets. Parsing never fails: a bullet that
    /// cannot become a clean [`TagAliasDecl`] is recorded as a
    /// [`TagAliasProblem`] instead, so a caller can surface it without a
    /// MANIFEST-wide parse error.
    ///
    /// Each bullet is `old -> canonical`. The alias side is deliberately never
    /// linted, since recording a non-canonical old name like `multi_word` is
    /// the whole point. The canonical side is: a target that is not
    /// lowercase-with-hyphens is a [`TagAliasProblemKind::NonCanonicalTarget`]
    /// problem but the decl is still kept, because the derived index folds the
    /// target anyway. A mapping whose canonical is itself another mapping's
    /// alias is a [`TagAliasProblemKind::ChainedAlias`]; it too is kept, and
    /// resolution deliberately stays a single hop.
    pub fn tag_aliases(&self) -> Option<TagAliasSection> {
        let bullets = self.sections.get(TAG_ALIASES)?;
        let mut decls: Vec<TagAliasDecl> = Vec::new();
        let mut decl_bullets: Vec<String> = Vec::new();
        let mut problems: Vec<TagAliasProblem> = Vec::new();

        for bullet in bullets {
            match parse_tag_alias_bullet(bullet) {
                Ok(decl) => {
                    if let Some(existing) = decls
                        .iter()
                        .find(|d| d.alias.to_lowercase() == decl.alias.to_lowercase())
                    {
                        if existing.canonical.to_lowercase() == decl.canonical.to_lowercase() {
                            // Exact duplicate pair: silently dropped.
                        } else {
                            problems.push(TagAliasProblem {
                                kind: TagAliasProblemKind::DuplicateAlias,
                                bullet: bullet.clone(),
                                reason: format!(
                                    "`{}` is already aliased to `{}`, the first mapping wins",
                                    decl.alias, existing.canonical
                                ),
                            });
                        }
                        continue;
                    }
                    if !is_lower_hyphen(&decl.canonical) {
                        problems.push(TagAliasProblem {
                            kind: TagAliasProblemKind::NonCanonicalTarget,
                            bullet: bullet.clone(),
                            reason: format!(
                                "canonical `{}` is not a lowercase-with-hyphens tag",
                                decl.canonical
                            ),
                        });
                        // Decl kept: the derived index folds the target anyway.
                    }
                    decl_bullets.push(bullet.clone());
                    decls.push(decl);
                }
                Err((kind, reason)) => problems.push(TagAliasProblem {
                    kind,
                    bullet: bullet.clone(),
                    reason,
                }),
            }
        }

        // A mapping whose canonical is itself some mapping's alias is a chain.
        // The decl is kept but flagged, and resolution stays a single hop.
        for (decl, bullet) in decls.iter().zip(&decl_bullets) {
            let canonical_f = decl.canonical.to_lowercase();
            if decls.iter().any(|d| d.alias.to_lowercase() == canonical_f) {
                problems.push(TagAliasProblem {
                    kind: TagAliasProblemKind::ChainedAlias,
                    bullet: bullet.clone(),
                    reason: format!(
                        "canonical `{}` is itself an alias, resolution stays a single hop",
                        decl.canonical
                    ),
                });
            }
        }

        Some(TagAliasSection { decls, problems })
    }

    /// The `generated_indexes` declaration exactly as the frontmatter writes
    /// it, or `None` when the key is absent. For reporting on the MANIFEST -
    /// a verify finding naming a value nobody recognizes - never for deciding
    /// behaviour: [`Manifest::generated_indexes`] is what decides.
    pub fn declared_generated_indexes(&self) -> Option<&str> {
        self.generated_indexes.as_deref()
    }

    /// Whether this domain's generated directory indexes travel with a share.
    ///
    /// [`GeneratedIndexes::Local`] unless the frontmatter says `shared` in
    /// exactly that spelling. An absent key is `local`, and so is a value
    /// nobody recognizes: a typo must never quietly publish files the domain
    /// did not ask to publish, so the unrecognized case lands on the safe
    /// side and is reported by verify rule `M006` instead of being obeyed.
    pub fn generated_indexes(&self) -> GeneratedIndexes {
        match self.generated_indexes.as_deref() {
            Some(GENERATED_INDEXES_SHARED) => GeneratedIndexes::Shared,
            _ => GeneratedIndexes::Local,
        }
    }

    /// The `sharing` declaration exactly as the frontmatter writes it, or
    /// `None` when the key is absent. For reporting only, never for deciding
    /// behaviour: [`Manifest::sharing`] is what decides.
    pub fn declared_sharing(&self) -> Option<&str> {
        self.sharing.as_deref()
    }

    /// How a share of this domain reaches the team.
    ///
    /// [`Sharing::Direct`] only when the frontmatter says `direct` in exactly
    /// that spelling. An absent key is `proposal`, and so is a value nobody
    /// recognizes: the safe side is the reviewed one, since a typo must never
    /// turn a review step off. The unrecognized case is reported by verify
    /// rule `M007` instead of being obeyed.
    pub fn sharing(&self) -> Sharing {
        match self.sharing.as_deref() {
            Some(SHARING_DIRECT) => Sharing::Direct,
            _ => Sharing::Proposal,
        }
    }

    /// The `read_only` declaration exactly as the frontmatter writes it, or
    /// `None` when the key is absent. For reporting only, never for deciding
    /// behaviour: [`Manifest::read_only`] is what decides.
    pub fn declared_read_only(&self) -> Option<&str> {
        self.read_only.as_deref()
    }

    /// Whether this domain refuses every change through Crystalline.
    ///
    /// [`ReadOnly::On`] only when the frontmatter says `on` in exactly that
    /// spelling. An absent key is `off`, and so is a value nobody recognizes:
    /// the registry's rule for every key, reported by verify rule `M009`
    /// instead of being obeyed.
    pub fn read_only(&self) -> ReadOnly {
        match self.read_only.as_deref() {
            Some(READ_ONLY_ON) => ReadOnly::On,
            _ => ReadOnly::Off,
        }
    }

    /// The `provisioning` declaration exactly as the frontmatter writes it,
    /// or `None` when the key is absent. For reporting only, never for
    /// deciding behaviour: [`Manifest::provisioning_default`] decides.
    pub fn declared_provisioning_default(&self) -> Option<&str> {
        self.provisioning_default.as_deref()
    }

    /// What a person who made no provisioning decision gets from this domain.
    ///
    /// [`ProvisioningDefault::Allow`] only when the frontmatter says `allow`
    /// in exactly that spelling. An absent key is `ask`, and so is a value
    /// nobody recognizes, so a typo never installs anything: verify rule
    /// `M014` reports it instead.
    pub fn provisioning_default(&self) -> ProvisioningDefault {
        match self.provisioning_default.as_deref() {
            Some(PROVISIONING_ALLOW) => ProvisioningDefault::Allow,
            _ => ProvisioningDefault::Ask,
        }
    }

    /// The `domain_name` declaration exactly as the frontmatter writes it,
    /// rendered to text whatever YAML shape it took, or `None` when the key
    /// is absent. For reporting only - a verify finding naming what a reader
    /// wrote even when it cannot name a domain: [`Manifest::domain_name`] is
    /// what a caller resolving the canonical name should use.
    pub fn declared_domain_name(&self) -> Option<&str> {
        self.declared_domain_name.as_deref()
    }

    /// This domain's declared canonical name, or `None` when the key is
    /// absent, is not a YAML string, or does not pass
    /// [`validate_domain_name`]. Unlike [`Manifest::generated_indexes`] and
    /// [`Manifest::sharing`] there is no safe default to fall back to: a
    /// name is either usable or it is not, and a caller that needs a name
    /// regardless falls back to the domain's local name instead.
    pub fn domain_name(&self) -> Option<&str> {
        self.domain_name.as_deref()
    }

    /// The `reflection` declaration exactly as written, for reporting only.
    pub fn declared_reflection(&self) -> Option<&str> {
        self.reflection.as_deref()
    }

    /// Whether this domain keeps a Reflection. [`ReflectionSwitch::On`] only
    /// for `on` in exactly that spelling; an absent key and a typo are both
    /// `off`, because a typo must never turn a folder of engrams into
    /// something the engram index stops reading.
    pub fn reflection(&self) -> ReflectionSwitch {
        match self.reflection.as_deref() {
            Some(REFLECTION_ON) => ReflectionSwitch::On,
            _ => ReflectionSwitch::Off,
        }
    }

    /// The declaration of `lp`'s trigger key exactly as written, for
    /// reporting only.
    pub fn declared_trigger(&self, lp: Loop) -> Option<&str> {
        match lp {
            Loop::Reflect => self.reflect_trigger.as_deref(),
            Loop::Evolve => self.evolve_trigger.as_deref(),
        }
    }

    /// Whether the instance sends a signed webhook for `lp`'s work in this
    /// domain. [`Trigger::Webhook`] only for `webhook` in exactly that
    /// spelling; an absent key and a typo are both `off`, because a typo
    /// must never make an instance call out.
    pub fn trigger(&self, lp: Loop) -> Trigger {
        match self.declared_trigger(lp) {
            Some(TRIGGER_WEBHOOK) => Trigger::Webhook,
            _ => Trigger::Off,
        }
    }

    /// The `reflection_home` declaration exactly as written, for reporting.
    pub fn declared_reflection_home(&self) -> Option<&str> {
        self.reflection_home.as_deref()
    }

    /// The home instance's origin, or `None` when the key is absent or is
    /// not an origin [`validate_reflection_home`] accepts.
    pub fn reflection_home(&self) -> Option<&str> {
        self.reflection_home
            .as_deref()
            .filter(|value| validate_reflection_home(value).is_ok())
    }

    /// The `evolve_home` declaration exactly as written, for reporting.
    pub fn declared_evolve_home(&self) -> Option<&str> {
        self.evolve_home.as_deref()
    }

    /// The origin of the instance whose scheduled evolve runs work this
    /// domain, or `None` when the key is absent or is not an origin
    /// [`validate_evolve_home`] accepts. An invalid value reads as absent:
    /// verify reports it as `M013`.
    pub fn evolve_home(&self) -> Option<&str> {
        self.evolve_home
            .as_deref()
            .filter(|value| validate_evolve_home(value).is_ok())
    }

    /// The `team` declaration exactly as written, for reporting only, never
    /// for deciding behaviour: [`Manifest::team`] is what decides.
    pub fn declared_team(&self) -> Option<&str> {
        self.team.as_deref()
    }

    /// The forge this domain declares it is shared through, or `None` when
    /// the key is absent or names no forge [`TeamForge::parse`] knows. An
    /// unknown value reads as absent, so a typo never refuses anybody's
    /// Reflection; verify reports it as `M010` instead.
    pub fn team(&self) -> Option<TeamForge> {
        self.team.as_deref().and_then(TeamForge::parse)
    }

    /// Whether a declared `domain_name` was written as a YAML string, valid
    /// or not. Crate-private; see the field doc comment for why the M008
    /// verify rule needs it.
    pub(crate) fn domain_name_is_string(&self) -> bool {
        self.domain_name_is_string
    }

    /// The declared and the effective value of one registry key, or `None`
    /// for a key the registry does not know. The one dispatch from a key to
    /// its accessors, which is what the registry guard test walks.
    pub fn policy(&self, key: &str) -> Option<(Option<&str>, &str)> {
        match key {
            GENERATED_INDEXES_KEY => Some((
                self.declared_generated_indexes(),
                self.generated_indexes().as_str(),
            )),
            SHARING_KEY => Some((self.declared_sharing(), self.sharing().as_str())),
            DOMAIN_NAME_KEY => Some((
                self.declared_domain_name(),
                self.domain_name().unwrap_or(""),
            )),
            READ_ONLY_KEY => Some((self.declared_read_only(), self.read_only().as_str())),
            REFLECTION_KEY => Some((self.declared_reflection(), self.reflection().as_str())),
            REFLECTION_HOME_KEY => Some((
                self.declared_reflection_home(),
                self.reflection_home().unwrap_or(""),
            )),
            REFLECT_TRIGGER_KEY => Some((
                self.declared_trigger(Loop::Reflect),
                self.trigger(Loop::Reflect).as_str(),
            )),
            EVOLVE_TRIGGER_KEY => Some((
                self.declared_trigger(Loop::Evolve),
                self.trigger(Loop::Evolve).as_str(),
            )),
            TEAM_KEY => Some((
                self.declared_team(),
                self.team().map_or("", TeamForge::as_str),
            )),
            EVOLVE_HOME_KEY => Some((
                self.declared_evolve_home(),
                self.evolve_home().unwrap_or(""),
            )),
            PROVISIONING_KEY => Some((
                self.declared_provisioning_default(),
                self.provisioning_default().as_str(),
            )),
            _ => None,
        }
    }
}

/// Whether a domain's generated directory indexes (`index.md`, at the root and
/// at every level below it) travel with the domain when it is shared.
///
/// The index file is DERIVED, which is what makes keeping it at home safe:
/// every side that holds the files can rebuild it from them, the same family
/// of reason the OKF activity log never travels at all. What a domain gives up
/// by keeping them local is browsability - a folder in the team repository
/// carries no listing to click through on the forge - and OKF compatibility,
/// since an OKF bundle is expected to carry its index files. What it gains is
/// the end of a merge conflict on every second pull request: two proposals
/// touching one folder both regenerate that folder's listing, and the second
/// conflicts the moment the first lands.
///
/// So [`GeneratedIndexes::Local`] is the default, and
/// [`GeneratedIndexes::Shared`] is the deliberate choice of a domain whose
/// repository is read by something other than Crystalline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GeneratedIndexes {
    /// Generated indexes stay on the machine that generated them: they are
    /// never shared, and never reported as a change in either direction. The
    /// default, including for every MANIFEST that declares nothing.
    #[default]
    Local,
    /// Generated indexes travel with the domain as ordinary entries in
    /// snapshots, share trees and layer records.
    Shared,
}

impl GeneratedIndexes {
    /// The value's spelling in the MANIFEST frontmatter.
    pub fn as_str(self) -> &'static str {
        match self {
            GeneratedIndexes::Local => GENERATED_INDEXES_LOCAL,
            GeneratedIndexes::Shared => GENERATED_INDEXES_SHARED,
        }
    }

    /// Parse a declared value, `None` when it spells neither policy. Exact and
    /// case-sensitive, like every other declaration a MANIFEST carries.
    pub fn parse(value: &str) -> Option<GeneratedIndexes> {
        match value {
            GENERATED_INDEXES_LOCAL => Some(GeneratedIndexes::Local),
            GENERATED_INDEXES_SHARED => Some(GeneratedIndexes::Shared),
            _ => None,
        }
    }
}

/// How a share of a domain reaches the team: as a proposal the team reviews
/// on the forge, or as a commit straight onto the connected branch.
///
/// [`Sharing::Proposal`] is the default, including for every MANIFEST that
/// declares nothing, and it is today's behaviour byte for byte.
/// [`Sharing::Direct`] is the deliberate choice of a team that wants no
/// review step in front of its knowledge repository: a share then commits the
/// selected files onto the branch in one commit and answers a protected
/// branch with the way out. A direct share is refused while one of your own
/// proposals is open, except one that names it (it amends it) and one made
/// with `as_proposal` true or after the branch refused a share (it stacks on
/// your open proposal or amends it). "Your own" means the GitHub login the
/// share goes out on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sharing {
    /// A share opens (or stacks, amends, updates) a proposal for review.
    #[default]
    Proposal,
    /// A share commits straight onto the connected branch.
    Direct,
}

impl Sharing {
    /// The value's spelling in the MANIFEST frontmatter.
    pub fn as_str(self) -> &'static str {
        match self {
            Sharing::Proposal => SHARING_PROPOSAL,
            Sharing::Direct => SHARING_DIRECT,
        }
    }

    /// Parse a declared value, `None` when it spells neither policy. Exact
    /// and case-sensitive, like every other declaration a MANIFEST carries.
    pub fn parse(value: &str) -> Option<Sharing> {
        match value {
            SHARING_PROPOSAL => Some(Sharing::Proposal),
            SHARING_DIRECT => Some(Sharing::Direct),
            _ => None,
        }
    }
}

/// Whether the instance sends a signed webhook when a loop has work waiting
/// in a domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Trigger {
    /// Nothing is sent. The default, including for every MANIFEST that
    /// declares nothing.
    #[default]
    Off,
    /// A signed webhook goes out when the loop's work is waiting.
    Webhook,
}

impl Trigger {
    /// The value's spelling in the MANIFEST frontmatter.
    pub fn as_str(self) -> &'static str {
        match self {
            Trigger::Off => TRIGGER_OFF,
            Trigger::Webhook => TRIGGER_WEBHOOK,
        }
    }

    /// Parse a declared value, exact and case-sensitive.
    pub fn parse(value: &str) -> Option<Trigger> {
        match value {
            TRIGGER_OFF => Some(Trigger::Off),
            TRIGGER_WEBHOOK => Some(Trigger::Webhook),
            _ => None,
        }
    }
}

/// Whether a domain keeps a Reflection under `reflections/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReflectionSwitch {
    /// `reflections/` is an ordinary folder of engrams. The default.
    #[default]
    Off,
    /// `reflections/` is the domain's Reflection and stays out of every
    /// engram path.
    On,
}

impl ReflectionSwitch {
    /// The value's spelling in the MANIFEST frontmatter.
    pub fn as_str(self) -> &'static str {
        match self {
            ReflectionSwitch::Off => REFLECTION_OFF,
            ReflectionSwitch::On => REFLECTION_ON,
        }
    }

    /// Parse a declared value, exact and case-sensitive.
    pub fn parse(value: &str) -> Option<ReflectionSwitch> {
        match value {
            REFLECTION_OFF => Some(ReflectionSwitch::Off),
            REFLECTION_ON => Some(ReflectionSwitch::On),
            _ => None,
        }
    }
}

/// Whether a domain refuses every change made through Crystalline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReadOnly {
    /// The domain takes changes. The default, including for every MANIFEST
    /// that declares nothing.
    #[default]
    Off,
    /// Every write into the domain is refused, whoever asks.
    On,
}

impl ReadOnly {
    /// The value's spelling in the MANIFEST frontmatter.
    pub fn as_str(self) -> &'static str {
        match self {
            ReadOnly::Off => READ_ONLY_OFF,
            ReadOnly::On => READ_ONLY_ON,
        }
    }

    /// Parse a declared value, `None` when it spells neither. Exact and case
    /// sensitive, like every other declaration a MANIFEST carries.
    pub fn parse(value: &str) -> Option<ReadOnly> {
        match value {
            READ_ONLY_OFF => Some(ReadOnly::Off),
            READ_ONLY_ON => Some(ReadOnly::On),
            _ => None,
        }
    }

    /// Whether this is [`ReadOnly::On`].
    pub fn is_on(self) -> bool {
        self == ReadOnly::On
    }
}

/// What a person who made no provisioning decision gets from a domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProvisioningDefault {
    /// Nothing, until the person decides. The default, including for every
    /// MANIFEST that declares nothing.
    #[default]
    Ask,
    /// Everything the domain ships except optional artifacts, as a person's
    /// own `allow` gives it.
    Allow,
}

impl ProvisioningDefault {
    /// The value's spelling in the MANIFEST frontmatter.
    pub fn as_str(self) -> &'static str {
        match self {
            ProvisioningDefault::Ask => PROVISIONING_ASK,
            ProvisioningDefault::Allow => PROVISIONING_ALLOW,
        }
    }

    /// Parse a declared value, `None` when it spells neither. Exact and case
    /// sensitive, like every other declaration a MANIFEST carries.
    pub fn parse(value: &str) -> Option<ProvisioningDefault> {
        match value {
            PROVISIONING_ASK => Some(ProvisioningDefault::Ask),
            PROVISIONING_ALLOW => Some(ProvisioningDefault::Allow),
            _ => None,
        }
    }
}

/// The forge a team domain is shared through, as its MANIFEST's
/// [`TEAM_KEY`] names it. One forge today; the key's value names it so a
/// second one needs no new key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamForge {
    /// Shared through a GitHub repository.
    GitHub,
}

impl TeamForge {
    /// The value's spelling in the MANIFEST frontmatter.
    pub fn as_str(self) -> &'static str {
        match self {
            TeamForge::GitHub => TEAM_GITHUB,
        }
    }

    /// Parse a declared value, `None` when it names no known forge. Exact
    /// and case sensitive, like every other declaration a MANIFEST carries.
    pub fn parse(value: &str) -> Option<TeamForge> {
        match value {
            TEAM_GITHUB => Some(TeamForge::GitHub),
            _ => None,
        }
    }
}

/// The [`TeamForge`] a MANIFEST text in hand declares, or `None` when it
/// declares none, an unknown one or does not parse.
pub fn team_of_source(source: &str) -> Option<TeamForge> {
    if !source.contains(TEAM_KEY) && !source.contains('\\') {
        return None;
    }
    let engram = parse_engram(source).ok()?;
    Manifest::from_engram(&engram, source).team()
}

/// The [`TeamForge`] the domain rooted at `root` declares in its
/// `MANIFEST.md`, or `None` whenever the MANIFEST is missing, unreadable,
/// unparseable or declares none: the shape of [`read_only_at`].
pub fn team_at(root: &Path) -> Option<TeamForge> {
    let source = std::fs::read_to_string(root.join("MANIFEST.md")).ok()?;
    team_of_source(&source)
}

/// Declare `forge` as the domain's [`TEAM_KEY`] in MANIFEST `source`: an
/// existing key is rewritten in place, a missing one goes right after
/// `title`, the place [`set_declared_name`] uses too. Every instance that
/// writes the marker writes the same line at the same place, so two members
/// who share it at once leave a merge nothing to reconcile. A frontmatter
/// that cannot be cut into key blocks (flow style) is left as it is.
pub fn set_team_marker(source: &str, forge: TeamForge) -> String {
    crate::emit::set_frontmatter_field_after(source, TEAM_KEY, forge.as_str(), "title")
}

/// The [`GeneratedIndexes`] policy the domain rooted at `root` declares, read
/// from its `MANIFEST.md`.
///
/// [`GeneratedIndexes::Local`] whenever the MANIFEST is missing, unreadable,
/// unparseable or declares nothing, so a caller can ask unconditionally and
/// never has to handle an error. Same shape as [`in_root_artifact_dirs`], and
/// same reason: the answer is a property of the domain on disk, and a domain
/// that cannot say publishes nothing extra.
pub fn generated_indexes_at(root: &Path) -> GeneratedIndexes {
    let Ok(source) = std::fs::read_to_string(root.join("MANIFEST.md")) else {
        return GeneratedIndexes::Local;
    };
    let Ok(engram) = parse_engram(&source) else {
        return GeneratedIndexes::Local;
    };
    Manifest::from_engram(&engram, &source).generated_indexes()
}

/// The [`Sharing`] policy the domain rooted at `root` declares, read from its
/// `MANIFEST.md`.
///
/// [`Sharing::Proposal`] whenever the MANIFEST is missing, unreadable,
/// unparseable or declares nothing, so a caller can ask unconditionally and
/// never has to handle an error - the shape of [`generated_indexes_at`], and
/// the same reason: a domain that cannot say keeps its review step.
pub fn sharing_at(root: &Path) -> Sharing {
    let Ok(source) = std::fs::read_to_string(root.join("MANIFEST.md")) else {
        return Sharing::Proposal;
    };
    let Ok(engram) = parse_engram(&source) else {
        return Sharing::Proposal;
    };
    Manifest::from_engram(&engram, &source).sharing()
}

/// The policy keys whose value differs between two MANIFEST sources of the
/// domain named `domain` here, in registry order. Values are compared as the
/// domain reads them (the effective value), so writing out a default or a
/// spelling the key reads the same is no change, and a `domain_name` left
/// out reads as `domain`, as the policy rows read it. A source that does not
/// parse reads as declaring nothing, every key at its default.
pub fn changed_policy_keys(domain: &str, before: &str, after: &str) -> Vec<&'static str> {
    let values = |markdown: &str| -> Vec<String> {
        let manifest = parse_engram(markdown)
            .ok()
            .map(|engram| Manifest::from_engram(&engram, markdown));
        policy_registry()
            .iter()
            .map(|spec| {
                let effective = manifest
                    .as_ref()
                    .and_then(|m| m.policy(spec.key))
                    .map_or(spec.default, |(_, effective)| effective);
                if spec.key == DOMAIN_NAME_KEY && effective.is_empty() {
                    domain.to_string()
                } else {
                    effective.to_string()
                }
            })
            .collect()
    };
    let (before, after) = (values(before), values(after));
    policy_registry()
        .iter()
        .zip(before.iter().zip(after.iter()))
        .filter(|(_, (b, a))| b != a)
        .map(|(spec, _)| spec.key)
        .collect()
}

/// The [`ProvisioningDefault`] the domain rooted at `root` declares in its
/// `MANIFEST.md`. [`ProvisioningDefault::Ask`] whenever the MANIFEST is
/// missing, unreadable, unparseable or declares nothing, so a domain that
/// cannot say installs nothing - the shape of [`read_only_at`], with the same
/// shortcut past the parse for a text that cannot name the key.
pub fn provisioning_default_at(root: &Path) -> ProvisioningDefault {
    let Ok(source) = std::fs::read_to_string(root.join("MANIFEST.md")) else {
        return ProvisioningDefault::Ask;
    };
    if !source.contains(PROVISIONING_KEY) && !source.contains('\\') {
        return ProvisioningDefault::Ask;
    }
    match parse_engram(&source) {
        Ok(engram) => Manifest::from_engram(&engram, &source).provisioning_default(),
        Err(_) => ProvisioningDefault::Ask,
    }
}

/// The [`ReadOnly`] switch a MANIFEST source declares. [`ReadOnly::Off`]
/// whenever the source does not parse or declares nothing.
///
/// A source that cannot name the key is answered without the parse, since
/// the lock is read for every domain row a listing serves (B-3). YAML spells
/// a key's characters literally unless a double-quoted escape writes them,
/// so a text with neither `read_only` nor a backslash in it has no such key
/// and the full parse would say [`ReadOnly::Off`] too.
pub fn read_only_of_source(markdown: &str) -> ReadOnly {
    if !markdown.contains(READ_ONLY_KEY) && !markdown.contains('\\') {
        return ReadOnly::Off;
    }
    match parse_engram(markdown) {
        Ok(engram) => Manifest::from_engram(&engram, markdown).read_only(),
        Err(_) => ReadOnly::Off,
    }
}

/// The [`ReadOnly`] switch the domain rooted at `root` declares in its
/// `MANIFEST.md`. [`ReadOnly::Off`] whenever the MANIFEST is missing,
/// unreadable, unparseable or declares nothing - the shape of [`sharing_at`].
pub fn read_only_at(root: &Path) -> ReadOnly {
    match std::fs::read_to_string(root.join("MANIFEST.md")) {
        Ok(source) => read_only_of_source(&source),
        Err(_) => ReadOnly::Off,
    }
}

/// This domain's declared canonical [`Manifest::domain_name`], parsed from a
/// MANIFEST source already in hand. `None` when the source does not parse or
/// declares no usable name, the same as [`Manifest::domain_name`] itself -
/// for a caller (the write-back path, the name table) that has the text but
/// not a domain root to read it from.
pub fn domain_name_of_source(source: &str) -> Option<String> {
    let engram = parse_engram(source).ok()?;
    Manifest::from_engram(&engram, source)
        .domain_name()
        .map(str::to_string)
}

/// This domain's declared canonical [`Manifest::domain_name`], read from the
/// `MANIFEST.md` at `root`. `None` whenever the MANIFEST is missing,
/// unreadable, unparseable or declares no usable name - the shape of
/// [`sharing_at`], except there is no safe default to fall back to: a caller
/// that needs a name regardless falls back to the domain's local name.
pub fn domain_name_at(root: &Path) -> Option<String> {
    let source = std::fs::read_to_string(root.join("MANIFEST.md")).ok()?;
    domain_name_of_source(&source)
}

/// Why `value` cannot be a Reflection's home, or `Ok` when it can: a server
/// address exactly as [`crate::base::PublicBase`] writes `service.public_url`
/// (an `http` or `https` origin in its canonical spelling plus an optional
/// base path, no trailing slash), so the home check is an exact compare. A
/// value that parses but is spelled differently (an uppercase host, an
/// explicit default port, a trailing slash) is refused with the spelling
/// that would be accepted, since it would never compare equal.
pub fn validate_reflection_home(value: &str) -> Result<(), String> {
    let base = crate::base::PublicBase::parse(value)
        .map_err(|problem| format!("`{value}` is not a server address: {}", problem.sentence()))?;
    let canonical = base.to_string();
    if canonical != value {
        return Err(format!(
            "`{value}` is not written the way the server writes its address: `{canonical}`, with no trailing slash"
        ));
    }
    Ok(())
}

/// Why `value` cannot be the home of a team domain's scheduled evolve, or
/// `Ok` when it can: the rule [`validate_reflection_home`] applies, since
/// both keys hold an instance's `service.public_url` and are compared with
/// it exactly.
pub fn validate_evolve_home(value: &str) -> Result<(), String> {
    validate_reflection_home(value)
}

/// The evolve home the domain rooted at `root` declares, or `None` when the
/// MANIFEST is missing, unreadable, unparseable or names no valid home.
pub fn evolve_home_at(root: &Path) -> Option<String> {
    let source = std::fs::read_to_string(root.join("MANIFEST.md")).ok()?;
    evolve_home_of_source(&source)
}

/// [`evolve_home_at`] over a MANIFEST text in hand, which is how a virtual
/// domain's MANIFEST is read.
pub fn evolve_home_of_source(source: &str) -> Option<String> {
    let engram = parse_engram(source).ok()?;
    Manifest::from_engram(&engram, source)
        .evolve_home()
        .map(str::to_string)
}

/// What a pull writes in place of the local MANIFEST when the team's copy
/// names an evolve home and this clone holds an unshared claim of its own:
/// the team's home wins without a conflict, since the key is the engine's
/// and two clones that claimed at once must not both keep running evolve.
///
/// `None` leaves the merge as it is: when the team names no home, names the
/// one the local text names, or the base names a home already, so the local
/// line is the base's or a deliberate move rather than a racing first claim.
/// Otherwise the local text with the team's home in the line, or the base
/// itself when the claim (and the `generated` stamp the edit path wrote
/// with it) is all the local text changed, so the pull takes the team's
/// MANIFEST as it is and no claim is left behind to share.
pub fn settle_evolve_home_claim(base: Option<&str>, local: &str, upstream: &str) -> Option<String> {
    let declared = |text: &str| -> Option<String> {
        let engram = parse_engram(text).ok()?;
        Manifest::from_engram(&engram, text)
            .declared_evolve_home()
            .map(str::to_string)
    };
    let team = evolve_home_of_source(upstream)?;
    let claim = declared(local)?;
    // Only a first claim races: it starts from a base with no home. A local
    // line over a base that names one is a home moved here on purpose (or
    // the base's own line), and the ordinary merge keeps it when the team
    // left the line alone.
    if claim == team || base.and_then(declared).is_some() {
        return None;
    }
    let bare = |text: &str| {
        let text = crate::emit::remove_frontmatter_field(text, EVOLVE_HOME_KEY);
        crate::emit::remove_frontmatter_field(&text, "generated")
    };
    if let Some(base) = base
        && crate::frontmatter::same_content(&bare(local), &bare(base))
    {
        return Some(base.to_string());
    }
    Some(crate::emit::set_frontmatter_field(
        local,
        EVOLVE_HOME_KEY,
        &team,
    ))
}

/// The [`ReflectionSwitch`] the domain rooted at `root` declares, read from
/// its `MANIFEST.md`. [`ReflectionSwitch::Off`] whenever the MANIFEST is
/// missing, unreadable, unparseable or silent: the shape of [`sharing_at`].
pub fn reflection_at(root: &Path) -> ReflectionSwitch {
    let Ok(source) = std::fs::read_to_string(root.join("MANIFEST.md")) else {
        return ReflectionSwitch::Off;
    };
    let Ok(engram) = parse_engram(&source) else {
        return ReflectionSwitch::Off;
    };
    Manifest::from_engram(&engram, &source).reflection()
}

/// The home origin the domain rooted at `root` declares, or `None`.
pub fn reflection_home_at(root: &Path) -> Option<String> {
    let source = std::fs::read_to_string(root.join("MANIFEST.md")).ok()?;
    let engram = parse_engram(&source).ok()?;
    Manifest::from_engram(&engram, &source)
        .reflection_home()
        .map(str::to_string)
}

/// Who may change a policy key from a surface that asks: a manager of the
/// domain (its owner and an instance admin rank above one), or an instance
/// admin alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyRole {
    /// A manager of the domain, its owner or an instance admin.
    Manager,
    /// An instance admin only. Reserved: no key needs it today.
    Admin,
}

impl PolicyRole {
    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            PolicyRole::Manager => "manager",
            PolicyRole::Admin => "admin",
        }
    }
}

/// The shape of values a policy key accepts: a closed set of choices shown as
/// a dropdown, or free text with no enumerable options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyKind {
    /// A closed set: `values` lists every value the key accepts, and
    /// `default` is one of them.
    Choice,
    /// Free text: `values` is empty and `default` is `""`. What counts as an
    /// accepted value is decided per key in [`PolicyKey::accepts`].
    Text,
}

impl PolicyKind {
    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            PolicyKind::Choice => "choice",
            PolicyKind::Text => "text",
        }
    }
}

/// One MANIFEST configuration key, as the domain policies card and the doctor
/// read it. Every policy key has exactly one entry here, and the standing
/// rule is that a key joins this registry and the card in the same change:
/// the guard test in crates/core/tests/it/manifest.rs fails on a `pub const
/// *_KEY` this list does not name, and the card draws its rows from this
/// list, so a key never has to be drawn by hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PolicyKey {
    /// The frontmatter key.
    pub key: &'static str,
    /// Whether the key takes a closed set of values or free text.
    pub kind: PolicyKind,
    /// The values the key takes, in display order. Empty for
    /// [`PolicyKind::Text`].
    pub values: &'static [&'static str],
    /// What an absent or unrecognized declaration is read as. `""` for
    /// [`PolicyKind::Text`], where an absent or invalid declaration has no
    /// single stand-in value.
    pub default: &'static str,
    /// One line, user-facing, present tense.
    pub meaning: &'static str,
    /// Who may change it from a surface that asks.
    pub changed_by: PolicyRole,
}

impl PolicyKey {
    /// Whether `value` is a declaration this key would act on. A
    /// [`PolicyKind::Choice`] key accepts exactly its listed `values`; a
    /// [`PolicyKind::Text`] key accepts whatever its own rule says -
    /// [`DOMAIN_NAME_KEY`] defers to [`validate_domain_name`],
    /// [`REFLECTION_HOME_KEY`] to [`validate_reflection_home`],
    /// [`EVOLVE_HOME_KEY`] to [`validate_evolve_home`], [`TEAM_KEY`] to
    /// [`TeamForge::parse`], and any other text key (there is none today)
    /// falls back to "not blank".
    pub fn accepts(&self, value: &str) -> bool {
        match self.kind {
            PolicyKind::Choice => self.values.contains(&value),
            PolicyKind::Text => match self.key {
                DOMAIN_NAME_KEY => validate_domain_name(value).is_ok(),
                REFLECTION_HOME_KEY => validate_reflection_home(value).is_ok(),
                EVOLVE_HOME_KEY => validate_evolve_home(value).is_ok(),
                TEAM_KEY => TeamForge::parse(value).is_some(),
                _ => !value.trim().is_empty(),
            },
        }
    }
}

/// The registry: every MANIFEST configuration key, in display order.
pub fn policy_registry() -> &'static [PolicyKey] {
    &[
        PolicyKey {
            key: GENERATED_INDEXES_KEY,
            kind: PolicyKind::Choice,
            values: &[GENERATED_INDEXES_LOCAL, GENERATED_INDEXES_SHARED],
            default: GENERATED_INDEXES_LOCAL,
            meaning: "Whether the generated folder listings travel with a share.",
            changed_by: PolicyRole::Manager,
        },
        PolicyKey {
            key: SHARING_KEY,
            kind: PolicyKind::Choice,
            values: &[SHARING_PROPOSAL, SHARING_DIRECT],
            default: SHARING_PROPOSAL,
            meaning: "Whether a share opens a proposal for review or commits straight to the branch.",
            changed_by: PolicyRole::Manager,
        },
        PolicyKey {
            key: DOMAIN_NAME_KEY,
            kind: PolicyKind::Text,
            values: &[],
            default: "",
            meaning: "The name this domain is known by everywhere; links from other domains use it.",
            changed_by: PolicyRole::Manager,
        },
        PolicyKey {
            key: READ_ONLY_KEY,
            kind: PolicyKind::Choice,
            values: &[READ_ONLY_OFF, READ_ONLY_ON],
            default: READ_ONLY_OFF,
            meaning: "Whether every change to this domain through Crystalline is refused; pulls from the team still apply.",
            changed_by: PolicyRole::Manager,
        },
        PolicyKey {
            key: REFLECTION_KEY,
            kind: PolicyKind::Choice,
            values: &[REFLECTION_OFF, REFLECTION_ON],
            default: REFLECTION_OFF,
            meaning: "Whether this domain keeps a Reflection: documents for people under reflections/.",
            changed_by: PolicyRole::Manager,
        },
        PolicyKey {
            key: REFLECTION_HOME_KEY,
            kind: PolicyKind::Text,
            values: &[],
            default: "",
            meaning: "The address of the one server this domain's Reflection lives on; filled in when Reflection is switched on.",
            changed_by: PolicyRole::Manager,
        },
        PolicyKey {
            key: REFLECT_TRIGGER_KEY,
            kind: PolicyKind::Choice,
            values: &[TRIGGER_OFF, TRIGGER_WEBHOOK],
            default: TRIGGER_OFF,
            meaning: "Send a signed webhook when reflect work is waiting.",
            changed_by: PolicyRole::Manager,
        },
        PolicyKey {
            key: EVOLVE_TRIGGER_KEY,
            kind: PolicyKind::Choice,
            values: &[TRIGGER_OFF, TRIGGER_WEBHOOK],
            default: TRIGGER_OFF,
            meaning: "Send a signed webhook when maintenance findings pile up.",
            changed_by: PolicyRole::Manager,
        },
        PolicyKey {
            key: TEAM_KEY,
            kind: PolicyKind::Text,
            values: &[],
            default: "",
            meaning: "Marks a team domain shared through GitHub; its Reflection is switched on only at the team server.",
            changed_by: PolicyRole::Manager,
        },
        PolicyKey {
            key: EVOLVE_HOME_KEY,
            kind: PolicyKind::Text,
            values: &[],
            default: "",
            meaning: "The address of the one server whose scheduled evolve runs work this team domain; filled in by its first scheduled evolve run.",
            changed_by: PolicyRole::Manager,
        },
        PolicyKey {
            key: PROVISIONING_KEY,
            kind: PolicyKind::Choice,
            values: &[PROVISIONING_ASK, PROVISIONING_ALLOW],
            default: PROVISIONING_ASK,
            meaning: "Whether people who made no decision get what this domain ships (skills, commands, agents and MCP servers) without being asked.",
            changed_by: PolicyRole::Manager,
        },
    ]
}

/// One MANIFEST section a domain page can offer to start, as the page shows
/// it and as the editor seeds it.
///
/// Beside the parser rather than in the web app, for the reason the policy
/// registry is: an example shown to a person is a promise about what the
/// parser accepts, and the guard test in crates/core/tests/it/manifest.rs parses
/// every one of these back into the declaration it advertises, so a change to
/// the grammar that forgets the example fails a test instead of shipping a
/// wrong screenshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StarterStanza {
    /// The H2 heading, as the parser matches it after folding.
    pub section: &'static str,
    /// One line, user-facing, present tense: what the section does.
    pub meaning: &'static str,
    /// Markdown a person can save as it stands.
    pub example: &'static str,
    /// Whether verify requires the section (`M003`): `Scope` and `When to Use`.
    pub required: bool,
}

/// Every MANIFEST section a domain page offers to start, in display order.
pub fn starter_stanzas() -> &'static [StarterStanza] {
    &[
        StarterStanza {
            section: "When to Use",
            meaning: "Agents pick this domain by these bullets. Without one, nothing routes here.",
            example: "## When to Use\n\n- Route here for questions about how our deployment pipeline works",
            required: true,
        },
        StarterStanza {
            section: "Scope",
            meaning: "What belongs in this domain and what does not. Read for routing only when When to Use is empty.",
            example: "## Scope\n\n- Infrastructure and deployment, not application code",
            required: true,
        },
        StarterStanza {
            section: "Provisioning",
            meaning: "Folders this domain installs into an AI harness: skills, commands, agents or MCP configs.",
            example: "## Provisioning\n\n- skills: skills",
            required: false,
        },
        StarterStanza {
            section: "Tag Aliases",
            meaning: "Spellings that fold into one canonical tag, so a search for either finds both.",
            example: "## Tag Aliases\n\n- k8s -> kubernetes",
            required: false,
        },
    ]
}

/// A frontmatter scalar rendered as the text a reader wrote, so a declaration
/// nobody recognizes can be quoted back in a finding. A list or a mapping has
/// no such text and is named by its shape instead; either way the value is not
/// one of the two words, so it is not obeyed.
fn scalar_text(value: &crate::yaml::YamlValue) -> String {
    use crate::yaml::YamlValue;
    match value {
        YamlValue::Null => "null".to_string(),
        YamlValue::Bool(b) => b.to_string(),
        YamlValue::Int(i) => i.to_string(),
        YamlValue::Float(f) => f.to_string(),
        YamlValue::String(s) => s.clone(),
        YamlValue::Sequence(_) => "a list".to_string(),
        YamlValue::Mapping(_) => "a mapping".to_string(),
    }
}

/// A category of deployable artifact a domain can provision into an AI
/// harness config directory: skills, commands, agents or MCP configs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactType {
    /// Agent skills.
    Skills,
    /// Slash commands.
    Commands,
    /// Subagent definitions.
    Agents,
    /// MCP server configs.
    Mcps,
}

impl ArtifactType {
    /// The canonical lowercase identifier used in a `Provisioning` bullet's
    /// type and echoed back in a duplicate-declaration problem.
    pub fn id(&self) -> &'static str {
        match self {
            ArtifactType::Skills => "skills",
            ArtifactType::Commands => "commands",
            ArtifactType::Agents => "agents",
            ArtifactType::Mcps => "mcps",
        }
    }

    /// Parse from an already-lowercased type string, `None` when it names
    /// none of the four known artifact types.
    fn parse(lowercased: &str) -> Option<ArtifactType> {
        match lowercased {
            "skills" => Some(ArtifactType::Skills),
            "commands" => Some(ArtifactType::Commands),
            "agents" => Some(ArtifactType::Agents),
            "mcps" => Some(ArtifactType::Mcps),
            _ => None,
        }
    }
}

/// One `type: path` declaration parsed from a `Provisioning` bullet. `path`
/// is relative to the MANIFEST and may still climb out of the domain root
/// with `..` components; that is a core feature, checked at resolution time
/// rather than here.
#[derive(Debug, Clone, PartialEq)]
pub struct ProvisioningDecl {
    /// The artifact type this folder provisions.
    pub kind: ArtifactType,
    /// The declared path, relative to the MANIFEST, trailing slash trimmed.
    pub path: String,
}

/// Why a `Provisioning` bullet did not become a clean [`ProvisioningDecl`].
/// Verify maps each kind to a distinct rule id, so it never has to match on
/// the free-form `reason` text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProblemKind {
    /// No `type: path` shape: a missing colon or an empty path.
    Malformed,
    /// The type names none of the four known artifact types.
    UnknownType,
    /// The path is absolute, home-relative, `.` or has a bad component.
    InvalidPath,
    /// A second declaration for a type that was already declared.
    DuplicateType,
}

/// A `Provisioning` bullet that did not parse into a [`ProvisioningDecl`],
/// kept verbatim alongside why it was rejected.
#[derive(Debug, Clone, PartialEq)]
pub struct ProvisioningProblem {
    /// The category of rejection, for routing to a verify rule.
    pub kind: ProblemKind,
    /// The original bullet text.
    pub bullet: String,
    /// Why the bullet was rejected.
    pub reason: String,
}

/// The parsed `Provisioning` section: clean declarations in document order,
/// plus any bullets that did not parse.
#[derive(Debug, Clone, PartialEq)]
pub struct ProvisioningSection {
    /// Declarations that parsed cleanly, in document order. At most one per
    /// [`ArtifactType`]: a later duplicate becomes a problem instead.
    pub decls: Vec<ProvisioningDecl>,
    /// Bullets that did not parse, or lost to an earlier duplicate.
    pub problems: Vec<ProvisioningProblem>,
}

/// One `old -> canonical` mapping parsed from a `Tag Aliases` bullet. Both
/// sides are the trimmed verbatim text: the alias keeps its original casing
/// and any non-canonical spelling on purpose, and the canonical is kept as
/// written even when it is not lowercase-with-hyphens.
#[derive(Debug, Clone, PartialEq)]
pub struct TagAliasDecl {
    /// The old tag name, recorded verbatim. Never linted: preserving a
    /// non-canonical spelling like `multi_word` is the point of the map.
    pub alias: String,
    /// The canonical tag the alias folds into, recorded verbatim.
    pub canonical: String,
}

/// Why a `Tag Aliases` bullet was flagged. A decl is still kept for
/// [`TagAliasProblemKind::NonCanonicalTarget`] and
/// [`TagAliasProblemKind::ChainedAlias`]; the other kinds contribute no decl.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagAliasProblemKind {
    /// No `old -> canonical` shape: a missing `->` arrow or an empty side.
    Malformed,
    /// The alias and its canonical fold to the same tag, so there is nothing
    /// to merge.
    SelfAlias,
    /// A second mapping for an alias that was already mapped; the first wins.
    DuplicateAlias,
    /// The canonical target is not a lowercase-with-hyphens tag. The decl is
    /// kept, since the derived index folds the target anyway.
    NonCanonicalTarget,
    /// The canonical target is itself another mapping's alias. The decl is
    /// kept and resolution stays a single hop.
    ChainedAlias,
}

/// A `Tag Aliases` bullet that was flagged, kept verbatim alongside why. Verify
/// maps every kind to a single rule, so it never matches on the `reason` text.
#[derive(Debug, Clone, PartialEq)]
pub struct TagAliasProblem {
    /// The category of the problem.
    pub kind: TagAliasProblemKind,
    /// The original bullet text.
    pub bullet: String,
    /// Why the bullet was flagged.
    pub reason: String,
}

/// The parsed `Tag Aliases` section: kept mappings in document order, plus any
/// flagged bullets. A [`TagAliasProblemKind::NonCanonicalTarget`] or
/// [`TagAliasProblemKind::ChainedAlias`] bullet appears in both lists: it is a
/// kept decl and a problem at once.
#[derive(Debug, Clone, PartialEq)]
pub struct TagAliasSection {
    /// Mappings that were kept, in document order. Aliases are unique after
    /// case-folding: a later duplicate is dropped or flagged instead.
    pub decls: Vec<TagAliasDecl>,
    /// Bullets that were flagged, in document order with chain problems last.
    pub problems: Vec<TagAliasProblem>,
}

/// The absolute artifact folders a domain declares INSIDE its own root, the
/// exclusion set shared by engram indexing and the verify markdown scan: those
/// folders hold deployable artifacts, not knowledge. Reads `root/MANIFEST.md`
/// and returns an empty vec whenever it is missing, unreadable or unparseable
/// (never an error), so a caller can compute exclusions unconditionally.
///
/// Each decl path is normalized LOGICALLY, processing `.` and `..` textually
/// without touching the filesystem, since the folders may not exist yet. A path
/// that climbs to or above the root is not an in-root folder and is dropped:
/// an out-of-root decl (`../skills`) is provisioned from elsewhere, and a
/// root-landing decl (`foo/..`) would exclude the whole domain.
pub fn in_root_artifact_dirs(root: &Path) -> Vec<PathBuf> {
    let manifest_path = root.join("MANIFEST.md");
    let Ok(source) = std::fs::read_to_string(&manifest_path) else {
        return Vec::new();
    };
    let Ok(engram) = parse_engram(&source) else {
        return Vec::new();
    };
    let manifest = Manifest::from_engram(&engram, &source);
    let Some(section) = manifest.provisioning() else {
        return Vec::new();
    };
    section
        .decls
        .iter()
        .filter_map(|decl| normalize_in_root(&decl.path).map(|rel| root.join(rel)))
        .collect()
}

/// Logically normalize a relative decl path, or `None` when it does not name a
/// folder strictly inside the root. `.` and empty components are dropped and
/// `..` pops the last kept component; a `..` with nothing to pop climbs above
/// the root, and an empty result lands on the root itself. Both cases return
/// `None`, since neither is an in-root folder to exclude.
fn normalize_in_root(path: &str) -> Option<PathBuf> {
    let (kept, climbs) = normalize_relative(path);
    if climbs > 0 || kept.is_empty() {
        return None;
    }
    Some(kept.iter().collect())
}

/// The textual `.`/`..` normalization shared by `normalize_in_root` and the
/// `provision` module's source-root resolution: split `path` on `/`, drop `.`
/// and empty components, and let `..` pop the last kept component. Returns the
/// components still kept once popping settles, plus how many `..` climbed past
/// an already-empty stack. Zero climbs means the result stays at or inside
/// whatever root the caller joins `kept` onto; more than zero means the path
/// climbs above that root, which `normalize_in_root` treats as leaving no
/// in-root folder to exclude, and `provision::resolve_source_roots` treats as
/// a decl that resolves from somewhere else entirely.
///
/// Public so the `crystalline-remote` crate can reuse the exact same `.`/`..`
/// semantics when it decides which team-domain decls point out of the fetched
/// subtree and where they land relative to the repository root, keeping the
/// mirror it populates in step with the source roots `resolve_source_roots`
/// resolves against it.
pub fn normalize_relative(path: &str) -> (Vec<&str>, usize) {
    let mut kept: Vec<&str> = Vec::new();
    let mut climbs: usize = 0;
    for component in path.split('/') {
        match component {
            "" | "." => continue,
            ".." => {
                if kept.pop().is_none() {
                    climbs += 1;
                }
            }
            other => kept.push(other),
        }
    }
    (kept, climbs)
}

fn section_key(title: &str) -> String {
    title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn zero_indent_bullet(line: &str) -> Option<&str> {
    line.strip_prefix("- ").map(str::trim)
}

/// Parse one `Provisioning` bullet into a declaration, or the [`ProblemKind`]
/// and reason it was rejected. The bullet arrives already `- `-stripped and
/// trimmed.
fn parse_provisioning_bullet(bullet: &str) -> Result<ProvisioningDecl, (ProblemKind, String)> {
    let Some(colon) = bullet.find(':') else {
        return Err((
            ProblemKind::Malformed,
            format!("expected a `type: path` shape, no colon found in `{bullet}`"),
        ));
    };
    let kind_str = bullet[..colon].trim().to_lowercase();
    let Some(kind) = ArtifactType::parse(&kind_str) else {
        return Err((
            ProblemKind::UnknownType,
            format!(
                "unknown provisioning type `{kind_str}`, expected one of skills, commands, agents or mcps"
            ),
        ));
    };
    let mut path = bullet[colon + 1..].trim();
    if let Some(trimmed) = path.strip_suffix('/') {
        path = trimmed;
    }
    if path.is_empty() {
        return Err((ProblemKind::Malformed, "path is empty".to_string()));
    }
    if let Some(reason) = invalid_provisioning_path(path) {
        return Err((ProblemKind::InvalidPath, reason));
    }
    Ok(ProvisioningDecl {
        kind,
        path: path.to_string(),
    })
}

/// Why `path` cannot be provisioned from, or `None` when it is fine. The empty
/// path is caught earlier as [`ProblemKind::Malformed`]; everything rejected
/// here is a [`ProblemKind::InvalidPath`]. Absolute and home-relative paths are
/// rejected because provisioning paths are relative to the MANIFEST; `..`
/// components are allowed, since climbing out of the domain root is a core
/// feature checked later at resolution time. The `:` and `\` checks per
/// component guard the same Windows drive-relative and UNC forms as
/// `is_plain_skill_name` in the CLI's install path, applied to every path
/// component rather than a single name.
fn invalid_provisioning_path(path: &str) -> Option<String> {
    if path.starts_with('/') || path.starts_with('\\') || path.starts_with('~') {
        return Some(format!(
            "path `{path}` is absolute or home-relative, provisioning paths are relative to the MANIFEST"
        ));
    }
    if path == "." {
        return Some("path `.` does not name a folder".to_string());
    }
    for component in path.split('/') {
        if component.is_empty()
            || component == "."
            || component.contains(':')
            || component.contains('\\')
        {
            return Some(format!(
                "path `{path}` has an invalid component `{component}`"
            ));
        }
    }
    None
}

/// Parse one `Tag Aliases` bullet into a mapping, or the
/// [`TagAliasProblemKind`] and reason it was rejected. The bullet arrives
/// already `- `-stripped and trimmed. Only the context-free checks live here:
/// a missing arrow or empty side is [`TagAliasProblemKind::Malformed`] and a
/// fold-equal pair is [`TagAliasProblemKind::SelfAlias`]. Duplicate, chained
/// and non-canonical checks need the whole section, so they stay in
/// [`Manifest::tag_aliases`].
fn parse_tag_alias_bullet(bullet: &str) -> Result<TagAliasDecl, (TagAliasProblemKind, String)> {
    let Some((left, right)) = bullet.split_once("->") else {
        return Err((
            TagAliasProblemKind::Malformed,
            format!("expected an `old -> canonical` shape, no `->` arrow found in `{bullet}`"),
        ));
    };
    let alias = left.trim();
    let canonical = right.trim();
    if alias.is_empty() || canonical.is_empty() {
        return Err((
            TagAliasProblemKind::Malformed,
            format!("expected an `old -> canonical` shape, an empty side in `{bullet}`"),
        ));
    }
    if alias.to_lowercase() == canonical.to_lowercase() {
        return Err((
            TagAliasProblemKind::SelfAlias,
            format!("`{alias}` is aliased to itself, nothing to merge"),
        ));
    }
    Ok(TagAliasDecl {
        alias: alias.to_string(),
        canonical: canonical.to_string(),
    })
}

/// The folded `(alias, canonical)` pairs a MANIFEST source declares, for the
/// derived tag-alias index only. Both sides are lowercased and aliases are
/// deduplicated first-wins. Empty when the source does not parse or carries no
/// `Tag Aliases` section. Kept mappings are included even when their target is
/// non-canonical or chained, since the index folds the target regardless; the
/// bullets that became problems without a decl are skipped.
pub fn tag_alias_pairs(source: &str) -> Vec<(String, String)> {
    let Ok(engram) = parse_engram(source) else {
        return Vec::new();
    };
    let manifest = Manifest::from_engram(&engram, source);
    let Some(section) = manifest.tag_aliases() else {
        return Vec::new();
    };
    let mut pairs: Vec<(String, String)> = Vec::new();
    for decl in &section.decls {
        let alias = decl.alias.to_lowercase();
        if pairs.iter().any(|(a, _)| *a == alias) {
            continue;
        }
        pairs.push((alias, decl.canonical.to_lowercase()));
    }
    pairs
}

/// Append an `old -> canonical` mapping to a MANIFEST's `Tag Aliases` section,
/// byte-preserving: every byte outside the spliced bullet line is kept
/// verbatim, so an unusually formatted MANIFEST survives untouched. Returns the
/// rewritten source, or `None` when the folded pair is already present (nothing
/// to add).
///
/// When the section exists the bullet lands after its last zero-indent bullet
/// (or after the heading and its blank line when the section is empty). When it
/// is absent a fresh `## Tag Aliases` section is appended at end of file. A
/// fenced fake `## Tag Aliases` heading inside a code block is never matched.
pub fn append_tag_alias(source: &str, alias: &str, canonical: &str) -> Option<String> {
    let want = (alias.to_lowercase(), canonical.to_lowercase());
    if tag_alias_pairs(source).into_iter().any(|pair| pair == want) {
        return None;
    }

    let bullet = format!("- {alias} -> {canonical}\n");

    if let Some(offset) = tag_aliases_insert_offset(source) {
        let mut out = String::with_capacity(source.len() + bullet.len() + 1);
        out.push_str(&source[..offset]);
        // The offset is always a line boundary, except at a final line with no
        // trailing newline; guard so the bullet never joins the previous line.
        if offset > 0 && !source[..offset].ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&bullet);
        out.push_str(&source[offset..]);
        Some(out)
    } else {
        let mut out = String::with_capacity(source.len() + bullet.len() + 20);
        out.push_str(source);
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str("\n## Tag Aliases\n\n");
        out.push_str(&bullet);
        Some(out)
    }
}

/// The byte offset into `source` where a new `Tag Aliases` bullet should be
/// spliced, or `None` when the MANIFEST has no such H2. Walks the body with the
/// parser's fence state machine, so a fenced `## Tag Aliases` never counts, and
/// locks onto the first real heading (first-duplicate-wins, like
/// [`Manifest::from_engram`]). The section ends at the next H1 or H2 heading or
/// at end of file; the offset is just past the section's last zero-indent
/// bullet, or just past the heading and one following blank line when empty.
fn tag_aliases_insert_offset(source: &str) -> Option<usize> {
    /// The running insertion point inside the located section, plus whether the
    /// heading's immediately following line is still unseen.
    struct InSection {
        insert_at: usize,
        first_line: bool,
    }

    let (_has_fm, _fm_span, body_start) = locate(source);
    let body = &source[body_start..];

    let mut fence = FenceTracker::new();
    let mut state: Option<InSection> = None;
    let mut abs = body_start;

    for line in body.split_inclusive('\n') {
        abs += line.len();
        let line_end = abs;
        let content = line.strip_suffix('\n').unwrap_or(line);
        let text = content.trim_end_matches('\r');

        // A fence line, opening or closing, is never a heading or bullet.
        if fence.in_fence(text) {
            continue;
        }

        match &mut state {
            None => {
                if let Some((level, htext)) = parse_heading(text)
                    && level == 2
                    && section_key(&htext) == TAG_ALIASES
                {
                    state = Some(InSection {
                        insert_at: line_end,
                        first_line: true,
                    });
                }
            }
            Some(sec) => {
                if let Some((level, _)) = parse_heading(text) {
                    if level <= 2 {
                        // A new top-level section ends this one.
                        return Some(sec.insert_at);
                    }
                    // A deeper heading stays inside the section.
                    sec.first_line = false;
                } else if zero_indent_bullet(text).is_some() {
                    sec.insert_at = line_end;
                    sec.first_line = false;
                } else if sec.first_line && text.trim().is_empty() {
                    // The one blank line right under an empty heading.
                    sec.insert_at = line_end;
                    sec.first_line = false;
                } else {
                    sec.first_line = false;
                }
            }
        }
    }

    state.map(|sec| sec.insert_at)
}

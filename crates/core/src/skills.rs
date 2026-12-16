//! The agent skills this binary ships, embedded as static assets.
//!
//! A skill is a folder under `skills/` with a `SKILL.md` playbook teaching one
//! kind of Crystalline work: routing to a domain, capturing what was learned,
//! modelling a schema, collaborating with a team, provisioning what a domain
//! ships, presenting a page to people. `include_str!` bakes each one
//! into the binary, so an install from a downloaded release carries exactly the
//! skills a clone would.
//!
//! The assets live in core because two very different consumers need the same
//! bytes. `crystalline install` copies the managed ones into a harness's skills
//! folder, where the harness loads them itself. The MCP server serves
//! the six built-in ones to a remote client that never runs the CLI at all: as
//! `skill://` resources, as the `skills` tool's index and full-text reads, and
//! through the Skills extension the server now declares. Keeping the list
//! here means neither consumer can drift from the other, and core stays static
//! (no async, no database, no ML) the way the rest of the crate is.
//!
//! [`SkillAsset::install_managed`] is the one axis the two consumers differ on.
//! `crystalline-intelligence` is the single consolidated skill for Claude
//! Desktop, which has no hooks and installs one skill at a time, so it ships
//! only as its own zip and is never copied into a harness skills folder beside
//! the six topical skills - installing both would teach the same lessons twice.
//! It is for uploads and is not served over MCP.
//!
//! [`SkillAsset::since`] names the release that first shipped a skill. The
//! session-start upgrade otherwise reads a managed skill missing on disk as a
//! deliberate deletion; `since` lets it tell "removed by the person" from
//! "never offered to this install" and add a skill new in this release.

/// One shipped agent skill: its folder name, its embedded `SKILL.md` and
/// whether `crystalline install` copies it into a harness skills folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkillAsset {
    /// The skill folder name, which is also its frontmatter `name` and the
    /// name it is served under (`skill://<name>/SKILL.md`).
    pub name: &'static str,
    /// The full `SKILL.md`, frontmatter included, exactly as it ships.
    pub content: &'static str,
    /// Whether `crystalline install` copies this skill into a harness's
    /// skills folder. False for the consolidated Claude Desktop skill, which
    /// ships as its own zip; see the module docs.
    pub install_managed: bool,
    /// The first release that ships this skill. An upgrade from an older
    /// install adds the skill even though it is missing on disk; see
    /// `reconcile_skill_set` in the CLI. Always a release triple, never a
    /// pre-release.
    pub since: &'static str,
}

impl SkillAsset {
    /// The skill's one-line `description` from its frontmatter: what a harness
    /// (or an agent reading the `skills` index) uses to decide whether this
    /// playbook applies. Every shipped skill has exactly one such line; an
    /// asset that somehow lost it reads as an empty description rather than
    /// failing, since a missing line is a copy problem, never a runtime one.
    pub fn description(&self) -> &str {
        self.content
            .lines()
            .find_map(|line| line.strip_prefix("description:"))
            .map(str::trim)
            .unwrap_or_default()
    }
}

/// Every skill this binary ships, in the order a reader should meet them:
/// route to a domain, capture what was learned, model a schema, collaborate
/// with a team, provision what a domain ships, present a page to people, and
/// the consolidated Claude Desktop skill last.
pub const SKILL_ASSETS: &[SkillAsset] = &[
    SkillAsset {
        name: "crystalline-routing",
        content: include_str!("../../../skills/crystalline-routing/SKILL.md"),
        install_managed: true,
        since: "0.1.0",
    },
    SkillAsset {
        name: "crystalline-capture",
        content: include_str!("../../../skills/crystalline-capture/SKILL.md"),
        install_managed: true,
        since: "0.1.0",
    },
    SkillAsset {
        name: "crystalline-schema",
        content: include_str!("../../../skills/crystalline-schema/SKILL.md"),
        install_managed: true,
        since: "0.1.0",
    },
    SkillAsset {
        name: "crystalline-collaboration",
        content: include_str!("../../../skills/crystalline-collaboration/SKILL.md"),
        install_managed: true,
        since: "0.1.0",
    },
    SkillAsset {
        name: "crystalline-provisioning",
        content: include_str!("../../../skills/crystalline-provisioning/SKILL.md"),
        install_managed: true,
        since: "0.22.1",
    },
    SkillAsset {
        name: "crystalline-presentation",
        content: include_str!("../../../skills/crystalline-presentation/SKILL.md"),
        install_managed: true,
        since: "0.28.0",
    },
    SkillAsset {
        name: "crystalline-intelligence",
        content: include_str!("../../../skills/crystalline-intelligence/SKILL.md"),
        install_managed: false,
        since: "0.1.0",
    },
];

/// Look one shipped skill up by name, or `None` when nothing ships under that
/// name.
pub fn skill(name: &str) -> Option<&'static SkillAsset> {
    SKILL_ASSETS.iter().find(|s| s.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_intelligence_skill_tells_how_a_personal_domain_cites_connected_domains() {
        let text = skill("crystalline-intelligence").unwrap().content;
        assert!(text.contains(
            "On a domain only you read, a page may cite engrams of connected domains (by their local name), and the pact's `## Covers` bullets (`<domain>/<folder glob>`) choose which folders count as unreflected. A source shown unavailable carries a reason: not_registered (its domain is not registered here: keep it while the domain may come back), not_asked (its domain comes from a connected server this session or page does not ask), no_answer (its server did not answer) or cut (its server cut its answer short); keep it, and drop it only by writing its section's sources without it."
        ));
    }

    /// The approved rule on tentative knowledge, word for word. The skills
    /// may add backticks around the status words and the categories.
    const TENTATIVE_RULE: &str = "Knowledge can be tentative: an engram whose status is draft, proposed, idea, poc or open, or whose observations are [idea] or [question]. Tentative knowledge is not decided, but it can be worth building on. When it shapes an answer, a spec or a plan, name it as tentative and let your person choose: build on it, treat it as an option, or leave it out. When you build on it, say so in what you write (for example \"assumes the proposal X\"), so it can be checked again once X is decided or dropped.";

    /// Both skills that carry the read-side behaviour name tentative
    /// knowledge in the approved wording: the routing skill, which harnesses
    /// install, and the intelligence skill, which Claude Desktop installs.
    #[test]
    fn the_routing_and_intelligence_skills_name_tentative_knowledge() {
        for name in ["crystalline-routing", "crystalline-intelligence"] {
            let body = skill(name).unwrap().content;
            assert!(
                body.replace('`', "").contains(TENTATIVE_RULE),
                "{name}: {body}"
            );
            assert!(
                body.contains("each node's title, type, `status` and `tags`"),
                "{name}: {body}"
            );
        }
    }

    /// The routing skill names the `skills` tool for the skills a domain
    /// ships: skill text, not a tool description, is what makes an agent
    /// call it.
    #[test]
    fn the_routing_skill_teaches_reading_domain_skills_with_the_skills_tool() {
        let routing = skill("crystalline-routing").unwrap().content;
        assert!(
            routing.contains("Domains can ship skills of their own. The `skills` tool lists them next to Crystalline's (no arguments), reads one by name, and reads one of its files with name and file."),
            "the routing skill is what makes an agent find domain skills"
        );
    }

    /// The capture skill is what makes an agent write a skill engram the
    /// right way: type, folder, files, version and limits.
    #[test]
    fn the_capture_skill_teaches_skill_engrams_and_their_version() {
        let capture = skill("crystalline-capture").unwrap().content;
        for needle in [
            "type: skill",
            "agent-skills",
            "assets/skills/",
            "version: 1.0.0",
            "skill_hint",
            "512 files",
        ] {
            assert!(capture.contains(needle), "{needle}");
        }
    }

    #[test]
    fn the_routing_skill_points_at_skill_engrams() {
        assert!(
            skill("crystalline-routing")
                .unwrap()
                .content
                .contains("type: skill")
        );
    }

    #[test]
    fn the_intelligence_skill_teaches_skill_engrams_too() {
        let text = skill("crystalline-intelligence").unwrap().content;
        assert!(text.contains("assets/skills/") && text.contains("agent-skills"));
    }

    /// The collaboration skill says what to offer after a refused direct
    /// share, and what to tell the user once shares fall back on their own.
    #[test]
    fn the_collaboration_skill_teaches_the_proposal_fallback() {
        let body = skill("crystalline-collaboration").unwrap().content;
        assert!(
            body.contains("When a direct share answers branch_protected, offer the user to share the same changes as a proposal with `as_proposal: true`."),
            "{body}"
        );
        assert!(
            body.contains("After that, shares fall back to a proposal on their own; when a receipt carries `fell_back`, tell the user the share opened a proposal instead of a commit."),
            "{body}"
        );
    }

    #[test]
    fn every_skill_names_the_version_that_first_shipped_it() {
        for s in SKILL_ASSETS {
            assert!(!s.since.is_empty(), "{} has no since", s.name);
            assert!(
                s.since.split('.').count() == 3 && !s.since.contains('-'),
                "{}: since is a release triple, never a pre-release",
                s.name
            );
        }
    }

    /// `major.minor.patch` of a version string, any pre-release or build
    /// suffix dropped, so a dev-channel build compares as its release.
    fn release_triple(version: &str) -> (u64, u64, u64) {
        let core = version.split(['-', '+']).next().unwrap_or_default();
        let mut parts = core.split('.').map(|p| p.parse::<u64>().unwrap());
        let triple = (
            parts.next().unwrap(),
            parts.next().unwrap(),
            parts.next().unwrap(),
        );
        assert!(parts.next().is_none(), "{version} is not a triple");
        triple
    }

    /// A skill whose `since` is newer than the binary that ships it is
    /// recorded under the older version at install, so the upgrade rule
    /// never runs for it and the real release later brings back a copy the
    /// person removed. The release bump has to come with the skill.
    #[test]
    fn no_skill_is_newer_than_the_binary_that_ships_it() {
        let binary = release_triple(env!("CARGO_PKG_VERSION"));
        for s in SKILL_ASSETS {
            assert!(
                release_triple(s.since) <= binary,
                "{} names since {} but this build is {}",
                s.name,
                s.since,
                env!("CARGO_PKG_VERSION")
            );
        }
    }

    #[test]
    fn release_triple_drops_a_pre_release_suffix() {
        assert_eq!(release_triple("0.22.1-dev.20261002"), (0, 22, 1));
        assert_eq!(release_triple("0.22.1"), (0, 22, 1));
        assert!(release_triple("0.22.1") > release_triple("0.22.0"));
        assert!(release_triple("0.10.0") > release_triple("0.9.9"));
    }

    #[test]
    fn seven_skills_ship_with_six_installed_into_harnesses() {
        let names: Vec<&str> = SKILL_ASSETS.iter().map(|s| s.name).collect();
        assert_eq!(
            names,
            vec![
                "crystalline-routing",
                "crystalline-capture",
                "crystalline-schema",
                "crystalline-collaboration",
                "crystalline-provisioning",
                "crystalline-presentation",
                "crystalline-intelligence",
            ]
        );
        let managed: Vec<&str> = SKILL_ASSETS
            .iter()
            .filter(|s| s.install_managed)
            .map(|s| s.name)
            .collect();
        assert_eq!(
            managed,
            vec![
                "crystalline-routing",
                "crystalline-capture",
                "crystalline-schema",
                "crystalline-collaboration",
                "crystalline-provisioning",
                "crystalline-presentation",
            ]
        );
        assert_eq!(
            skill("crystalline-intelligence").map(|s| s.install_managed),
            Some(false),
            "the consolidated Desktop skill is served but never installed"
        );
    }

    /// The presentation skill puts the PACT first, writes Reflection pages
    /// for people in plain language, names where an element is required (the
    /// benchmark agent wrote numbered lists and bullets there), shows the
    /// shape of the content with one status colour scheme, keeps every
    /// element to content, leaves engrams to the model and carries the syntax
    /// sheet, and the two skills an agent writes with point to it (a novel
    /// skill is found through skill text, AGENTS.md).
    #[test]
    fn the_presentation_skill_teaches_readers_the_shape_the_pact_and_the_dialect() {
        let p = skill("crystalline-presentation").unwrap().content;
        for needle in [
            "## Presentation",
            "## Readers and language",
            "Explain every term, acronym and coined name",
            "delve, robust, crucial, pivotal, leverage, landscape, showcase",
            "Use no em dash and no en dash",
            "End on the last fact",
            "## Show the shape",
            "when the content has a shape, show it",
            "Content, never decoration",
            "**green**: done, decided, stable, recommended",
            "**blue**: in progress, in review",
            "**yellow**: at risk, partial, needs attention",
            "**red**: blocked, failed, not recommended, deprecated",
            "**purple**: proposed, idea, draft",
            "**grey**: not started, unknown, retired",
            "`:status[Proposed]{purple}`",
            "whatever form serves the model best",
            "[!WARNING]",
            "[!DETAILS]-",
            ":status[",
            "grey, blue, green, yellow, red, purple",
            "$`",
            "```math",
            "a `sequenceDiagram`. Always",
            "one row per option",
            "inside the section that describes that action",
            "Never in the page lead",
            "Check before you write each section",
            "expected_checksum",
            "never inside a callout",
            "same section",
            "markdown_findings",
            "never write them into the page as HTML comments or text",
            "https://github.com/jordiboehme/crystalline/blob/main/docs/markdown.md",
            "A status chip is text, so it stays allowed there, unless the PACT says no chips.",
            "Never add a fact that is not in the sources.",
            "In running text a hyphen belongs only in compound words",
            "Any other engram status gets no chip.",
            "cannot be undone, or a risky one? Put the callout here",
        ] {
            assert!(p.contains(needle), "presentation skill lacks {needle}");
        }
        for gone in ["When in doubt, prose", "Everywhere else prose wins"] {
            assert!(!p.contains(gone), "presentation skill still says {gone}");
        }
        assert!(
            !p.contains('\u{2014}') && !p.contains('\u{2013}'),
            "presentation skill holds a long dash"
        );
        assert_eq!(skill("crystalline-presentation").unwrap().since, "0.28.0");
        let i = skill("crystalline-intelligence").unwrap().content;
        assert!(i.contains("`crystalline-presentation`"));
        let c = skill("crystalline-capture").unwrap().content;
        assert!(c.contains("`crystalline-presentation`"));
    }

    #[test]
    fn every_asset_carries_its_own_frontmatter_name_and_a_description() {
        for asset in SKILL_ASSETS {
            let name_line = asset
                .content
                .lines()
                .find_map(|l| l.strip_prefix("name:"))
                .map(str::trim)
                .unwrap_or_default();
            assert_eq!(
                name_line, asset.name,
                "{}: frontmatter name must match the folder name",
                asset.name
            );
            assert!(
                !asset.description().is_empty(),
                "{}: a skill without a description cannot be routed to",
                asset.name
            );
        }
    }

    #[test]
    fn skill_looks_up_by_name_and_misses_cleanly() {
        let routing = skill("crystalline-routing").expect("the routing skill ships");
        assert!(routing.content.starts_with("---\n"));
        assert!(skill("crystalline-nonesuch").is_none());
    }

    #[test]
    fn the_skills_teach_the_cross_domain_link_form() {
        let capture = skill("crystalline-capture").unwrap().content;
        assert!(
            capture.contains("`[[<domain>:<Title or permalink>]]`"),
            "capture skill lacks the link form"
        );
        assert!(
            capture.contains("This rule covers tool arguments only"),
            "capture skill still reads like a ban"
        );
        let desktop = skill("crystalline-intelligence").unwrap().content;
        assert!(
            desktop.contains("`[[domain:Target]]`"),
            "consolidated skill lacks the link form"
        );
        assert!(
            desktop.contains("`[[<domain>:<Title or permalink>]]`"),
            "consolidated skill lacks the relation form"
        );
        for (name, content) in [("capture", capture), ("consolidated", desktop)] {
            assert!(
                content.contains("`[[target|text]]` links to target and shows text"),
                "{name} skill lacks the display text form"
            );
        }
    }

    #[test]
    fn the_skills_teach_that_a_miss_names_the_permalink() {
        let hint = "A file path is not an identifier: a miss names the permalink it probably meant";
        for name in ["crystalline-capture", "crystalline-intelligence"] {
            let content = skill(name).unwrap().content;
            assert!(content.contains(hint), "{name} lacks the miss hint");
            assert!(
                !content.contains("file path inside the domain"),
                "{name} still offers the file path as an identifier"
            );
            assert!(
                !content.contains("with or without `.md`"),
                "{name} still offers the file path as an identifier"
            );
        }
        let routing = skill("crystalline-routing").unwrap().content;
        assert!(
            routing.contains(
                "The filename `MANIFEST.md` is not an identifier, and a miss names the permalink it probably meant"
            ),
            "routing skill calls MANIFEST.md no identifier and names the hint"
        );
        assert!(
            !routing.contains("`MANIFEST.md` resolves"),
            "routing skill no longer says MANIFEST.md resolves"
        );
    }

    #[test]
    fn the_capture_skill_lists_the_provenance_keys_as_settable() {
        let capture = skill("crystalline-capture").unwrap().content;
        assert!(
            capture
                .contains("`source_date`, `resource`, `source_version`, `salience` and `verified`"),
            "capture skill lists resource and source_version as settable"
        );
    }

    /// The four Reflection tools each get a sentence (a novel verb needs one,
    /// AGENTS.md), provenance is "source engrams" so it is never read as the
    /// engram field `sources`, and comments follow the conventional shape.
    #[test]
    fn the_intelligence_skill_teaches_the_reflection_tools_and_conventional_comments() {
        let intelligence = skill("crystalline-intelligence").unwrap().content;
        for needle in [
            "`reflect`",
            "`read_reflection`",
            "`read_reflection` with `query`",
            "`write_reflection`",
            "`discuss`",
            "`replace_section`",
            "source engrams",
            "`<label> [decorations]: <subject>`",
            "praise, nitpick, suggestion, issue, todo, question, thought, chore or note",
            "blocking, non-blocking or if-minor",
        ] {
            assert!(
                intelligence.contains(needle),
                "intelligence skill lacks {needle}"
            );
        }
        let capture = skill("crystalline-capture").unwrap().content;
        assert!(
            capture.contains("call `reflect`"),
            "capture skill lacks the reflect pointer"
        );
    }

    /// A headless run leaves pact text, a page with its own pact and a
    /// page's freshness and follows to a curator, and only a session with a
    /// person adds a bullet to the PACT's `## Pages`.
    #[test]
    fn the_intelligence_skill_keeps_a_run_off_pact_text_and_page_settings() {
        let intelligence = skill("crystalline-intelligence").unwrap().content;
        for needle in [
            "Such a run writes no pact text, moves no page that has its own page pact",
            "`freshness` or `follows`",
            "When a person asks you for a page or space in a session with them",
        ] {
            assert!(
                intelligence.contains(needle),
                "intelligence skill lacks {needle}"
            );
        }
    }

    #[test]
    fn the_capture_skill_guards_a_whole_engram_overwrite_too() {
        let capture = skill("crystalline-capture").unwrap().content;
        for needle in [
            "`write_engram` with `overwrite: true` that rewrites the whole engram",
            "pass the checksum from your read",
        ] {
            assert!(capture.contains(needle), "capture skill lacks {needle}");
        }
    }

    #[test]
    fn the_capture_skill_teaches_the_close_folder_hint() {
        let capture = skill("crystalline-capture").unwrap().content;
        for needle in ["`close_folders`", "`move_engram`", "V112"] {
            assert!(capture.contains(needle), "capture skill lacks {needle}");
        }
    }

    #[test]
    fn the_skills_teach_per_engram_provenance_and_citing_it() {
        let capture = skill("crystalline-capture").unwrap().content;
        for needle in [
            "- ingested_from [[",
            "`[source]`",
            "/blob/{sha}/{path}",
            "V111",
        ] {
            assert!(capture.contains(needle), "capture skill lacks {needle}");
        }
        let routing = skill("crystalline-routing").unwrap().content;
        assert!(
            routing.contains("cite the location"),
            "routing skill lacks the citing rule"
        );
        let desktop = skill("crystalline-intelligence").unwrap().content;
        for needle in ["ingested_from", "cite that location"] {
            assert!(
                desktop.contains(needle),
                "consolidated skill lacks {needle}"
            );
        }
    }

    #[test]
    fn the_provisioning_skill_keeps_its_guardrails() {
        let s = skill("crystalline-provisioning").expect("ships").content;
        for (needle, why) in [
            (
                "\"identifier\": \"manifest\"",
                "the MANIFEST is edited over MCP by its permalink",
            ),
            (
                "\"operation\": \"append\"",
                "a new Provisioning section is appended",
            ),
            (
                "replace_section",
                "an existing section is replaced, body only",
            ),
            (
                "expected_checksum",
                "the edit is guarded against a concurrent change",
            ),
            (
                "manifest_findings",
                "the agent fixes every finding before going on",
            ),
            ("Copy, never move", "a moved skill disappears on deny"),
            (
                "only after the person answers",
                "allow or deny is the person's decision",
            ),
            ("secret", "no secret value in an mcps file"),
            (
                "repository root",
                "a team ../ path never climbs above the repo root",
            ),
            (
                "crystalline-",
                "the reserved prefix is named so the agent avoids it",
            ),
            ("\"action\": \"skip\"", "the pick is shown with a skip call"),
            ("take", "the agent can install single artifacts"),
            ("optional", "the optional mark is taught"),
            ("all, none or pick", "the decision question offers a pick"),
        ] {
            assert!(s.contains(needle), "{why}: missing {needle:?}");
        }
        assert_eq!(skill("crystalline-provisioning").unwrap().since, "0.22.1");
    }

    /// Each skill names the call that shows and changes how a domain
    /// behaves.
    #[test]
    fn the_skills_teach_configure_with_a_domain() {
        let sentence = "To see or change how a domain behaves (its sharing, generated indexes, MANIFEST sections or rule overrides), call configure with the domain.";
        for name in [
            "crystalline-intelligence",
            "crystalline-provisioning",
            "crystalline-collaboration",
        ] {
            let body = skill(name).unwrap().content;
            assert!(body.contains(sentence), "{name}");
        }
    }

    /// The two skills an agent writes with tell it what a domain row's
    /// `read_only` means and where to write instead (spec A-5, B-6).
    #[test]
    fn the_skills_teach_that_a_read_only_domain_takes_no_writes() {
        let sentence = "A domain whose routing line says (read-only), or whose row carries `read_only: true` (a domain row's `read_only`), is not a place for you to write. It is locked, your role only reads it, or it is not on your account's write list. Search and read it, and write where the routing block allows.";
        for name in ["crystalline-intelligence", "crystalline-capture"] {
            let body = skill(name).unwrap().content;
            assert!(body.contains(sentence), "{name}");
        }
    }

    /// An agent that finds a wrong engram it cannot fix asks the person to
    /// fix it, with the page link and the evidence, instead of staying quiet.
    #[test]
    fn the_skills_teach_asking_a_person_to_fix_a_wrong_engram() {
        for name in ["crystalline-intelligence", "crystalline-capture"] {
            let body = skill(name).unwrap().content;
            for needle in [
                "A wrong engram you cannot fix yourself still gets fixed",
                "give its `web_url`",
                "what is true instead and the source that shows it",
                "Never leave a wrong engram unmentioned",
                "Still capture the correct fact where you may write",
                "tell the person about both",
            ] {
                assert!(body.contains(needle), "{name} lacks {needle:?}");
            }
        }
    }

    /// The two skills an ingesting agent reads teach the sources pattern:
    /// every location in a `sources` list, kept current with set_frontmatter,
    /// found again with $contains_any, never a reason to retire on its own,
    /// and the fallback for an older server (0.25.1 spec C-2).
    #[test]
    fn the_skills_teach_keeping_sources_current() {
        let capture = skill("crystalline-capture").unwrap().content;
        for needle in [
            "`key: \"sources\"`, `values: [...]`",
            "Every location an engram was distilled from goes into its `sources` list",
            "`https://github.com/{org}/{repo}/blob/main/{path}`",
            "`set_frontmatter` takes all three, and it takes `sources`",
            "`{\"sources\": {\"$contains_any\": [...]}}`",
            "That alone is not a reason to retire it.",
            "make no call",
            "`unknown operator '$contains'`",
            "The record also lists the source's stable addresses in `sources`",
            "the whole `sources` list with the old address replaced by the new one",
            "point `resource` at the new path",
            "A value whose JSON text is longer than 1024 bytes (quotes and escapes count)",
        ] {
            assert!(capture.contains(needle), "capture skill lacks {needle}");
        }
        let desktop = skill("crystalline-intelligence").unwrap().content;
        for needle in [
            "filter `search_engrams` on its `sources` list",
            "`$contains_any`",
            "`unknown operator '$contains'`",
            "every location it was distilled from in a `sources` list",
        ] {
            assert!(
                desktop.contains(needle),
                "intelligence skill lacks {needle}"
            );
        }
    }
}

//! The skills extension (`io.modelcontextprotocol/skills`): how a
//! [`ServedSkill`] goes over the wire as an rmcp [`Skill`], when the
//! extension is declared, and the one error an unknown skill gets.
//!
//! The handlers themselves (`list_skills`, `get_skill`) live in `mcp.rs`
//! beside the other `ServerHandler` methods; this module holds what they
//! share and what can be tested without a session.

use std::collections::{HashMap, HashSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use crystalline_core::config::SkillsServe;
use crystalline_core::served_skill::{
    BUILT_IN_SKILL_PREFIX, ServedSkill, SkillOrigin, skill_file_mime,
};
use rmcp::ErrorData;
use rmcp::model::{
    CacheScope, DIRECTORY_MIME_TYPE, Resource, ResourceContents, Skill, SkillFrontmatter,
    SkillResource, SkillResources,
};
use serde_json::{Value, json};

use crate::instance::HarnessGate;

/// The wire form of `s`: the frontmatter parsed from the served `SKILL.md`
/// (`name` and `description` taken out, every other key kept in `extra`),
/// and one resource per file in file order, `SKILL.md` first, each with the
/// digest and size of exactly the bytes a read returns. A `name` or
/// `description` the served text lacks (or holds as anything but text) is
/// left empty rather than filled in from elsewhere, so the protocol's
/// validator refuses the skill and [`servable`] leaves it out: the list
/// never announces what a read of the `SKILL.md` would not show.
pub(crate) fn to_rmcp_skill(s: &ServedSkill) -> Skill {
    let mut rest = s.frontmatter();
    let text = |value: Option<Value>| match value {
        Some(Value::String(text)) => text,
        _ => String::new(),
    };
    let name = text(rest.remove("name"));
    let description = text(rest.remove("description"));
    let mut frontmatter = SkillFrontmatter::new(name, description);
    frontmatter.extra = rest;
    let resources = s
        .files
        .iter()
        .map(|f| {
            let uri = s.file_uri(&f.path);
            match &f.sha256 {
                Some(digest) => SkillResource::new(uri, digest.clone(), f.bytes.len() as u64),
                None => SkillResource::from_bytes(uri, &f.bytes),
            }
        })
        .collect();
    Skill::new(s.uri(), frontmatter, SkillResources::Files(resources))
}

/// Whether this server declares the skills extension: always, except with
/// `skills.serve` off or the spawning harness's override
/// `skills.mcp.<harness>: off` ([`HarnessGate::skills_mcp_off`]). The
/// delivery does not take it away: a harness that gets its skills as files
/// keeps the extension and is answered an empty `skills/list`, which is still
/// the evidence that it can read skills over MCP.
///
/// Both inputs are fixed when the server is built, so the answer never moves
/// under a live session (rmcp asks `get_info` on every skills request).
pub(crate) fn skills_extension_on(skills_serve: SkillsServe, gate: &HarnessGate) -> bool {
    skills_serve != SkillsServe::Never && !gate.skills_mcp_off
}

/// The wire form of `s` when the protocol's validator accepts it, else
/// `None` with a warning (logged once). The one rule both skill methods serve by: a skill
/// `skills/list` leaves out is a skill `skills/get` does not know, because
/// rmcp validates every answer again and turns a refused entry into an
/// internal error for the caller.
pub(crate) fn servable(s: &ServedSkill) -> Option<Skill> {
    let skill = to_rmcp_skill(s);
    match skill.validate() {
        Ok(()) => Some(skill),
        Err(e) => {
            crystalline_engine::warn_once::warn_once(&format!(
                "skill {} not served: {e}",
                skill.uri
            ));
            None
        }
    }
}

/// The wire form of every skill in `skills`, in order, leaving out any entry
/// [`servable`] refuses and any uri already listed (the first wins, with a
/// warning), so a broken folder skill never reaches rmcp's check of the
/// whole list.
pub(crate) fn listable(skills: &[ServedSkill]) -> Vec<Skill> {
    listed(skills).into_iter().map(|(_, skill)| skill).collect()
}

/// The skills of `skills` that [`listable`] keeps, in order, as they are:
/// the set the `skills` tool indexes and reads, so the tool and
/// `skills/list` never disagree about what a caller is served.
pub(crate) fn listed_skills(skills: Vec<ServedSkill>) -> Vec<ServedSkill> {
    let keep: HashSet<usize> = listed(&skills).into_iter().map(|(i, _)| i).collect();
    skills
        .into_iter()
        .enumerate()
        .filter(|(i, _)| keep.contains(i))
        .map(|(_, skill)| skill)
        .collect()
}

/// The one rule behind [`listable`] and [`listed_skills`]: the position and
/// wire form of every entry [`servable`] accepts, a repeated uri kept once
/// (the first wins, with a warning).
fn listed(skills: &[ServedSkill]) -> Vec<(usize, Skill)> {
    let mut seen = HashSet::new();
    let mut listed = Vec::with_capacity(skills.len());
    for (i, skill) in skills.iter().enumerate() {
        let Some(skill) = servable(skill) else {
            continue;
        };
        if !seen.insert(skill.uri.clone()) {
            crystalline_engine::warn_once::warn_once(&format!(
                "skill {} listed twice; the first one is kept",
                skill.uri
            ));
            continue;
        }
        listed.push((i, skill));
    }
    listed
}

/// The name each skill is shown under by the `skills` tool: bare, or
/// [`ServedSkill::qualified_name`] (`<domain>/<name>`) for every domain
/// skill whose bare name another served skill also has, or a built-in has
/// (the consolidated `crystalline-intelligence` is not served but still
/// reads by its bare name until 0.39.0). A built-in is always bare.
pub(crate) fn display_names(skills: &[ServedSkill]) -> Vec<String> {
    let mut count: HashMap<&str, usize> = HashMap::new();
    for skill in skills {
        *count.entry(skill.name.as_str()).or_default() += 1;
    }
    skills
        .iter()
        .map(|skill| {
            // The built-in clause keeps `crystalline-intelligence` bare for
            // the built-in. Remove in 0.39.0.
            let shared = count.get(skill.name.as_str()).copied().unwrap_or(0) > 1
                || crystalline_core::skill(&skill.name).is_some();
            match skill.origin {
                SkillOrigin::BuiltIn => skill.name.clone(),
                SkillOrigin::Folder { .. } | SkillOrigin::Engram { .. } if shared => {
                    skill.qualified_name()
                }
                SkillOrigin::Folder { .. } | SkillOrigin::Engram { .. } => skill.name.clone(),
            }
        })
        .collect()
}

/// The `skills` tool's index row for `skill` shown as `display`: name,
/// description, domain (`null` for a built-in), version (`null` when it has
/// none) and source (`built-in`, `folder` or `engram`).
pub(crate) fn index_row(skill: &ServedSkill, display: &str) -> Value {
    let (domain, source) = match &skill.origin {
        SkillOrigin::BuiltIn => (None, "built-in"),
        SkillOrigin::Folder { domain } => (Some(domain.as_str()), "folder"),
        SkillOrigin::Engram { domain, .. } => (Some(domain.as_str()), "engram"),
    };
    json!({
        "name": display,
        "description": skill.description,
        "domain": domain,
        "version": skill.version(),
        "source": source,
    })
}

/// The skill the `skills` tool was asked for by `asked`: its shown name, or
/// its `<domain>/<name>` even where the bare name is shown. Returns the
/// skill with the name the index shows for it. The error text
/// (without the tool's `skills: ` prefix) names every shown name for a name
/// nothing has, and the qualified choices for a bare name only domain
/// skills share.
pub(crate) fn resolve_skill<'a>(
    skills: &'a [ServedSkill],
    asked: &str,
) -> Result<(&'a ServedSkill, String), String> {
    let shown = display_names(skills);
    if let Some(i) = shown.iter().position(|name| name == asked) {
        return Ok((&skills[i], shown[i].clone()));
    }
    if let Some(i) = skills.iter().position(|s| s.qualified_name() == asked) {
        return Ok((&skills[i], shown[i].clone()));
    }
    let choices: Vec<&str> = skills
        .iter()
        .zip(&shown)
        .filter(|(skill, _)| skill.name == asked)
        .map(|(_, name)| name.as_str())
        .collect();
    if choices.is_empty() {
        Err(format!(
            "no skill named '{asked}'; this server serves you {}",
            shown.join(", ")
        ))
    } else {
        Err(format!(
            "'{asked}' names a skill in more than one place; ask for one of {}",
            choices.join(", ")
        ))
    }
}

/// What the `skills` tool answers for the file `path` of `skill` shown as
/// `display`: its text verbatim when it is UTF-8, else one sentence that
/// points at its resource uri. The error (without the tool's prefix) names
/// every file of the skill.
pub(crate) fn skill_file_text(
    skill: &ServedSkill,
    display: &str,
    path: &str,
) -> Result<String, String> {
    let Some(file) = skill.file(path) else {
        let paths: Vec<&str> = skill.files.iter().map(|f| f.path.as_str()).collect();
        return Err(format!(
            "skill '{display}' has no file '{path}'; its files are {}",
            paths.join(", ")
        ));
    };
    Ok(match std::str::from_utf8(&file.bytes) {
        Ok(text) => text.to_string(),
        Err(_) => format!(
            "'{path}' in skill '{display}' is a binary file of {} bytes; read it with resources/read at {}",
            file.bytes.len(),
            skill.file_uri(path)
        ),
    })
}

/// The cache scope of a read of one skill file or folder: public for a
/// built-in, which is the same static copy for every caller, private for a
/// domain skill, which only callers who may read the domain get.
/// `skills/list` and `skills/get` are always private and do not ask here.
pub(crate) fn skill_cache_scope(skill: &ServedSkill) -> CacheScope {
    match skill.origin {
        SkillOrigin::BuiltIn => CacheScope::Public,
        SkillOrigin::Folder { .. } | SkillOrigin::Engram { .. } => CacheScope::Private,
    }
}

/// Whether a skill under `prefix` is refused because the extension is off:
/// with `skills.serve` off or the harness's override off no domain skill is
/// reachable, from `resources/read` or from a direct `skills/get`, while the
/// built-ins stay readable (the resources capability stays declared, so the read is the
/// one path rmcp does not close for us).
pub(crate) fn refused_while_off(
    skills_serve: SkillsServe,
    gate: &HarnessGate,
    prefix: &str,
) -> bool {
    prefix != BUILT_IN_SKILL_PREFIX && !skills_extension_on(skills_serve, gate)
}

/// One skill file as resource contents: UTF-8 bytes as text, verbatim (no
/// byte order mark stripped, no line ending changed), anything else base64
/// in a blob, under [`skill_file_mime`]. The bytes a host digests are
/// exactly the bytes `skills/list` announced.
pub(crate) fn skill_contents(uri: &str, path: &str, bytes: &[u8]) -> ResourceContents {
    let mime = skill_file_mime(path, bytes);
    match std::str::from_utf8(bytes) {
        Ok(text) => ResourceContents::text(text, uri).with_mime_type(mime),
        Err(_) => ResourceContents::blob(BASE64.encode(bytes), uri).with_mime_type(mime),
    }
}

/// The invalid-params error for a directory uri that is no folder of a skill.
pub(crate) fn not_a_skill_directory(uri: &str) -> ErrorData {
    ErrorData::invalid_params(format!("not a skill directory: {uri}"), None)
}

/// The direct children of `dir` inside `skill` (`""` is the skill root):
/// files as resources with size and mime, subfolders as resources with mime
/// `inode/directory`, sorted by name. `None` when `dir` is not a folder of
/// the skill (a file, or a path no file lies under).
pub(crate) fn directory_listing(skill: &ServedSkill, dir: &str) -> Option<Vec<Resource>> {
    let prefix = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    // name -> the file's resource, or `None` for a subfolder.
    let mut children: std::collections::BTreeMap<
        &str,
        Option<&crystalline_core::served_skill::SkillFile>,
    > = std::collections::BTreeMap::new();
    for file in &skill.files {
        let Some(rest) = file.path.strip_prefix(&prefix) else {
            continue;
        };
        match rest.split_once('/') {
            Some((folder, _)) => {
                children.insert(folder, None);
            }
            None => {
                children.insert(rest, Some(file));
            }
        }
    }
    if children.is_empty() {
        return None;
    }
    Some(
        children
            .into_iter()
            .map(|(name, file)| match file {
                Some(file) => Resource::new(skill.file_uri(&file.path), name)
                    .with_mime_type(skill_file_mime(&file.path, &file.bytes))
                    .with_size(file.bytes.len() as u64),
                None => Resource::new(skill.directory_uri(&format!("{prefix}{name}")), name)
                    .with_mime_type(DIRECTORY_MIME_TYPE),
            })
            .collect(),
    )
}

/// The invalid-params error for a skill uri this server does not serve the
/// caller. Built from `uri` alone, so an unreadable domain and one that does
/// not exist read the same.
pub(crate) fn unknown_skill(uri: &str) -> ErrorData {
    ErrorData::invalid_params(
        format!("unknown skill '{uri}'; skills/list names every skill this server serves you"),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crystalline_core::served_skill::{SkillFile, built_in_skills};

    fn folder_skill(name: &str, skill_md: &str) -> ServedSkill {
        ServedSkill {
            prefix: "domain/eng".to_string(),
            name: name.to_string(),
            description: "d".to_string(),
            origin: SkillOrigin::Folder {
                domain: "eng".to_string(),
            },
            files: vec![SkillFile {
                path: "SKILL.md".to_string(),
                bytes: skill_md.as_bytes().to_vec(),
                sha256: None,
            }],
        }
    }

    /// A folder skill `name` in `domain`, its SKILL.md valid.
    fn in_domain(domain: &str, name: &str) -> ServedSkill {
        let mut skill = folder_skill(
            name,
            &format!("---\nname: {name}\ndescription: Use when {domain} needs it.\n---\n"),
        );
        skill.prefix = format!("domain/{domain}");
        skill.origin = SkillOrigin::Folder {
            domain: domain.to_string(),
        };
        skill
    }

    /// A served `SKILL.md` without a `description` is announced with none,
    /// never with the one the skill carries elsewhere, so the validator
    /// refuses it and the list leaves it out.
    #[test]
    fn a_skill_md_without_a_description_is_not_servable() {
        let skill = folder_skill("tide", "---\nname: tide\n---\n\n# Tide\n");
        assert_eq!(to_rmcp_skill(&skill).frontmatter.description, "");
        assert!(servable(&skill).is_none());
        assert!(servable(&in_domain("eng", "tide")).is_some(), "the control");
    }

    #[test]
    fn a_shared_or_built_in_name_is_shown_with_its_domain() {
        let mut skills = built_in_skills();
        skills.extend([
            in_domain("eng", "tide"),
            in_domain("eng", "shared"),
            in_domain("ops", "shared"),
            in_domain("eng", "crystalline-routing"),
            // Not served, but its bare name still reads the built-in.
            in_domain("eng", "crystalline-intelligence"),
        ]);
        let shown = display_names(&skills);
        assert_eq!(shown[0], "crystalline-routing");
        assert_eq!(
            &shown[skills.len() - 5..],
            [
                "tide",
                "eng/shared",
                "ops/shared",
                "eng/crystalline-routing",
                "eng/crystalline-intelligence"
            ]
        );
    }

    #[test]
    fn a_skill_resolves_by_its_shown_or_its_qualified_name() {
        let mut skills = built_in_skills();
        skills.extend([
            in_domain("eng", "tide"),
            in_domain("eng", "shared"),
            in_domain("ops", "shared"),
        ]);
        assert_eq!(resolve_skill(&skills, "tide").unwrap().0.name, "tide");
        let (tide, shown) = resolve_skill(&skills, "eng/tide").unwrap();
        assert_eq!((tide.name.as_str(), shown.as_str()), ("tide", "tide"));
        let (ops, shown) = resolve_skill(&skills, "ops/shared").unwrap();
        assert_eq!(
            (ops.prefix.as_str(), shown.as_str()),
            ("domain/ops", "ops/shared")
        );
        let (routing, _) = resolve_skill(&skills, "crystalline-routing").unwrap();
        assert_eq!(routing.origin, SkillOrigin::BuiltIn);
        let shared = resolve_skill(&skills, "shared").unwrap_err();
        assert!(
            shared.contains("ask for one of eng/shared, ops/shared"),
            "{shared}"
        );
        let missing = resolve_skill(&skills, "nope").unwrap_err();
        assert!(
            missing.starts_with("no skill named 'nope'")
                && missing.contains("crystalline-routing")
                && missing.contains("eng/shared"),
            "{missing}"
        );
    }

    #[test]
    fn an_index_row_names_domain_version_and_source() {
        let built_in = built_in_skills().remove(0);
        assert_eq!(
            index_row(&built_in, "crystalline-routing"),
            json!({
                "name": "crystalline-routing",
                "description": built_in.description,
                "domain": null,
                "version": crystalline_core::VERSION,
                "source": "built-in",
            })
        );
        let row = index_row(&in_domain("eng", "tide"), "eng/tide");
        assert_eq!(
            (
                &row["name"],
                &row["domain"],
                &row["version"],
                &row["source"]
            ),
            (
                &json!("eng/tide"),
                &json!("eng"),
                &Value::Null,
                &json!("folder")
            )
        );
    }

    #[test]
    fn a_skill_file_reads_as_text_or_points_at_its_uri() {
        let mut skill = in_domain("eng", "tide");
        skill.files.push(SkillFile {
            path: "logo.png".to_string(),
            bytes: vec![0x89, b'P', 0, 0xff],
            sha256: None,
        });
        assert!(
            skill_file_text(&skill, "tide", "SKILL.md")
                .unwrap()
                .starts_with("---\nname: tide")
        );
        assert_eq!(
            skill_file_text(&skill, "tide", "logo.png").unwrap(),
            "'logo.png' in skill 'tide' is a binary file of 4 bytes; read it with resources/read at skill://domain/eng/tide/logo.png"
        );
        assert_eq!(
            skill_file_text(&skill, "tide", "nope").unwrap_err(),
            "skill 'tide' has no file 'nope'; its files are SKILL.md, logo.png"
        );
    }

    #[test]
    fn listed_skills_keep_what_skills_list_keeps() {
        let good = in_domain("eng", "good");
        let mismatch = folder_skill("mismatch", "---\nname: other\ndescription: Other.\n---\n");
        let kept = listed_skills(vec![good.clone(), mismatch, good.clone()]);
        assert_eq!(kept, [good]);
    }

    #[test]
    fn a_directory_listing_names_the_direct_children_only() {
        let mut skill = folder_skill("tide", "---\nname: tide\n---\n");
        for path in ["README.md", "scripts/chart.sh", "scripts/deep/a.txt"] {
            skill.files.push(SkillFile {
                path: path.to_string(),
                bytes: b"x".to_vec(),
                sha256: None,
            });
        }
        let root = directory_listing(&skill, "").unwrap();
        let names: Vec<&str> = root.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["README.md", "SKILL.md", "scripts"]);
        assert_eq!(root[2].mime_type.as_deref(), Some("inode/directory"));
        assert_eq!(root[0].size, Some(1));
        let scripts = directory_listing(&skill, "scripts").unwrap();
        assert_eq!(scripts.len(), 2);
        assert_eq!(scripts[1].uri, "skill://domain/eng/tide/scripts/deep");
        assert!(directory_listing(&skill, "SKILL.md").is_none());
        assert!(directory_listing(&skill, "nope").is_none());
    }

    #[test]
    fn an_unknown_skill_error_is_built_from_the_uri_alone() {
        let hidden = unknown_skill("skill://domain/lab/x/SKILL.md")
            .message
            .to_string();
        let missing = unknown_skill("skill://domain/nosuch/x/SKILL.md")
            .message
            .to_string();
        assert!(hidden.contains("skill://domain/lab/x/SKILL.md"), "{hidden}");
        assert_eq!(
            hidden.replace("skill://domain/lab/", "skill://domain/nosuch/"),
            missing
        );
    }

    #[test]
    fn a_skill_keeps_its_frontmatter_and_digests_its_files() {
        let md =
            "---\nname: tide\ndescription: Tides.\nmetadata:\n  version: 1.2.0\n---\n\n# Tide\n";
        let mut skill = folder_skill("tide", md);
        skill.files.push(SkillFile {
            path: "scripts/chart.sh".to_string(),
            bytes: b"echo hi\n".to_vec(),
            sha256: Some("sha256:".to_string() + &"a".repeat(64)),
        });
        let wire = to_rmcp_skill(&skill);
        assert_eq!(wire.uri, "skill://domain/eng/tide/SKILL.md");
        assert_eq!(wire.frontmatter.name, "tide");
        assert_eq!(wire.frontmatter.description, "Tides.");
        assert_eq!(
            wire.frontmatter.extra.get("metadata"),
            Some(&serde_json::json!({ "version": "1.2.0" }))
        );
        assert!(!wire.frontmatter.extra.contains_key("name"));
        let SkillResources::Files(files) = &wire.resources else {
            panic!("files listed")
        };
        assert_eq!(
            files[0],
            SkillResource::from_bytes(wire.uri.clone(), md.as_bytes())
        );
        assert_eq!(files[1].uri, "skill://domain/eng/tide/scripts/chart.sh");
        assert_eq!(files[1].digest, "sha256:".to_string() + &"a".repeat(64));
        assert_eq!(files[1].size, 8);
    }

    #[test]
    fn listable_drops_an_invalid_skill_and_a_repeated_uri() {
        let good = folder_skill("good", "---\nname: good\ndescription: Good.\n---\n");
        let mismatch = folder_skill("mismatch", "---\nname: other\ndescription: Other.\n---\n");
        let listed = listable(&[good.clone(), mismatch, good]);
        let uris: Vec<&str> = listed.iter().map(|s| s.uri.as_str()).collect();
        assert_eq!(uris, ["skill://domain/eng/good/SKILL.md"]);
    }

    #[test]
    fn a_skill_the_list_leaves_out_is_not_servable_either() {
        let mismatch = folder_skill("mismatch", "---\nname: other\ndescription: Other.\n---\n");
        assert!(servable(&mismatch).is_none());
        assert!(listable(std::slice::from_ref(&mismatch)).is_empty());
        let mut bad_digest = folder_skill("good", "---\nname: good\ndescription: Good.\n---\n");
        bad_digest.files[0].sha256 = Some("sha256:XYZ".to_string());
        assert!(servable(&bad_digest).is_none());
        assert!(listable(std::slice::from_ref(&bad_digest)).is_empty());
        let good = folder_skill("good", "---\nname: good\ndescription: Good.\n---\n");
        assert_eq!(servable(&good), Some(to_rmcp_skill(&good)));
    }

    #[test]
    fn every_built_in_is_listable() {
        let built_ins = built_in_skills();
        let listed = listable(&built_ins);
        assert_eq!(listed.len(), built_ins.len());
        rmcp::model::validate_skills(&listed).unwrap();
    }

    #[test]
    fn the_extension_follows_skills_serve_and_the_override() {
        let gate = HarnessGate::default();
        assert!(skills_extension_on(SkillsServe::Auto, &gate));
        assert!(skills_extension_on(SkillsServe::Always, &gate));
        assert!(!skills_extension_on(SkillsServe::Never, &gate));
        let off = HarnessGate {
            skills_mcp_off: true,
            ..HarnessGate::default()
        };
        assert!(!skills_extension_on(SkillsServe::Auto, &off));
        assert!(!skills_extension_on(SkillsServe::Always, &off));
    }

    #[test]
    fn only_a_domain_skill_is_refused_while_the_extension_is_off() {
        let gate = HarnessGate::default();
        assert!(refused_while_off(SkillsServe::Never, &gate, "domain/eng"));
        assert!(!refused_while_off(SkillsServe::Never, &gate, "builtin"));
        assert!(!refused_while_off(SkillsServe::Auto, &gate, "domain/eng"));
        assert!(!refused_while_off(SkillsServe::Always, &gate, "domain/eng"));
        // The override off closes the extension as serve off does: the
        // harness gets its domain skills as files instead.
        let off = HarnessGate {
            skills_mcp_off: true,
            ..HarnessGate::default()
        };
        assert!(refused_while_off(SkillsServe::Auto, &off, "domain/eng"));
        assert!(!refused_while_off(SkillsServe::Auto, &off, "builtin"));
    }

    #[test]
    fn skill_contents_keep_the_bytes_verbatim() {
        let text = |c: &ResourceContents| match c {
            ResourceContents::TextResourceContents {
                text, mime_type, ..
            } => (text.clone(), mime_type.clone()),
            other => panic!("text: {other:?}"),
        };
        let crlf = skill_contents("skill://x", "refs/crlf.md", b"a\r\nb\r\n");
        assert_eq!(
            text(&crlf),
            ("a\r\nb\r\n".to_string(), Some("text/markdown".to_string()))
        );
        let bom = skill_contents("skill://x", "bom.txt", "\u{feff}hi".as_bytes());
        assert_eq!(text(&bom).0.as_bytes(), "\u{feff}hi".as_bytes());
        let bytes = [0x89, b'P', b'N', b'G', 0, 0xff];
        match skill_contents("skill://x", "logo.bin", &bytes) {
            ResourceContents::BlobResourceContents {
                blob, mime_type, ..
            } => {
                assert_eq!(BASE64.decode(blob).unwrap(), bytes);
                assert_eq!(mime_type.as_deref(), Some("application/octet-stream"));
            }
            other => panic!("blob: {other:?}"),
        }
    }

    #[test]
    fn a_built_in_read_is_public_and_a_domain_read_private() {
        let built_in = built_in_skills().remove(0);
        assert_eq!(skill_cache_scope(&built_in), CacheScope::Public);
        let folder = folder_skill("good", "---\nname: good\ndescription: Good.\n---\n");
        assert_eq!(skill_cache_scope(&folder), CacheScope::Private);
    }
}

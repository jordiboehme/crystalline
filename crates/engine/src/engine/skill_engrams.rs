//! The write rules for skill engrams: a `type: skill` engram whose files live
//! under `assets/skills/<name>/`.
//!
//! Only a text whose type is `skill` after the write is checked; any other
//! text pays one parse and nothing else. A skill write is refused when its
//! name is taken in the domain (by another skill engram or a folder skill),
//! when it would land in a folder the MANIFEST's `## Provisioning` section
//! declares (sync would never index it), when it creates a skill or changes
//! its `version` to something that is not `MAJOR.MINOR.PATCH`, and when it
//! renames a skill onto a folder that already holds files. A new skill
//! without a version gets `1.0.0`. Missing keys are never refused: they go
//! to the receipt as `skill_findings`, so an old `type: skill` engram from
//! before skill engrams existed still edits.
//!
//! A co-editing room saves on a debounce while somebody types, so it sees
//! half-typed values. Its save meets only the provisioned-folder rule and
//! gets the receipt notes ([`SkillRules::Room`]).

use std::collections::{BTreeMap, BTreeSet};

use crystalline_core::provision::skill_folders;
use crystalline_core::served_skill::{contained_skills_root, over_skill_limits, skills_roots};
use crystalline_core::skill_engram::{
    FIRST_SKILL_VERSION, SKILL_TYPE, SkillEngram, SkillVersion, rewrite_skill_folder_links,
    skill_name_of_asset, version_hint,
};

use super::*;
use crate::scope::Scope;

/// Which rules a skill write meets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SkillRules {
    /// A write, an edit or a save outside a room: every refusal, the
    /// `1.0.0` fill and the rename's link rewrite.
    Write,
    /// A co-editing room's debounced save: only the provisioned-folder
    /// refusal and the receipt notes. Text the engine changed would not
    /// flow back into the room's document.
    Room,
}

/// What a skill write does to its text before it lands.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PreparedSkillWrite {
    /// The text to land.
    pub text: String,
    /// Whether `version: 1.0.0` was set on a new skill.
    pub filled_version: bool,
    /// The skill's name before and after, when the write renamed it.
    pub rename: Option<(String, String)>,
    /// The old name of a skill a room save renamed: its files stay where
    /// they are.
    pub unmoved_rename: Option<String>,
}

impl PreparedSkillWrite {
    /// A text no skill rule touched.
    fn untouched(text: String) -> Self {
        PreparedSkillWrite {
            text,
            filled_version: false,
            rename: None,
            unmoved_rename: None,
        }
    }
}

/// What a skill write is checked against, gathered before the write (the
/// edit's text closure cannot await).
#[derive(Debug, Clone, Default)]
pub(crate) struct SkillWriteFacts {
    domain: String,
    /// The engram's domain-relative path.
    rel: String,
    /// Every other skill name the writer's view shows in the domain, with
    /// where it lives.
    names: BTreeMap<String, String>,
    /// The provisioned folder `rel` lies in, domain-relative.
    provisioned: Option<String>,
    /// The skill names whose `assets/skills/<name>/` holds files.
    held: BTreeSet<String>,
}

/// Whether `text` is a skill engram: it parses and its type is `skill`.
pub(crate) fn is_skill_text(text: &str) -> bool {
    parse_engram(text).is_ok_and(|engram| engram.frontmatter.engram_type.trim() == SKILL_TYPE)
}

/// A frontmatter text that is present and not blank, trimmed.
fn present(value: Option<&String>) -> Option<&str> {
    value.map(|v| v.trim()).filter(|v| !v.is_empty())
}

impl SkillWriteFacts {
    /// What `rules` do to `text`, the text a write of `self.rel` would land,
    /// with `before` the text it replaces (`None` for a create). Only a text
    /// that is a skill engram is checked.
    pub(crate) fn prepare(
        &self,
        before: Option<&str>,
        text: String,
        rules: SkillRules,
    ) -> Result<PreparedSkillWrite> {
        let Some(after) = SkillEngram::from_source(&self.rel, &text) else {
            return Ok(PreparedSkillWrite::untouched(text));
        };
        if let Some(folder) = &self.provisioned {
            return Err(EngineError::Conflict(format!(
                "skill engrams cannot live in `{folder}/`: the MANIFEST's Provisioning section declares it, so the engram would not be indexed; write it in `agent-skills/`"
            )));
        }
        let before = before.and_then(|b| SkillEngram::from_source(&self.rel, b));
        let old_name = before.as_ref().and_then(|b| present(b.name.as_ref()));
        let new_name = present(after.name.as_ref());
        let renamed = match (old_name, new_name) {
            (Some(old), Some(new)) if old != new => Some((old.to_string(), new.to_string())),
            _ => None,
        };
        if rules == SkillRules::Room {
            return Ok(PreparedSkillWrite {
                unmoved_rename: renamed.map(|(old, _)| old),
                ..PreparedSkillWrite::untouched(text)
            });
        }
        let create = before.is_none();
        // A name is checked when the write gives it: a skill that came in
        // through a merge with a clash still edits.
        if let Some(name) = new_name
            && (create || old_name != Some(name))
            && let Some(at) = self.names.get(name)
        {
            return Err(EngineError::Conflict(format!(
                "skill name `{name}` is already used in domain `{}` by {at}; pick another name",
                self.domain
            )));
        }
        // A version is checked when the write sets it: an old malformed one
        // the write leaves as it was is only noted.
        let version = present(after.version.as_ref());
        if let Some(version) = version
            && SkillVersion::parse(version).is_none()
            && (create
                || before.as_ref().and_then(|b| present(b.version.as_ref())) != Some(version))
        {
            return Err(EngineError::Invalid(format!(
                "version `{version}` is not MAJOR.MINOR.PATCH (three numbers, like 1.0.0)"
            )));
        }
        let mut prepared = PreparedSkillWrite::untouched(text);
        if let Some((old, new)) = &renamed {
            if self.held.contains(new) {
                return Err(EngineError::Conflict(format!(
                    "assets/skills/{new}/ already holds files that no skill engram owns; delete them or pick another name"
                )));
            }
            if let Some(parts) = crystalline_core::frontmatter::split_frontmatter(&prepared.text) {
                let body = rewrite_skill_folder_links(parts.body, &self.rel, old, new);
                prepared.text = format!("{}{}{}{body}", parts.open, parts.yaml, parts.close);
            }
            prepared.rename = renamed;
        }
        if create && version.is_none() {
            prepared.text = crystalline_core::emit::set_frontmatter_field(
                &prepared.text,
                "version",
                FIRST_SKILL_VERSION,
            );
            prepared.filled_version = true;
        }
        Ok(prepared)
    }
}

/// Put `skill_findings`, `skill_hint` and `skill_notice` on a landed write's
/// receipt: what keeps the skill in `after` from being served, the hint when
/// it changed without a version raise, and what the write did on its own.
/// Nothing for a text that is not a skill engram.
pub(crate) fn note_skill_write(
    receipt: &mut Value,
    before: Option<&str>,
    after: &str,
    prepared: &PreparedSkillWrite,
) {
    let Some(skill) = SkillEngram::from_source("", after) else {
        return;
    };
    let findings: Vec<Value> = skill
        .findings()
        .into_iter()
        .map(|finding| {
            json!({
                "code": finding.code,
                "message": format!(
                    "{}; the skill is not served until this is fixed",
                    finding.message
                ),
            })
        })
        .collect();
    if !findings.is_empty() {
        receipt["skill_findings"] = json!(findings);
    }
    let before = before.and_then(|b| SkillEngram::from_source("", b));
    if let Some(hint) = version_hint(before.as_ref(), &skill) {
        receipt["skill_hint"] = json!(hint);
    }
    let name = present(skill.name.as_ref());
    if prepared.filled_version {
        receipt["skill_notice"] = json!(match name {
            Some(name) => format!(
                "set version {FIRST_SKILL_VERSION} on new skill `{name}`; raise it on every change"
            ),
            None => format!(
                "set version {FIRST_SKILL_VERSION} on the new skill; raise it on every change"
            ),
        });
    } else if let Some(old) = &prepared.unmoved_rename {
        receipt["skill_notice"] = json!(format!(
            "the files of this skill stay under assets/skills/{old}/; rename it with edit_engram set_frontmatter name to move them"
        ));
    }
}

impl Engine {
    /// Every skill engram this view shows in the domain, with its parsed
    /// text: the base rows of type `skill` seen through the view (the
    /// author's own drafts in, other authors' out), each read as this view
    /// reads it. The one enumerator of a domain's skill engrams.
    pub(crate) async fn skill_engrams_in(
        &self,
        view: &DomainView<'_>,
    ) -> Result<Vec<(EngramDescriptor, SkillEngram)>> {
        let domain = view.domain();
        let source = self.content_source(domain)?;
        let base = self
            .reader()
            .list_engrams(domain, None, Some(SKILL_TYPE))
            .await?;
        let mut skills = Vec::new();
        for desc in view.list_over(base).await? {
            if desc.engram_type.trim() != SKILL_TYPE {
                continue;
            }
            let Some(text) = view.text_at(&source, &desc).await? else {
                continue;
            };
            if let Some(skill) = SkillEngram::from_source(&desc.path, &text) {
                skills.push((desc, skill));
            }
        }
        Ok(skills)
    }

    /// Every skill name this view shows in the domain except the engram at
    /// `except_path`: name -> where it lives (`agent-skills/x.md` for an
    /// engram, `folder skill skills/x` for a folder skill). Folder skills come
    /// from the roots Part 1 serves `scope`: a root outside the domain only
    /// for the machine owner, so nobody else is told of it.
    pub(crate) async fn skill_names_besides(
        &self,
        view: &DomainView<'_>,
        except_path: &str,
        scope: &Scope,
    ) -> Result<BTreeMap<String, String>> {
        let mut names = BTreeMap::new();
        for (desc, skill) in self.skill_engrams_in(view).await? {
            if desc.path == except_path {
                continue;
            }
            if let Some(name) = present(skill.name.as_ref()) {
                names.entry(name.to_string()).or_insert(desc.path);
            }
        }
        let domain = view.domain().to_string();
        let Some(entry) = self.registered_domain_entries().get(&domain).cloned() else {
            return Ok(names);
        };
        if entry.is_virtual() {
            return Ok(names);
        }
        // Read here: the task-local limit does not reach the blocking pool.
        let owner = super::skills_catalog::owner_reads_everywhere(
            scope,
            crate::read_limit::current().as_deref(),
        );
        let folders = tokio::task::spawn_blocking(move || {
            let base = entry
                .file_path()
                .and_then(|dir| std::fs::canonicalize(dir).ok());
            let mut found = Vec::new();
            for root in skills_roots(&domain, &entry) {
                if !root.exists() {
                    continue;
                }
                let root = if owner {
                    std::fs::canonicalize(&root).unwrap_or(root)
                } else {
                    match contained_skills_root(&domain, &entry, &root) {
                        Some(canonical) => canonical,
                        None => continue,
                    }
                };
                let shown = match &base {
                    Some(base) if root.starts_with(base) => {
                        crystalline_core::layout::slash_rel(base, &root)
                    }
                    _ => root.display().to_string(),
                };
                let mut notices = Vec::new();
                for (name, _) in skill_folders(&root, None, &mut notices) {
                    let at = if shown.is_empty() {
                        name.clone()
                    } else {
                        format!("{shown}/{name}")
                    };
                    found.push((name, format!("folder skill {at}")));
                }
            }
            found
        })
        .await
        .unwrap_or_default();
        for (name, at) in folders {
            names.entry(name).or_insert(at);
        }
        Ok(names)
    }

    /// The facts the `rules` check a skill write of `rel` against, read
    /// through the writer's `view`. A room's save needs the provisioned
    /// folder alone.
    pub(crate) async fn skill_write_facts(
        &self,
        view: &DomainView<'_>,
        rel: &str,
        scope: &Scope,
        rules: SkillRules,
    ) -> Result<SkillWriteFacts> {
        let domain = view.domain().to_string();
        let mut facts = SkillWriteFacts {
            domain: domain.clone(),
            rel: rel.to_string(),
            provisioned: self.provisioned_folder_of(&domain, rel),
            ..SkillWriteFacts::default()
        };
        if rules == SkillRules::Room {
            return Ok(facts);
        }
        facts.names = self.skill_names_besides(view, rel, scope).await?;
        facts.held = view
            .attachments()
            .await?
            .iter()
            .filter_map(|row| skill_name_of_asset(&row.path).map(str::to_string))
            .collect();
        Ok(facts)
    }

    /// The folder the MANIFEST's `## Provisioning` section declares that
    /// `rel` lies in, domain-relative. File domains only: a virtual domain
    /// provisions nothing from its own tree.
    fn provisioned_folder_of(&self, domain: &str, rel: &str) -> Option<String> {
        let Ok(ContentSource::File { root }) = self.content_source(domain) else {
            return None;
        };
        let layout = DomainLayout::at(
            &root,
            ReflectionMode::declared(self.reflection_switch(domain)),
        );
        if layout.classify(rel) != PathClass::Artifact {
            return None;
        }
        crystalline_core::manifest::in_root_artifact_dirs(&root)
            .iter()
            .map(|dir| crystalline_core::layout::slash_rel(&root, dir))
            .filter(|dir| {
                rel == dir
                    || rel
                        .strip_prefix(dir.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            })
            .min_by_key(String::len)
    }

    /// Refuse a write of `new_len` bytes at the attachment `path` that would
    /// take its skill (`assets/skills/<name>/`) past the limits
    /// [`over_skill_limits`] sets. The skill's files are counted through
    /// `view`, so in review mode the author's own drafts count and other
    /// authors' do not. A file the write replaces counts with its new size
    /// only. A replacement that grows nothing is let through, so a skill that
    /// came in over the limits (through a sync) can still shrink. A path
    /// outside a skill folder is not checked.
    pub(crate) async fn refuse_over_skill_limits(
        &self,
        view: &DomainView<'_>,
        path: &str,
        new_len: u64,
    ) -> Result<()> {
        let Some(name) = skill_name_of_asset(path) else {
            return Ok(());
        };
        let mut files = 1usize;
        let mut bytes = new_len;
        let mut replaced = None;
        for row in view.attachments().await? {
            if skill_name_of_asset(&row.path) != Some(name) {
                continue;
            }
            if row.path == path {
                replaced = Some(row.size);
                continue;
            }
            files += 1;
            bytes += row.size;
        }
        let Some(reason) = over_skill_limits(files, bytes) else {
            return Ok(());
        };
        if replaced.is_some_and(|old| new_len <= old) {
            return Ok(());
        }
        Err(EngineError::Invalid(format!(
            "skill `{name}` would hold {files} files and {bytes} bytes: {reason}"
        )))
    }

    /// The hint a landed change of the skill file `path` carries: the skill
    /// engram that owns its folder in `view`, its version and where to raise
    /// it. `None` for a path outside a skill folder or a folder no skill
    /// engram owns; a failed read is no hint either, since the change itself
    /// already landed.
    pub(crate) async fn skill_file_hint(
        &self,
        view: &DomainView<'_>,
        path: &str,
    ) -> Option<String> {
        let name = skill_name_of_asset(path)?;
        let skills = self.skill_engrams_in(view).await.ok()?;
        let (desc, skill) = skills
            .into_iter()
            .find(|(_, skill)| present(skill.name.as_ref()) == Some(name))?;
        let version = present(skill.version.as_ref()).unwrap_or("not set");
        Some(format!(
            "a file of skill `{name}` changed: raise its version (now {version}) with edit_engram on `{}`",
            desc.permalink
        ))
    }

    /// What a skill write of `rel` does to `text` before it lands, with
    /// `before` the text this view holds there (`None` for a create):
    /// refusals, the `1.0.0` fill and the rename's link rewrite.
    pub(crate) async fn prepare_skill_write(
        &self,
        view: &DomainView<'_>,
        rel: &str,
        before: Option<&str>,
        text: String,
        scope: &Scope,
    ) -> Result<PreparedSkillWrite> {
        self.skill_write_facts(view, rel, scope, SkillRules::Write)
            .await?
            .prepare(before, text, SkillRules::Write)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SKILL: &str = "---\ntype: skill\ntitle: One\npermalink: one\nname: one\ndescription: The one skill.\nversion: 1.0.0\nstatus: stable\n---\n\n# One\n\nSee [run](../assets/skills/one/run.sh).\n";

    fn facts() -> SkillWriteFacts {
        SkillWriteFacts {
            domain: "eng".to_string(),
            rel: "agent-skills/one.md".to_string(),
            ..SkillWriteFacts::default()
        }
    }

    #[test]
    fn a_text_that_is_not_a_skill_is_untouched() {
        let text = SKILL.replace("type: skill", "type: engram");
        let mut facts = facts();
        facts.provisioned = Some("skills".to_string());
        let prepared = facts
            .prepare(None, text.clone(), SkillRules::Write)
            .unwrap();
        assert_eq!(prepared, PreparedSkillWrite::untouched(text));
    }

    #[test]
    fn a_room_save_only_notes_a_half_typed_version_and_a_new_name() {
        let typed = SKILL
            .replace("version: 1.0.0", "version: 1.1")
            .replace("name: one", "name: release-c");
        let mut facts = facts();
        facts.held.insert("release-c".to_string());
        let prepared = facts
            .prepare(Some(SKILL), typed.clone(), SkillRules::Room)
            .unwrap();
        assert_eq!(prepared.text, typed, "a room's text is never changed");
        assert!(!prepared.filled_version);
        assert_eq!(prepared.unmoved_rename.as_deref(), Some("one"));

        let mut receipt = json!({});
        note_skill_write(&mut receipt, Some(SKILL), &typed, &prepared);
        assert_eq!(receipt["skill_findings"][0]["code"], "K003", "{receipt}");
        assert_eq!(
            receipt["skill_notice"],
            "the files of this skill stay under assets/skills/one/; rename it with edit_engram set_frontmatter name to move them"
        );
    }

    #[test]
    fn a_room_save_still_meets_the_provisioned_folder() {
        let mut facts = facts();
        facts.provisioned = Some("skills".to_string());
        let refused = facts
            .prepare(Some(SKILL), SKILL.to_string(), SkillRules::Room)
            .unwrap_err();
        assert!(refused.to_string().contains("`skills/`"), "{refused}");
    }

    #[test]
    fn a_rename_rewrites_the_own_folder_links_and_refuses_a_held_folder() {
        let renamed = SKILL.replace("name: one", "name: two");
        let prepared = facts()
            .prepare(Some(SKILL), renamed.clone(), SkillRules::Write)
            .unwrap();
        assert!(
            prepared.text.contains("(../assets/skills/two/run.sh)"),
            "{}",
            prepared.text
        );
        assert_eq!(
            prepared.rename,
            Some(("one".to_string(), "two".to_string()))
        );

        let mut held = facts();
        held.held.insert("two".to_string());
        let refused = held
            .prepare(Some(SKILL), renamed, SkillRules::Write)
            .unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("assets/skills/two/ already holds files"),
            "{refused}"
        );
    }
}

//! The write rules for skill engrams: a `type: skill` engram whose files live
//! under `assets/skills/<name>/`.
//!
//! Only a text whose type is `skill` after the write is checked; any other
//! text pays one parse and nothing else. A skill write is refused when its
//! name is taken in the domain (by another skill engram or a folder skill),
//! when it would land in a folder the MANIFEST's `## Provisioning` section
//! declares (sync would never index it), when it creates a skill or changes
//! its `version` to something that is not `MAJOR.MINOR.PATCH`, and when it
//! renames a skill that holds files onto a folder that already holds files
//! (unless the engram already links into that folder: its own files,
//! stranded there by a room save) or onto a name that is not a valid skill
//! name, and when it renames a skill whose folder another skill engram
//! links into (the move would break those links; the refusal names the
//! engram). A refusal names no path for a writer inside somebody else's
//! draft. A new skill (a write, or an edit that makes an engram `type:
//! skill`) is refused without a `name` or a `description`, as the Agent
//! Skills rules ask, and gets `1.0.0` when it has no version. An edit of an
//! existing skill is never refused over a missing key: it goes to the
//! receipt as `skill_findings`, so an old `type: skill` engram from before
//! skill engrams existed still edits.
//!
//! A co-editing room saves on a debounce while somebody types, so it sees
//! half-typed values. Its save meets only the provisioned-folder rule and
//! gets the receipt notes ([`SkillRules::Room`]).
//!
//! The files under `assets/skills/<name>/` belong to the skill engram of
//! that name as a whole. A landed rename moves them to the new name's folder
//! ([`Engine::finish_skill_write`]), a delete takes them along
//! ([`Engine::cascade_skill_files`]), and both leave them where they are
//! while another skill engram still has the name. A move inside a domain
//! leaves them alone: the folder follows the name, not the path.

use std::collections::{BTreeMap, BTreeSet};

use crystalline_core::provision::skill_folders;
use crystalline_core::served_skill::{
    ServedSkill, SkillFile, contained_skills_root, is_valid_skill_name, over_skill_limits,
    skills_roots,
};
use crystalline_core::skill_engram::{
    FIRST_SKILL_VERSION, LinkAddresses, SKILL_TYPE, SkillEngram, SkillVersion, engram_link_targets,
    linked_skill_folders, links_into_skill_folder, rewrite_skill_folder_links, served_from_engram,
    skill_asset_dir, skill_file_of_asset, skill_folder_spelling, skill_name_of_asset, version_hint,
};

use super::attachments::FileOf;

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
    /// A restore of a deleted engram's text (a room keeps its text after
    /// the file went): every refusal [`SkillRules::Write`] makes, a create
    /// when nothing stands at the path and an edit when something does,
    /// but the text lands as sent. No `1.0.0` fill and no link rewrite,
    /// since the room goes on with its own text, and a rename leaves the
    /// files where they are, as a room's save does. A restore over a skill
    /// engram that stands at the path is an edit with no folder move: a
    /// name it brings back that is not a valid skill name is not refused
    /// (a restore brings back what was there), the files stay in the folder
    /// of the name the engram had, and the receipt notes `K002`.
    Restore,
}

/// Where a new skill's `name` and `description` are written, for the
/// refusal that misses them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SkillKeysIn {
    /// A `write_engram`: plain keys in its `metadata` parameter.
    Metadata,
    /// An edit, a save or a restore: keys in the text's frontmatter.
    #[default]
    Frontmatter,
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
    /// they are. Only a valid skill name: one that is not has no folder of
    /// its own, so there is nothing to say how to move.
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
    /// The skill names whose `assets/skills/<name>/` holds files, with how
    /// many and how many bytes.
    held: BTreeMap<String, (usize, u64)>,
    /// The skill folders another skill engram links into: name -> where
    /// that engram lives. Its files are that engram's, whatever its name.
    linked: BTreeMap<String, String>,
    /// The skill names whose files lie in folders that differ only in
    /// letter case, none of them exact, with the clash in words: a rename
    /// of such a skill has no one folder to move.
    clashes: BTreeMap<String, String>,
    /// Whether the writer works inside somebody else's draft (a join): a
    /// refusal then names no path, since the path can be one only the
    /// owner's draft holds.
    joined: bool,
    /// Where the refusal for a new skill without a name or a description
    /// tells the writer to put them.
    pub(crate) keys_in: SkillKeysIn,
}

/// The refusal for a skill engram that would land in `folder`, a folder the
/// MANIFEST's `## Provisioning` section declares: a write, an edit and a move
/// all answer with it.
pub(crate) fn provisioned_skill_refusal(folder: &str) -> EngineError {
    EngineError::Conflict(format!(
        "skill engrams cannot live in `{folder}/`: the MANIFEST's Provisioning section declares it, so the engram would not be indexed; write it in `agent-skills/`"
    ))
}

/// The refusal for a skill name that is not a valid skill name: a create, a
/// rename and `set_frontmatter` all answer with it.
pub(crate) fn invalid_skill_name(name: &str) -> EngineError {
    EngineError::Invalid(format!(
        "skill name `{name}` is not valid: use lowercase letters, digits and single hyphens, at most 64 characters"
    ))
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
            return Err(provisioned_skill_refusal(folder));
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
                unmoved_rename: renamed
                    .map(|(old, _)| old)
                    .filter(|old| is_valid_skill_name(old)),
                ..PreparedSkillWrite::untouched(text)
            });
        }
        // Where a refusal says a skill lives: nowhere under a join.
        let at = |path: &str| {
            if self.joined {
                String::new()
            } else {
                format!(" by {path}")
            }
        };
        let create = before.is_none();
        // A new skill needs a name and a description, as the Agent Skills
        // rules ask. An edit of a skill that has neither (one from before
        // skill engrams existed) only notes it.
        if create {
            let missing: Vec<String> = after
                .missing_for_create()
                .into_iter()
                .map(|f| f.message)
                .collect();
            if !missing.is_empty() {
                let fix = match self.keys_in {
                    SkillKeysIn::Metadata => "pass them as plain keys in metadata",
                    SkillKeysIn::Frontmatter => "add them as keys to the frontmatter",
                };
                return Err(EngineError::Invalid(format!(
                    "{}; {fix}, or write the engram with another type",
                    missing.join("; ")
                )));
            }
            // A new skill's files live in the folder of its name, so a
            // name that is not a skill name is refused, as a rename's is.
            // An edit of a skill that has one (from a merge, a sync or a
            // room) only notes it.
            if let Some(name) = new_name
                && !is_valid_skill_name(name)
            {
                return Err(invalid_skill_name(name));
            }
        }
        // A name is checked when the write gives it: a skill that came in
        // through a merge with a clash still edits. In any letter case, as
        // verify's K006 reads it: `Foo` and `foo` read one folder.
        if let Some(name) = new_name
            && (create || old_name != Some(name))
            && let Some(holder) = name_holder(&self.names, name)
        {
            return Err(EngineError::Conflict(format!(
                "skill name `{name}` is already used in domain `{}`{}; pick another name",
                self.domain,
                at(holder)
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
        // A folder another skill engram links into holds that engram's
        // files, whatever names say: a room save may have renamed it away.
        // A new skill or a rename never takes such a folder over.
        if let Some(name) = new_name
            && (create || renamed.is_some())
            && self.held.contains_key(name)
            && let Some(linker) = self.linked.get(name)
        {
            return Err(EngineError::Conflict(match self.joined {
                false => format!(
                    "assets/skills/{name}/ holds the files of skill engram {linker}, which links into it; pick another name"
                ),
                true => format!(
                    "assets/skills/{name}/ holds the files of another skill engram, which links into it; pick another name"
                ),
            }));
        }
        // A rename moves the whole folder, so it would break the links
        // another skill engram has into it. Refused while one does.
        if let Some((old, _)) = &renamed
            && rules == SkillRules::Write
            && self.held.contains_key(old.as_str())
            && let Some(linker) = self.linked.get(old.as_str())
        {
            return Err(EngineError::Conflict(match self.joined {
                false => format!(
                    "skill `{old}` cannot be renamed while skill engram {linker} links into assets/skills/{old}/: the rename would move the files it links; change that link first"
                ),
                true => format!(
                    "skill `{old}` cannot be renamed while another skill engram links into assets/skills/{old}/: the rename would move the files it links"
                ),
            }));
        }
        // A rename moves one folder, so a skill whose files lie in folders
        // that differ only in letter case cannot be renamed until one is
        // kept.
        if let Some((old, _)) = &renamed
            && rules == SkillRules::Write
            && let Some(clash) = self.clashes.get(old.as_str())
        {
            return Err(EngineError::Conflict(format!(
                "skill `{old}` has its files in folders that differ only in letter case ({clash}); keep one of them before the rename"
            )));
        }
        let mut prepared = PreparedSkillWrite::untouched(text);
        if rules == SkillRules::Restore {
            // Every refusal ran; the text lands as the room holds it.
            prepared.unmoved_rename = renamed
                .map(|(old, _)| old)
                .filter(|old| is_valid_skill_name(old));
            return Ok(prepared);
        }
        if let Some((old, new)) = &renamed {
            // The folder a rename moves the files into is named after the
            // skill, so a name that is not a skill name has no folder.
            if !is_valid_skill_name(new) {
                return Err(invalid_skill_name(new));
            }
            // Files under the new name are refused only when they would mix
            // with the skill's own. A folder this engram links into holds its
            // own files: a room save renamed the skill and left them there.
            // A skill that holds no files under its name takes the folder
            // over, as a new skill of that name would.
            let own_folder = before
                .as_ref()
                .is_some_and(|b| links_into_skill_folder(&b.body, &self.rel, new));
            let takes_over = own_folder || !self.held.contains_key(old.as_str());
            if let Some((files, bytes)) = self.held.get(new.as_str()) {
                if !takes_over {
                    return Err(EngineError::Conflict(format!(
                        "assets/skills/{new}/ already holds files that no skill engram owns; delete them or pick another name"
                    )));
                }
                // The skill's own files join the folder it takes back, so
                // the two together meet the skill limits.
                let (own_files, own_bytes) =
                    self.held.get(old.as_str()).copied().unwrap_or_default();
                let (files, bytes) = (files + own_files, bytes + own_bytes);
                if let Some(reason) = over_skill_limits(files, bytes) {
                    return Err(EngineError::Invalid(format!(
                        "skill `{new}` would hold {files} files and {bytes} bytes: {reason}"
                    )));
                }
            }
            // An old name that is not a skill name has no folder of its own
            // (`Foo` would read the folder of skill `foo`), so its links stay
            // and its rename moves no file.
            if is_valid_skill_name(old)
                && let Some(parts) =
                    crystalline_core::frontmatter::split_frontmatter(&prepared.text)
            {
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
        if let Some(before) = before {
            note_retyped_skill(receipt, before);
        }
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
        receipt["skill_notice"] = json!(unmoved_rename_notice(old));
    }
}

/// Put a `skill_notice` on the receipt of a write that replaced the skill
/// engram `before` with a text that is no skill: its folder has no owner
/// now, and the files stay. Nothing when `before` is no skill with a valid
/// name (such a name has no folder of its own).
pub(crate) fn note_retyped_skill(receipt: &mut Value, before: &str) {
    if let Some(name) = SkillEngram::from_source("", before)
        .and_then(|b| present(b.name.as_ref()).map(str::to_string))
        .filter(|name| is_valid_skill_name(name))
    {
        receipt["skill_notice"] = json!(format!(
            "this engram is no skill any more: the files under {} stay where they are and no longer belong to it",
            skill_asset_dir(&name)
        ));
    }
}

/// Where the skill name `name` is held in `names` (name -> where it lives),
/// in any letter case, as verify's `K006` reads a name.
fn name_holder<'a>(names: &'a BTreeMap<String, String>, name: &str) -> Option<&'a String> {
    names
        .iter()
        .find(|(held, _)| held.eq_ignore_ascii_case(name))
        .map(|(_, at)| at)
}

/// The K006 note for a skill engram an import lands at `path` with `text`,
/// when another skill of the domain already has its name; `names` (name ->
/// where it lives, as [`Engine::skill_names_besides`] gives it) then claims
/// the name for the rest of the batch. `None` for a text that is not a
/// named skill engram, or one whose name is free. An overwrite at a path
/// lets go of the name that path held before.
pub(crate) fn note_imported_skill(
    names: &mut BTreeMap<String, String>,
    path: &str,
    text: &str,
) -> Option<String> {
    names.retain(|_, at| at != path);
    let skill = SkillEngram::from_source(path, text)?;
    let name = present(skill.name.as_ref())?;
    match name_holder(names, name) {
        Some(at) => {
            let at = if at.ends_with(".md") {
                format!("`{at}`")
            } else {
                at.clone()
            };
            Some(format!(
                "skill name `{name}` is already used by {at} in this domain: a domain serves each skill name once; rename one of the two skills"
            ))
        }
        None => {
            names.insert(name.to_string(), path.to_string());
            None
        }
    }
}

/// What a rename that left the skill's files under `assets/skills/<old>/`
/// tells the writer: how to move them.
pub(crate) fn unmoved_rename_notice(old: &str) -> String {
    format!(
        "the files of this skill stay under assets/skills/{old}/; to move them, set name back to `{old}` with edit_engram set_frontmatter, then set the new name the same way"
    )
}

/// The files of the skill engram `name` among `rows` (the attachments its
/// view lists), as `(path, path inside the skill, size)`, or why they cannot
/// be served: folders that differ only in letter case, or more than
/// [`over_skill_limits`] allows by the sizes the rows record. Reads no file,
/// so a caller that must not read skill bytes (the new-skill notice) checks
/// a skill engram exactly as serving checks it before its first read.
pub(super) fn engram_skill_files<'a>(
    name: &str,
    rows: &'a [crystalline_index::AttachmentRow],
) -> std::result::Result<Vec<(&'a str, &'a str, u64)>, String> {
    // One spelling of the folder is the skill's: on a disk that tells
    // letter case apart `foo/` and `Foo/` are two folders.
    let folder = skill_folder_spelling(name, rows.iter().map(|row| row.path.as_str()));
    if let Some(clash) = folder.clash_text() {
        return Err(format!(
            "has its files in folders that differ only in letter case ({clash}); keep one of them"
        ));
    }
    let own: Vec<(&str, &str, u64)> = rows
        .iter()
        .filter(|row| folder.holds(&row.path))
        .filter_map(|row| {
            file_in_skill(&row.path, name).map(|rel| (row.path.as_str(), rel, row.size))
        })
        .collect();
    // Counted as an upload into the folder counts them: the files alone,
    // the generated SKILL.md not among them.
    let listed: u64 = own.iter().map(|(_, _, size)| size).sum();
    if let Some(reason) = over_skill_limits(own.len(), listed) {
        return Err(reason);
    }
    Ok(own)
}

/// Whether serving could read every file of a skill engram (`own`, from
/// [`engram_skill_files`]), without reading a byte: each file is opened and
/// its size taken ([`DomainView::attachment_probe`]), and the sizes on disk
/// are held to [`over_skill_limits`] as serving holds the bytes it read. A
/// file that cannot be opened, or one that grew past the limits since the
/// index took its row, is refused with the reason serving gives. Only an
/// error that shows while the bytes are read, after an open that worked,
/// is found out by a read alone. The domain's source is resolved once for
/// all the files, not once per file.
pub(super) async fn probe_engram_skill_files(
    view: &DomainView<'_>,
    own: &[(&str, &str, u64)],
) -> std::result::Result<(), String> {
    let mut total: u64 = 0;
    let mut resolved = None;
    for (path, _, _) in own {
        total += view
            .attachment_probe(path, &mut resolved)
            .await
            .map_err(|e| format!("has a file {path} that cannot be read ({e})"))?;
        if let Some(reason) = over_skill_limits(own.len(), total) {
            return Err(reason);
        }
    }
    Ok(())
}

/// What a skill engram's served files carry ([`Engine::engram_skills`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SkillFileBytes {
    /// Each file's bytes, read from the store: what `skills/get` and the
    /// `skills` tool hand out.
    Read,
    /// No bytes, only each file's digest as its attachment row records it
    /// (the generated `SKILL.md` keeps its text): enough for the skill
    /// list's fingerprint, which goes by the URIs and the digests. It reads
    /// no file, but opens each one and takes its size, so a skill serving
    /// leaves out because a file cannot be opened or is over the limits is
    /// left out here too. A row's digest moves with every change of the
    /// file the index takes in.
    DigestsOnly,
}

/// The guard of a domain's skill name lock ([`Engine::skill_name_guard`]).
pub(crate) type SkillNameGuard = tokio::sync::OwnedMutexGuard<()>;

impl Engine {
    /// The domain's skill name lock, held across the check and the write of
    /// every skill write that can take a name or grow a skill folder: the
    /// create, the edit and the save of a skill engram (a rename moves the
    /// folder under it too), a restore by the verb, a cross-domain move of a
    /// skill engram (the destination's lock), an upload into
    /// `assets/skills/` and the delete cascade of a skill's files. Two writers then cannot both find a name free, and
    /// two uploads cannot both find a skill under its limits. One lock per
    /// domain name, short: it is let go before the skill list is announced.
    ///
    /// **Lock order: this lock, then a room's session state, then a file's
    /// write lock or a draft's lock, then the store.** A write that lands
    /// live composes into a room while it holds this lock, so nothing that
    /// runs under a room's state takes it: a room's save meets only the
    /// room rules, and a room's restore checks the skill rules without it
    /// (a race there is a skill name that verify's K006 reports). A write
    /// that lands live in a room checks under this lock, but its text lands
    /// later, through the room's save, which does not take it; a clash in
    /// that window is reported by K006. The lock is
    /// not reentrant, so nothing that holds it writes a skill file as
    /// [`FileOf::One`]: the folder a rename moves goes as
    /// [`FileOf::WholeSkill`], which takes no lock.
    pub(crate) async fn skill_name_guard(&self, domain: &str) -> SkillNameGuard {
        // A key no file path takes, in the map of the per-file write locks,
        // so an unused entry is pruned like theirs.
        let lock = self
            .write_locks
            .lock()
            .unwrap()
            .get(&format!("\0skill names\0{domain}"));
        lock.lock_owned().await
    }

    /// Every skill engram this view shows in the domain, with its parsed
    /// text: the base rows of type `skill` seen through the view (the
    /// author's own drafts in, other authors' out), each read as this view
    /// reads it. The one enumerator of a domain's skill engrams.
    pub(crate) async fn skill_engrams_in(
        &self,
        view: &DomainView<'_>,
    ) -> Result<Vec<(EngramDescriptor, SkillEngram)>> {
        Ok(self
            .skill_typed_texts_in(view)
            .await?
            .into_iter()
            .filter_map(|(desc, text)| {
                SkillEngram::from_source(&desc.path, &text).map(|skill| (desc, skill))
            })
            .collect())
    }

    /// The skill engrams this view serves, sorted by name: each one
    /// [`SkillEngram::is_servable`] today, only the names `only` lists when
    /// it is given, and only the ones `keep` (the decision filter) keeps,
    /// all checked before any file is read. Two engrams with one name that
    /// pass those checks serve the one at the smaller path, with a warning
    /// naming both. Each skill is served as [`served_from_engram`] builds
    /// it: the generated `SKILL.md` with its engram links turned into
    /// `crystalline://` addresses (a link that does not resolve here stays
    /// as written), then the files under its folder, each with the digest
    /// its attachment row records. A skill over [`over_skill_limits`], or
    /// one whose files cannot be read, is left out with a warning; its
    /// files are those of its name, so another engram of that name would
    /// fail the same way and is not read. A listing that fails serves
    /// none, with a warning: this is a read for a skill list, never a
    /// refusal.
    ///
    /// The view decides the version: in review mode the author is served
    /// her own drafts (text and files), everybody else the team's. `bytes`
    /// decides whether the files are read ([`SkillFileBytes`]).
    pub(crate) async fn engram_skills(
        &self,
        view: &DomainView<'_>,
        only: Option<&[String]>,
        keep: &(dyn Fn(&ServedSkill) -> bool + Sync),
        bytes: SkillFileBytes,
    ) -> Vec<ServedSkill> {
        let domain = view.domain().to_string();
        let found = match self.skill_engrams_in(view).await {
            Ok(found) => found,
            Err(e) => {
                tracing::warn!(domain, "reading the domain's skill engrams failed: {e}");
                return Vec::new();
            }
        };
        let today = crystalline_core::time::today_utc();
        let mut candidates: BTreeMap<String, Vec<(EngramDescriptor, SkillEngram)>> =
            BTreeMap::new();
        for (desc, skill) in found {
            if !skill.is_servable(today) {
                tracing::debug!(
                    domain,
                    path = desc.path.as_str(),
                    "a skill engram that is unfinished, retired or past its valid_to is not served"
                );
                continue;
            }
            let name = skill.name.clone().unwrap_or_default();
            if only.is_some_and(|only| !only.contains(&name)) {
                tracing::debug!(
                    domain,
                    name,
                    "a skill engram the decision does not pick is not read"
                );
                continue;
            }
            // The decision reads the frontmatter alone (the name and the
            // optional flag), so a probe without files answers it.
            let probe = served_from_engram(
                &domain,
                &skill,
                skill.skill_md(&domain, &LinkAddresses::new()),
                Vec::new(),
            );
            if !keep(&probe) {
                continue;
            }
            candidates.entry(name).or_default().push((desc, skill));
        }
        if candidates.is_empty() {
            return Vec::new();
        }
        let rows = match view.attachments().await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(
                    domain,
                    "listing the domain's files for its skill engrams failed: {e}"
                );
                return Vec::new();
            }
        };
        let mut served = Vec::with_capacity(candidates.len());
        for (name, mut found) in candidates {
            found.sort_by(|a, b| a.0.path.cmp(&b.0.path));
            let (desc, skill) = &found[0];
            if found.len() > 1 {
                let others: Vec<&str> = found[1..].iter().map(|(d, _)| d.path.as_str()).collect();
                crate::warn_once::warn_once(&format!(
                    "domain `{domain}`: skill engrams {} and {} share the name `{name}`, so only {} is served",
                    desc.path,
                    others.join(", "),
                    desc.path
                ));
            }
            match self
                .engram_skill(view, desc, skill, &name, &rows, bytes)
                .await
            {
                Ok(skill) => served.push(skill),
                Err(reason) => crate::warn_once::warn_once(&format!(
                    "domain `{domain}`: skill engram {} (`{name}`) is not served: it {reason}",
                    desc.path
                )),
            }
        }
        served
    }

    /// One servable skill engram as it goes over the wire, or why it is not
    /// served. `rows` are the attachments this view lists. With
    /// [`SkillFileBytes::DigestsOnly`] no file is read: each is opened and
    /// its size taken ([`DomainView::attachment_probe`]), so a file serving
    /// cannot open, or one that grew past the limits, leaves the skill out
    /// here as it does there, and each carries the digest its row records.
    /// Only an error that shows while the bytes are read, after an open
    /// that worked, is found out by a read alone.
    async fn engram_skill(
        &self,
        view: &DomainView<'_>,
        desc: &EngramDescriptor,
        skill: &SkillEngram,
        name: &str,
        rows: &[crystalline_index::AttachmentRow],
        bytes: SkillFileBytes,
    ) -> std::result::Result<ServedSkill, String> {
        let domain = view.domain();
        let own = engram_skill_files(name, rows)?;
        let count = own.len();
        let mut files = Vec::with_capacity(count);
        let mut total: u64 = 0;
        if bytes == SkillFileBytes::DigestsOnly {
            probe_engram_skill_files(view, &own).await?;
        }
        for (path, rel, _) in own {
            if bytes == SkillFileBytes::DigestsOnly {
                let sha = rows
                    .iter()
                    .find(|row| row.path == path)
                    .map(|row| format!("sha256:{}", row.sha256));
                files.push(SkillFile {
                    path: rel.to_string(),
                    bytes: Vec::new(),
                    sha256: sha,
                });
                continue;
            }
            // The row that comes with the bytes describes those bytes, so the
            // digest is the one of what is served.
            let (bytes, row) = view
                .attachment_bytes(path)
                .await
                .map_err(|e| format!("has a file {path} that cannot be read ({e})"))?;
            total += bytes.len() as u64;
            // Read again: a file can grow between the listing and the read.
            if let Some(reason) = over_skill_limits(count, total) {
                return Err(reason);
            }
            files.push(SkillFile {
                path: rel.to_string(),
                bytes,
                sha256: Some(format!("sha256:{}", row.sha256)),
            });
        }
        let addresses = self.link_addresses(view, &skill.body, &desc.path).await;
        let skill_md = skill.skill_md(domain, &addresses);
        Ok(served_from_engram(domain, skill, skill_md, files))
    }

    /// The `crystalline://` address of every engram link in `body` (of the
    /// engram at `engram_path`) that resolves in this view. A target spelled
    /// as a `.md` path is found by that path, exactly, as a read binds it;
    /// any other by permalink or title. One that does not resolve is left
    /// out, so it is served as written.
    async fn link_addresses(
        &self,
        view: &DomainView<'_>,
        body: &str,
        engram_path: &str,
    ) -> LinkAddresses {
        let domain = view.domain();
        let mut addresses = LinkAddresses::new();
        for target in engram_link_targets(body, engram_path) {
            let permalink = if target.ends_with(".md") {
                let base = self
                    .reader()
                    .list_engrams(domain, Some(&target), None)
                    .await
                    .unwrap_or_default();
                match view.list_over(base).await {
                    Ok(rows) => rows
                        .into_iter()
                        .find(|row| row.path == target)
                        .map(|row| row.permalink),
                    Err(_) => None,
                }
            } else {
                view.resolve(&target)
                    .await
                    .ok()
                    .map(|(desc, _)| desc.permalink)
            };
            if let Some(permalink) = permalink {
                addresses.insert(target, format!("crystalline://{domain}/{permalink}"));
            }
        }
        addresses
    }

    /// Every engram this view shows whose index row says `type: skill`, with
    /// its text as this view reads it, whether or not that text still reads
    /// as a skill engram.
    async fn skill_typed_texts_in(
        &self,
        view: &DomainView<'_>,
    ) -> Result<Vec<(EngramDescriptor, String)>> {
        let domain = view.domain();
        let source = self.content_source(domain)?;
        let base = self
            .reader()
            .list_engrams(domain, None, Some(SKILL_TYPE))
            .await?;
        let mut texts = Vec::new();
        for desc in view.list_over(base).await? {
            if desc.engram_type.trim() != SKILL_TYPE {
                continue;
            }
            if let Some(text) = view.text_at(&source, &desc).await? {
                texts.push((desc, text));
            }
        }
        Ok(texts)
    }

    /// The skill folders the skill-typed engrams this view shows link into,
    /// except the engram at `except_path`: folder name -> where the first
    /// such engram lives. Read from each body as written, so an engram whose
    /// name is missing or not valid, or a text that does not read as a skill
    /// any more, still keeps the folder it links.
    pub(crate) async fn skill_folder_linkers(
        &self,
        view: &DomainView<'_>,
        except_path: &str,
    ) -> Result<BTreeMap<String, String>> {
        let mut linked = BTreeMap::new();
        for (desc, text) in self.skill_typed_texts_in(view).await? {
            if desc.path == except_path {
                continue;
            }
            let body = parse_engram(&text).map_or(text, |engram| engram.body);
            for name in linked_skill_folders(&body, &desc.path) {
                linked.entry(name).or_insert_with(|| desc.path.clone());
            }
        }
        Ok(linked)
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
        .await;
        for (name, at) in joined_folders(view.domain(), folders)? {
            names.entry(name).or_insert(at);
        }
        Ok(names)
    }

    /// The skill names `domain` holds as everybody reads it (its skill
    /// engrams and its folder skills), for an import to note a clash
    /// against. Empty when they cannot be read: the import only notes.
    pub(crate) async fn import_skill_names(&self, domain: &str) -> BTreeMap<String, String> {
        let scope = Scope::Unrestricted;
        let names = async {
            let hidden = self.hidden_for(&scope).await?;
            let view = DomainView::for_read(self, domain, &hidden, &scope)?;
            self.skill_names_besides(&view, "", &scope).await
        };
        match names.await {
            Ok(names) => names,
            Err(e) => {
                tracing::warn!(domain, "reading the skill names for an import failed: {e}");
                BTreeMap::new()
            }
        }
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
            joined: view.joined().is_some(),
            ..SkillWriteFacts::default()
        };
        if rules == SkillRules::Room {
            return Ok(facts);
        }
        facts.names = self.skill_names_besides(view, rel, scope).await?;
        let rows = view.attachments().await?;
        let names: BTreeSet<String> = rows
            .iter()
            .filter_map(|row| skill_name_of_asset(&row.path))
            .collect();
        // A skill holds the files of the folder serving reads (every
        // spelling in a clash), counted as the upload limit counts them.
        for name in names {
            let folder = skill_folder_spelling(&name, rows.iter().map(|row| row.path.as_str()));
            for row in rows.iter().filter(|row| {
                skill_name_of_asset(&row.path).as_deref() == Some(name.as_str())
                    && folder.counts(&row.path)
            }) {
                let held = facts.held.entry(name.clone()).or_default();
                held.0 += 1;
                held.1 += row.size;
            }
            if let Some(clash) = folder.clash_text() {
                facts.clashes.insert(name, clash);
            }
        }
        facts.linked = self.skill_folder_linkers(view, rel).await?;
        Ok(facts)
    }

    /// The folder the MANIFEST's `## Provisioning` section declares that
    /// `rel` lies in, domain-relative. File domains only: a virtual domain
    /// provisions nothing from its own tree.
    pub(super) fn provisioned_folder_of(&self, domain: &str, rel: &str) -> Option<String> {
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
        // The cost: every upload into a skill folder lists all of the
        // domain's attachments (one indexed query, metadata only; in review
        // mode the actor's own draft files are hashed as well), so `skill
        // adopt` of a 512-file skill lists them 512 times. The store has no
        // listing by prefix, and one would have to read `assets/skills/` in
        // any letter case as the index does; accepted for 0.38.0.
        let rows = view.attachments().await?;
        // The files of the folder `path` lies in count, as serving and
        // verify's K005 count: the skill's own spelling of the folder (or
        // every spelling in a clash), and for a write into another
        // spelling, that spelling alone.
        let folder = skill_folder_spelling(
            &name,
            rows.iter().map(|row| row.path.as_str()).chain([path]),
        );
        let own = |row_path: &str| {
            if folder.counts(path) {
                folder.counts(row_path)
            } else {
                same_spelling(row_path, path)
            }
        };
        for row in rows {
            if skill_name_of_asset(&row.path).as_ref() != Some(&name) || !own(&row.path) {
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
    ///
    /// The skill is looked up by its name in the index (a filter-only search
    /// on the `name` key, this view's own drafts folded in), so an upload
    /// reads one engram, not every skill engram of the domain. `$contains`
    /// on a key with one value matches that value exactly, as `$eq` does,
    /// and reads the indexed side table: skills whose names only contain
    /// the name (`test-1` for `test`) are no hits, so the page of ten holds
    /// only engrams of exactly this name.
    pub(crate) async fn skill_file_hint(
        &self,
        view: &DomainView<'_>,
        path: &str,
    ) -> Option<String> {
        let name = skill_name_of_asset(path)?;
        let query = crystalline_index::SearchQuery {
            domains: Some(vec![view.domain().to_string()]),
            engram_type: Some(SKILL_TYPE.to_string()),
            metadata_filters: crystalline_index::parse_metadata_filters(
                &json!({ "name": { "$contains": name } }),
            )
            .ok()?,
            actor: view.actor().map(str::to_string),
            limit: 10,
            page: 1,
            ..crystalline_index::SearchQuery::default()
        };
        let hits = self.reader().search(&query).await.ok()?.items;
        for hit in hits {
            let Ok((desc, source)) = view.resolve(&hit.permalink).await else {
                continue;
            };
            let Ok(Some(text)) = view.text_at(&source, &desc).await else {
                continue;
            };
            let Some(skill) = SkillEngram::from_source(&desc.path, &text) else {
                continue;
            };
            if present(skill.name.as_ref()) != Some(name.as_str()) {
                continue;
            }
            let version = present(skill.version.as_ref()).unwrap_or("not set");
            return Some(format!(
                "a file of skill `{name}` changed: raise its version (now {version}) with edit_engram on `{}`",
                desc.permalink
            ));
        }
        None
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
        let mut facts = self
            .skill_write_facts(view, rel, scope, SkillRules::Write)
            .await?;
        facts.keys_in = SkillKeysIn::Metadata;
        facts.prepare(before, text, SkillRules::Write)
    }
}

/// The skill folder an asset path lies in, spelled as the path spells it
/// (`assets/skills/Foo/` for `assets/skills/Foo/run.sh`); the whole path for
/// one outside a skill folder.
fn spelling_of(path: &str) -> &str {
    match crystalline_core::skill_engram::skill_file_of_asset(path) {
        Some((_, below)) => &path[..path.len() - below.len()],
        None => path,
    }
}

/// Whether two asset paths lie in one spelling of one skill folder.
fn same_spelling(a: &str, b: &str) -> bool {
    spelling_of(a) == spelling_of(b)
}

/// The folder skills a blocking read of `domain`'s skills roots found, or
/// an error when that read did not finish (it panicked): a name check that
/// silently saw no folder skill would let a taken name through.
fn joined_folders<T>(
    domain: &str,
    joined: std::result::Result<T, tokio::task::JoinError>,
) -> Result<T> {
    joined.map_err(|e| {
        EngineError::Internal(format!(
            "reading the folder skills of domain `{domain}` failed: {e}"
        ))
    })
}

/// The path of the attachment `path` inside the folder of the skill `name`
/// (`run.sh` for `assets/skills/<name>/run.sh`), in any letter case of the
/// `assets` and `skills` segments and the name, as [`skill_file_of_asset`]
/// reads them; `None` for a path outside that folder.
fn file_in_skill<'a>(path: &'a str, name: &str) -> Option<&'a str> {
    skill_file_of_asset(path)
        .filter(|(owner, _)| owner.eq_ignore_ascii_case(name))
        .map(|(_, rest)| rest)
}

/// What happened to a skill's files after its engram was renamed or
/// deleted: best effort, since the engram's own change has already landed.
#[derive(Debug, Default)]
pub(crate) struct SkillFiles {
    /// Each file moved, from its old path to its new one.
    pub moved: Vec<(String, String)>,
    /// Each file deleted.
    pub deleted: Vec<String>,
    /// Each file that could not be moved or deleted, with why: it stays
    /// where it was.
    pub left: Vec<(String, String)>,
}

impl SkillFiles {
    /// Put `skill_files_moved`, `skill_files_deleted` and `skill_files_left`
    /// on `receipt`, each only when it holds something.
    fn note(&self, receipt: &mut Value) {
        if !self.moved.is_empty() {
            receipt["skill_files_moved"] = json!(
                self.moved
                    .iter()
                    .map(|(from, to)| json!({ "from": from, "to": to }))
                    .collect::<Vec<_>>()
            );
        }
        if !self.deleted.is_empty() {
            receipt["skill_files_deleted"] = json!(
                self.deleted
                    .iter()
                    .map(|path| json!({ "path": path }))
                    .collect::<Vec<_>>()
            );
        }
        if !self.left.is_empty() {
            receipt["skill_files_left"] = json!(
                self.left
                    .iter()
                    .map(|(path, error)| json!({ "path": path, "error": error }))
                    .collect::<Vec<_>>()
            );
        }
    }
}

impl Engine {
    /// Move every file `view` shows under `assets/skills/<old>/` to the same
    /// place under `assets/skills/<new>/`: each is written at the new path
    /// (never over a file that is there with other bytes) and only then
    /// deleted at the old one. Through the view, so in review mode both the
    /// copy and the deletion are the author's drafts and the folder on disk
    /// stays as it was. A file that fails stays where it was and is named in
    /// `left`. The skill limits are not checked: the folder moves whole. No
    /// file tells the skill list subscribers; the caller does that once.
    pub(crate) async fn move_skill_folder(
        &self,
        view: &DomainView<'_>,
        old: &str,
        new: &str,
        label: Option<String>,
    ) -> Result<SkillFiles> {
        if !is_valid_skill_name(new) {
            return Err(EngineError::Invalid(format!(
                "skill name `{new}` is not valid, so its files have no folder to move to"
            )));
        }
        // `Foo` would read the folder of skill `foo`, which is not its own.
        if !is_valid_skill_name(old) {
            return Err(EngineError::Invalid(format!(
                "skill name `{old}` is not valid, so it has no folder to move"
            )));
        }
        let to_dir = skill_asset_dir(new);
        let mut files = SkillFiles::default();
        let rows = view.attachments().await?;
        // The spelling of the folder serving reads; a clash moves nothing.
        let folder = skill_folder_spelling(old, rows.iter().map(|row| row.path.as_str()));
        if let Some(clash) = folder.clash_text() {
            return Err(EngineError::Conflict(format!(
                "skill `{old}` has its files in folders that differ only in letter case ({clash}); keep one of them"
            )));
        }
        for row in rows {
            if !folder.holds(&row.path) {
                continue;
            }
            let Some(rest) = file_in_skill(&row.path, old) else {
                continue;
            };
            let to = format!("{to_dir}{rest}");
            let bytes = match view.attachment_bytes(&row.path).await {
                Ok((bytes, _)) => bytes,
                Err(e) => {
                    files.left.push((row.path, e.to_string()));
                    continue;
                }
            };
            if let Err(e) = self
                .attachment_write_in_as(view, &to, bytes, true, label.clone(), FileOf::WholeSkill)
                .await
            {
                files.left.push((row.path, e.to_string()));
                continue;
            }
            match self
                .attachment_delete_in_as(view, &row.path, label.clone(), FileOf::WholeSkill)
                .await
            {
                Ok(_) => files.moved.push((row.path, to)),
                Err(e) => files.left.push((row.path, e.to_string())),
            }
        }
        Ok(files)
    }

    /// Who else keeps the folder of the skill `name` in `view`, besides the
    /// engram at `except_path`: another skill of the name, in any letter
    /// case ([`Engine::skill_names_besides`]), or a skill engram that links
    /// into the folder ([`Engine::skill_folder_linkers`]). Named as a
    /// receipt names it: an engram's path in backticks, a folder skill in
    /// words. `None` when nobody does.
    pub(crate) async fn skill_folder_keeper(
        &self,
        view: &DomainView<'_>,
        except_path: &str,
        name: &str,
        scope: &Scope,
    ) -> Result<Option<String>> {
        let named = self
            .skill_names_besides(view, except_path, scope)
            .await?
            .into_iter()
            .find(|(other, _)| other.eq_ignore_ascii_case(name))
            .map(|(_, at)| at);
        let keeper = match named {
            Some(at) => Some(at),
            None => self
                .skill_folder_linkers(view, except_path)
                .await?
                .into_iter()
                .find(|(folder, _)| folder.eq_ignore_ascii_case(name))
                .map(|(_, at)| at),
        };
        Ok(keeper.map(|at| {
            if at.ends_with(".md") {
                format!("skill engram `{at}`")
            } else {
                at
            }
        }))
    }

    /// After the delete of a skill engram whose text was `deleted_text` at
    /// `deleted_path`: delete every file `view` shows under its
    /// `assets/skills/<name>/`, unless another skill `view` shows still keeps
    /// the folder ([`Engine::skill_folder_keeper`]). `None` when the text is
    /// not a named skill, its name is not a valid skill name (so no folder is
    /// its own) or the folder is still kept. Call it under the domain's skill
    /// name lock, as [`Engine::finish_skill_delete`] does. In review mode each
    /// deletion is a tombstone in the author's draft. No file tells the
    /// skill list subscribers; the caller does that once.
    pub(crate) async fn cascade_skill_files(
        &self,
        view: &DomainView<'_>,
        deleted_text: &str,
        deleted_path: &str,
        label: Option<String>,
        scope: &Scope,
    ) -> Result<Option<(String, SkillFiles)>> {
        let Some(skill) = SkillEngram::from_source(deleted_path, deleted_text) else {
            return Ok(None);
        };
        let Some(name) = present(skill.name.as_ref()).map(str::to_string) else {
            return Ok(None);
        };
        // A name that is not a skill name owns no folder: `Foo` would read
        // the folder of skill `foo`.
        if !is_valid_skill_name(&name) {
            return Ok(None);
        }
        if self
            .skill_folder_keeper(view, deleted_path, &name, scope)
            .await?
            .is_some()
        {
            return Ok(None);
        }
        self.take_skill_check_hold().await;
        let mut files = SkillFiles::default();
        let rows = view.attachments().await?;
        // The spelling of the folder serving reads; on a clash every
        // spelling is left for a person to sort out.
        let folder = skill_folder_spelling(&name, rows.iter().map(|row| row.path.as_str()));
        for row in rows {
            if file_in_skill(&row.path, &name).is_none() {
                continue;
            }
            if let Some(clash) = folder.clash_text() {
                files.left.push((
                    row.path,
                    format!(
                        "the skill's files are in folders that differ only in letter case ({clash})"
                    ),
                ));
                continue;
            }
            if !folder.holds(&row.path) {
                // Another spelling of the folder is not the skill's: it is
                // left, and named, for a person to sort out.
                let exact = folder.folder().unwrap_or_default().to_string();
                let other = spelling_of(&row.path).to_string();
                files.left.push((
                    row.path,
                    format!(
                        "it lies in `{other}`, which differs from the skill's folder `{exact}` only in letter case"
                    ),
                ));
                continue;
            }
            match self
                .attachment_delete_in_as(view, &row.path, label.clone(), FileOf::WholeSkill)
                .await
            {
                Ok(_) => files.deleted.push(row.path),
                Err(e) => files.left.push((row.path, e.to_string())),
            }
        }
        Ok(Some((name, files)))
    }

    /// The tail of a landed write at `rel`. One that renamed the skill moves
    /// its files to the new name's folder and says so on `receipt` (a room
    /// save never renames). The files stay while another skill engram in
    /// `view` still has the old name, since the folder is then that one's.
    /// Then the skill list subscribers are told
    /// ([`Engine::announce_skills_changed`]) when the write `touched` a skill
    /// (its text before or after is `type: skill`) or renamed one. Best
    /// effort: the write has landed, so a failure is named on the receipt,
    /// never returned. Call it with no file, draft or store lock held: the
    /// announcement reads every skill. `name_guard`, the domain's skill name
    /// lock the write held, is held across the folder move and let go
    /// before the announcement.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn finish_skill_write(
        &self,
        view: &DomainView<'_>,
        rel: &str,
        prepared: Option<&PreparedSkillWrite>,
        touched: bool,
        receipt: &mut Value,
        label: Option<String>,
        name_guard: Option<SkillNameGuard>,
    ) {
        let rename = prepared.and_then(|p| p.rename.as_ref());
        if let Some((old, new)) = rename {
            self.move_renamed_skill_files(view, rel, old, new, receipt, label)
                .await;
        }
        drop(name_guard);
        // A rename changed the list's names, whether or not a file moved.
        if touched || rename.is_some() {
            boxed(|| self.announce_skills_changed()).await;
        }
    }

    /// The rename half of [`Engine::finish_skill_write`].
    async fn move_renamed_skill_files(
        &self,
        view: &DomainView<'_>,
        rel: &str,
        old: &str,
        new: &str,
        receipt: &mut Value,
        label: Option<String>,
    ) {
        // A name that is not a skill name owns no folder: `Foo` would read
        // the folder of skill `foo`, so nothing moves.
        if !is_valid_skill_name(old) {
            receipt["skill_notice"] = json!(format!(
                "no file moved: `{old}` is not a valid skill name, so no folder under assets/skills/ was this skill's"
            ));
            return;
        }
        let keeper = match self.skill_engrams_in(view).await {
            Ok(skills) => skills
                .into_iter()
                .find(|(desc, skill)| {
                    desc.path != rel
                        && present(skill.name.as_ref())
                            .is_some_and(|name| name.eq_ignore_ascii_case(old))
                })
                .map(|(desc, _)| desc.path),
            Err(e) => {
                SkillFiles {
                    left: vec![(skill_asset_dir(old), e.to_string())],
                    ..SkillFiles::default()
                }
                .note(receipt);
                return;
            }
        };
        if let Some(keeper) = keeper {
            receipt["skill_notice"] = json!(format!(
                "the files under assets/skills/{old}/ stay: skill engram `{keeper}` still has the name `{old}`"
            ));
            return;
        }
        match self.move_skill_folder(view, old, new, label).await {
            Ok(files) => files.note(receipt),
            Err(e) => SkillFiles {
                left: vec![(skill_asset_dir(old), e.to_string())],
                ..SkillFiles::default()
            }
            .note(receipt),
        }
    }

    /// The tail of a landed delete of `desc`, whose stored text was
    /// `deleted_text`: [`Engine::cascade_skill_files`], said on `receipt`.
    /// Nothing for an engram the index does not call a skill. Best effort,
    /// like [`Engine::finish_skill_write`], and called the same way: with no
    /// lock held, since it takes the domain's skill name lock around the
    /// cascade and lets it go before the announcement.
    pub(crate) async fn finish_skill_delete(
        &self,
        view: &DomainView<'_>,
        desc: &EngramDescriptor,
        deleted_text: Option<&str>,
        receipt: &mut Value,
        label: Option<String>,
        scope: &Scope,
    ) {
        let Some(text) = deleted_text else {
            return;
        };
        if !is_skill_text(text) {
            return;
        }
        // The cascade decides who owns the folder and then deletes, so it
        // holds the domain's skill name lock across both: a new skill of the
        // name, or an upload into its folder, waits until it is done. No
        // file or draft lock is held here (lock order: this lock first).
        let name_guard = self.skill_name_guard(view.domain()).await;
        let cascaded = self
            .cascade_skill_files(view, text, &desc.path, label, scope)
            .await;
        drop(name_guard);
        match cascaded {
            Ok(Some((name, files))) => {
                files.note(receipt);
                if !files.deleted.is_empty() {
                    receipt["skill_notice"] = json!(format!(
                        "deleted the files of skill `{name}` under {}",
                        skill_asset_dir(&name)
                    ));
                }
            }
            Ok(None) => {}
            Err(e) => {
                let dir = SkillEngram::from_source(&desc.path, text)
                    .and_then(|skill| present(skill.name.as_ref()).map(skill_asset_dir))
                    .unwrap_or_else(|| desc.path.clone());
                SkillFiles {
                    left: vec![(dir, e.to_string())],
                    ..SkillFiles::default()
                }
                .note(receipt)
            }
        }
        // The skill list lost an entry, whether or not a file went.
        self.announce_skills_changed().await;
    }

    /// Refuse a move of the skill engram `src` to `dest_rel` in `dest_domain`
    /// when it is a skill and the destination is a folder the MANIFEST's
    /// `## Provisioning` section declares (sync would never index it there),
    /// or, `across` domains, when the destination already has a skill of its
    /// name or files under its folder. `text` is the engram's text as the
    /// mover reads it; `dest` the destination's view.
    pub(crate) async fn refuse_skill_move(
        &self,
        text: &str,
        src: &EngramDescriptor,
        dest: &DomainView<'_>,
        dest_rel: &str,
        across: bool,
        scope: &Scope,
    ) -> Result<()> {
        let Some(skill) = SkillEngram::from_source(&src.path, text) else {
            return Ok(());
        };
        if let Some(folder) = self.provisioned_folder_of(dest.domain(), dest_rel) {
            return Err(provisioned_skill_refusal(&folder));
        }
        let Some(name) = present(skill.name.as_ref()) else {
            return Ok(());
        };
        if !across {
            return Ok(());
        }
        let dir = skill_asset_dir(name);
        let named = self
            .skill_names_besides(dest, "", scope)
            .await?
            .keys()
            .any(|other| other.eq_ignore_ascii_case(name));
        if named
            || dest
                .attachments()
                .await?
                .iter()
                .any(|row| file_in_skill(&row.path, name).is_some())
        {
            return Err(EngineError::Conflict(format!(
                "domain `{}` already has skill `{name}` or files under {dir}",
                dest.domain()
            )));
        }
        Ok(())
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

    #[tokio::test]
    async fn a_folder_skill_read_that_panics_is_an_error() {
        let panicked =
            tokio::task::spawn_blocking(|| -> Vec<(String, String)> { panic!("the walk broke") })
                .await;
        let refused = joined_folders("eng", panicked).unwrap_err();
        assert!(matches!(refused, EngineError::Internal(_)), "{refused:?}");
        assert!(refused.to_string().contains("domain `eng`"), "{refused}");
        let fine = tokio::task::spawn_blocking(Vec::<(String, String)>::new).await;
        assert!(joined_folders("eng", fine).unwrap().is_empty());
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
        facts.held.insert("release-c".to_string(), (1, 1));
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
            "the files of this skill stay under assets/skills/one/; to move them, set name back to `one` with edit_engram set_frontmatter, then set the new name the same way"
        );
    }

    #[test]
    fn a_rename_from_a_name_that_is_not_a_skill_name_keeps_its_links() {
        let upper = SKILL
            .replace("name: one", "name: One")
            .replace("assets/skills/one/", "assets/skills/foo/");
        let renamed = upper.replace("name: One", "name: two");
        let prepared = facts()
            .prepare(Some(&upper), renamed.clone(), SkillRules::Write)
            .unwrap();
        assert_eq!(prepared.text, renamed, "no link is rewritten");
        assert_eq!(
            prepared.rename,
            Some(("One".to_string(), "two".to_string()))
        );
        let room = facts()
            .prepare(Some(&upper), renamed, SkillRules::Room)
            .unwrap();
        assert_eq!(room.unmoved_rename, None, "no folder to move");
    }

    #[test]
    fn a_create_with_a_name_that_is_not_a_skill_name_is_refused() {
        let upper = SKILL.replace("name: one", "name: One");
        let refused = facts()
            .prepare(None, upper.clone(), SkillRules::Write)
            .unwrap_err();
        assert_eq!(refused.to_string(), invalid_skill_name("One").to_string());
        // A room never refuses over it.
        assert!(facts().prepare(None, upper, SkillRules::Room).is_ok());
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
        held.held.insert("one".to_string(), (1, 1));
        held.held.insert("two".to_string(), (1, 1));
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

    #[test]
    fn a_rename_takes_over_a_held_folder_when_its_own_files_are_there() {
        let renamed = SKILL.replace("name: one", "name: two");
        // The body links into `one`, so a rename back onto `one` is a
        // return to its own folder, files in `two` or not.
        let back = SKILL.replace("name: one", "name: two");
        let mut stranded = facts();
        stranded.held.insert("one".to_string(), (1, 1));
        stranded.held.insert("two".to_string(), (1, 1));
        stranded
            .prepare(Some(&back), SKILL.to_string(), SkillRules::Write)
            .unwrap();
        // A skill with no files under its name takes an unowned folder over.
        let mut empty = facts();
        empty.held.insert("two".to_string(), (1, 1));
        let prepared = empty
            .prepare(Some(SKILL), renamed, SkillRules::Write)
            .unwrap();
        assert_eq!(
            prepared.rename,
            Some(("one".to_string(), "two".to_string()))
        );
    }
}

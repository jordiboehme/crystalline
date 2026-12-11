//! Skills of the same name from two domains, copied as files.
//!
//! A skill lives in a folder named after it, so two domains that ship the
//! same name would write into one folder. `SkillNames::resolve` settles
//! that once, over the names alone, before anything is projected for a
//! harness: every skill of a clash is copied as `<domain name>-<skill>`, and
//! one whose new name cannot be used is left out. A skill nobody else ships
//! keeps its name. `SkillNames::place` then gives the files their new
//! names.
//!
//! It needs names only, so an apply, a status, the session prefilter and the
//! question which skill engrams to fetch all ask the same function and see
//! the same answer. Only copies are renamed: the source, what is served over
//! MCP and the provisioning keys (`skills/<name>`) keep the author's name.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use crate::address::slugify;
use crate::config::GlobalConfig;
use crate::emit::set_frontmatter_field_after;
use crate::names::NameTable;
use crate::provision::model::{ArtifactFile, DomainArtifacts};
use crate::provision::receipt::{HarnessState, ProvisionReceipt, SourceFile, sha256_hex};
use crate::provision::seen_skills::printable_line;
use crate::skills::SKILL_ASSETS;

/// The most characters a skill name may have (the Agent Skills rule).
const SKILL_NAME_MAX_CHARS: usize = 64;

/// Skill names by domain.
pub(super) type NamesByDomain = BTreeMap<String, BTreeSet<String>>;

/// `name` as a disk that ignores letter case compares it.
pub(super) fn fold(name: &str) -> String {
    name.to_lowercase()
}

/// The skill a key `skills/<name>/<path>` belongs to and the path inside it;
/// `None` for any other key.
pub(super) fn split_skill_key(key: &str) -> Option<(&str, &str)> {
    key.strip_prefix("skills/")?.split_once('/')
}

/// The skill names in `keys` (`skills/<name>/<path>`), by domain.
pub(super) fn names_in_keys(keys: &BTreeMap<String, BTreeSet<String>>) -> NamesByDomain {
    keys.iter()
        .map(|(domain, keys)| {
            let names = keys
                .iter()
                .filter_map(|key| split_skill_key(key))
                .map(|(name, _)| name.to_string())
                .collect();
            (domain.clone(), names)
        })
        .collect()
}

/// The skill names among `all`'s files, by domain.
pub(super) fn names_in_artifacts(all: &[DomainArtifacts]) -> NamesByDomain {
    all.iter()
        .map(|artifacts| {
            let names = artifacts
                .files
                .iter()
                .filter_map(|file| skill_of(file))
                .map(|(name, _)| name.to_string())
                .collect();
            (artifacts.domain.clone(), names)
        })
        .collect()
}

/// The skill a scanned file belongs to and its path inside it.
fn skill_of(file: &ArtifactFile) -> Option<(&str, &str)> {
    (file.kind == crate::manifest::ArtifactType::Skills)
        .then(|| file.rel.split_once('/'))
        .flatten()
}

/// Why a skill of a clash is not copied.
enum LeftOut {
    /// Nothing of the domain's name can stand in a skill name.
    NoPrefix,
    TooLong(String),
    BuiltIn(String),
    /// Another selected skill, or another skill of a clash, has the name.
    Taken(String),
}

/// The name each selected skill is copied under.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillNames {
    /// Domain to skill name to the name of its copy, `None` for a skill left
    /// out. Only those two: a skill missing here keeps its name. The receipt
    /// stores exactly this ([`ProvisionReceipt::skill_names`]).
    pub(super) copies: BTreeMap<String, BTreeMap<String, Option<String>>>,
    /// One notice per clash, then one per skill left out.
    pub(super) notices: Vec<String>,
}

/// One skill of one domain. Two folder skills of a domain that differ only
/// in letter case are one here: they share a folder with each other, not
/// with another domain.
struct Slot {
    domain: String,
    spellings: Vec<String>,
}

impl SkillNames {
    /// Settle the names of the selected skills: `folders` are the folder
    /// skills the decisions select and `engrams` the skill engrams, each by
    /// domain. A folder skill that shares its name with a skill engram of
    /// its own domain is that skill engram.
    ///
    /// Names compare without letter case. The prefix is the domain's name as
    /// content writes it: the declared `domain_name`, or the local name when
    /// there is none or when the declared one means another domain here. A
    /// virtual domain goes by its local name, since nothing here reads its
    /// MANIFEST. The MANIFESTs are read only when a name clashes.
    pub(super) fn resolve(
        global: &GlobalConfig,
        folders: &NamesByDomain,
        engrams: &NamesByDomain,
    ) -> SkillNames {
        let mut slots: BTreeMap<String, Vec<Slot>> = BTreeMap::new();
        let others = folders.keys().chain(engrams.keys());
        let mut domains: Vec<&String> = global.domains.keys().collect();
        for domain in others.collect::<BTreeSet<_>>() {
            if !global.domains.contains_key(domain) {
                domains.push(domain);
            }
        }
        for domain in domains {
            let mut own: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for name in engrams.get(domain).into_iter().flatten() {
                own.insert(fold(name), vec![name.clone()]);
            }
            let served: BTreeSet<String> = own.keys().cloned().collect();
            for name in folders.get(domain).into_iter().flatten() {
                let folded = fold(name);
                if !served.contains(&folded) {
                    own.entry(folded).or_default().push(name.clone());
                }
            }
            for (folded, spellings) in own {
                slots.entry(folded).or_default().push(Slot {
                    domain: domain.clone(),
                    spellings,
                });
            }
        }

        let mut out = SkillNames::default();
        if slots.values().all(|group| group.len() < 2) {
            return out;
        }
        let table = NameTable::from_config(global, &BTreeMap::new());
        let candidate = |slot: &Slot, spelling: &str| -> Result<String, LeftOut> {
            let prefix = skill_prefix(&table, &slot.domain);
            if prefix.is_empty() {
                return Err(LeftOut::NoPrefix);
            }
            let front = format!("{prefix}-");
            Ok(if fold(spelling).starts_with(&front) {
                spelling.to_string()
            } else {
                format!("{front}{spelling}")
            })
        };
        // How many skills of a clash ask for each new name.
        let mut asked: HashMap<String, usize> = HashMap::new();
        for slot in slots.values().filter(|group| group.len() > 1).flatten() {
            if let Ok(name) = candidate(slot, &slot.spellings[0]) {
                *asked.entry(fold(&name)).or_default() += 1;
            }
        }

        let mut left_out = Vec::new();
        for (folded, group) in slots.iter().filter(|(_, group)| group.len() > 1) {
            let mut given = Vec::new();
            for slot in group {
                for spelling in &slot.spellings {
                    let copy = candidate(slot, spelling).and_then(|name| {
                        let new = fold(&name);
                        if name.chars().count() > SKILL_NAME_MAX_CHARS {
                            Err(LeftOut::TooLong(name))
                        } else if SKILL_ASSETS.iter().any(|asset| asset.name == new) {
                            Err(LeftOut::BuiltIn(name))
                        // A name that carried the prefix already is its own
                        // clash's name, which the others of it give up.
                        } else if asked[&new] > 1 || (new != *folded && slots.contains_key(&new)) {
                            Err(LeftOut::Taken(name))
                        } else {
                            Ok(name)
                        }
                    });
                    let entry = match copy {
                        Ok(name) => {
                            given.push(format!("`{}`", printable_line(&name)));
                            if name == *spelling {
                                continue;
                            }
                            Some(name)
                        }
                        Err(why) => {
                            left_out.push(left_out_notice(&slot.domain, spelling, why));
                            None
                        }
                    };
                    out.copies
                        .entry(slot.domain.clone())
                        .or_default()
                        .insert(spelling.clone(), entry);
                }
            }
            out.notices.push(clash_notice(group, &given));
        }
        out.notices.extend(left_out);
        out
    }

    /// Whether every skill keeps its name.
    pub(super) fn is_plain(&self) -> bool {
        self.copies.is_empty()
    }

    /// The name the skill `name` of `domain` is copied under, `None` when it
    /// is left out.
    pub(super) fn copy_of<'a>(&'a self, domain: &str, name: &'a str) -> Option<&'a str> {
        let Some(copies) = self.copies.get(domain) else {
            return Some(name);
        };
        // A folder skill that stands back for a skill engram of its domain
        // may spell the name in another letter case.
        let entry = copies.get(name).or_else(|| {
            let folded = fold(name);
            copies
                .iter()
                .find(|(known, _)| fold(known) == folded)
                .map(|(_, copy)| copy)
        });
        match entry {
            Some(copy) => copy.as_deref(),
            None => Some(name),
        }
    }

    /// The key `domain`'s source `key` is installed under, `None` when its
    /// skill is left out. Every comparison of a source with a receipt row
    /// goes through here.
    pub(super) fn installed_key(&self, domain: &str, key: &str) -> Option<String> {
        let Some((name, path)) = split_skill_key(key) else {
            return Some(key.to_string());
        };
        let copy = self.copy_of(domain, name)?;
        Some(["skills/", copy, "/", path].concat())
    }

    /// Whether `state` records the copy of `domain`'s source `key` at the
    /// source digest `sha256`, under the name it has now. A skill left out
    /// has no copy to wait for, so it counts as held.
    pub(super) fn holds(
        &self,
        state: Option<&HarnessState>,
        domain: &str,
        key: &str,
        sha256: &str,
    ) -> bool {
        let Some(installed) = self.installed_key(domain, key) else {
            return true;
        };
        state
            .and_then(|st| st.files.get(&installed))
            .is_some_and(|row| {
                row.domain == domain
                    && row.source_key(&installed) == key
                    && row.source_sha256() == sha256
            })
    }

    /// `selected` with the files of each renamed skill under its new name
    /// and without the skills left out.
    ///
    /// A renamed `SKILL.md` carries the new name in its frontmatter, so it is
    /// rendered, with a digest of its own. Every renamed file remembers its
    /// source ([`ArtifactFile::renamed_from`]). A renamed skill engram with a
    /// file whose bytes were not fetched is taken as not fetched at all, so
    /// no part of it is written; its `SKILL.md` then takes the digest
    /// `receipt` records for the same source, and none when there is none.
    pub(super) fn place(
        &self,
        selected: Vec<DomainArtifacts>,
        receipt: &ProvisionReceipt,
    ) -> Vec<DomainArtifacts> {
        if self.is_plain() {
            return selected;
        }
        selected
            .into_iter()
            .map(|artifacts| self.place_domain(artifacts, receipt))
            .collect()
    }

    fn place_domain(
        &self,
        mut artifacts: DomainArtifacts,
        receipt: &ProvisionReceipt,
    ) -> DomainArtifacts {
        let domain = artifacts.domain.clone();
        let unfetched: BTreeSet<String> = artifacts
            .files
            .iter()
            .filter(|file| file.is_unfetched())
            .filter_map(|file| skill_of(file).map(|(name, _)| name.to_string()))
            .collect();
        artifacts.files = std::mem::take(&mut artifacts.files)
            .into_iter()
            .filter_map(|file| {
                let Some((name, path)) = skill_of(&file) else {
                    return Some(file);
                };
                let copy = self.copy_of(&domain, name)?;
                if copy == name {
                    return Some(file);
                }
                let rel = format!("{copy}/{path}");
                let source = SourceFile {
                    key: super::stamp_key(&file),
                    sha256: file.sha256.clone(),
                };
                let mut placed = file.clone();
                if unfetched.contains(name) {
                    placed.generated = None;
                    if path == "SKILL.md" {
                        placed.sha256 = recorded_copy(receipt, &domain, &source);
                    }
                } else if path == "SKILL.md"
                    && let Some(renamed) = with_name(&file, copy)
                {
                    placed.sha256 = sha256_hex(&renamed);
                    placed.generated = Some(renamed);
                }
                placed.rel = rel;
                placed.renamed_from = Some(source);
                Some(placed)
            })
            .collect();
        artifacts
    }
}

/// The bytes of a `SKILL.md` with `name` as its frontmatter name; `None`
/// when they cannot be read as text, and the file is then copied as it is.
fn with_name(file: &ArtifactFile, name: &str) -> Option<Arc<[u8]>> {
    let bytes = match &file.generated {
        Some(bytes) => bytes.to_vec(),
        None => std::fs::read(&file.source).ok()?,
    };
    let text = String::from_utf8(bytes).ok()?;
    let renamed = set_frontmatter_field_after(&text, "name", name, "name");
    Some(Arc::from(renamed.into_bytes()))
}

/// The digest some harness's row records for the copy of `source`, or an
/// empty string, which no file has: every harness gets the same bytes.
fn recorded_copy(receipt: &ProvisionReceipt, domain: &str, source: &SourceFile) -> String {
    receipt
        .harnesses
        .values()
        .flat_map(|state| state.files.values())
        .find(|row| row.domain == domain && row.source.as_ref() == Some(source))
        .map(|row| row.sha256.clone())
        .unwrap_or_default()
}

/// The front part of a renamed skill: the name of `domain` in the letters,
/// digits and single hyphens a skill name is made of, possibly empty.
fn skill_prefix(table: &NameTable, domain: &str) -> String {
    let name = table
        .canonical(domain)
        .filter(|canonical| table.resolve(canonical) == Some(domain))
        .unwrap_or(domain);
    // `slugify` drops a trailing `.md` and keeps `/` and double hyphens,
    // which a path needs and a name does not.
    slugify(&name.replace(['.', '/'], "-"))
        .split('-')
        .filter(|run| !run.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

/// `a`, `a and b`, `a, b and c`.
fn join_names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The one notice of a clash. `given` are the new names, in the order of the
/// domains. Each domain stands between backticks, which is how a report
/// leaves out a notice about a domain its reader may not see.
fn clash_notice(group: &[Slot], given: &[String]) -> String {
    let domains: Vec<String> = group.iter().map(|s| format!("`{}`", s.domain)).collect();
    let mut out = format!(
        "The domains {} each ship a skill named `{}`.",
        join_names(&domains),
        printable_line(&group[0].spellings[0]),
    );
    if !given.is_empty() {
        out.push_str(&format!(
            " Copied as files, each one carries its domain's name: {}.",
            join_names(given)
        ));
    }
    out
}

fn left_out_notice(domain: &str, name: &str, why: LeftOut) -> String {
    let shown = |name: String| printable_line(&name);
    let why = match why {
        LeftOut::NoPrefix => {
            "the domain's name has no letter or digit to put in front of it".to_string()
        }
        LeftOut::TooLong(new) => format!(
            "its new name `{}` is longer than {SKILL_NAME_MAX_CHARS} characters",
            shown(new)
        ),
        LeftOut::BuiltIn(new) => format!(
            "its new name `{}` is the name of a built-in skill",
            shown(new)
        ),
        LeftOut::Taken(new) => format!(
            "its new name `{}` is also the name of another skill",
            shown(new)
        ),
    };
    format!(
        "The skill `{}` of the `{domain}` domain is not copied as files, because {why}. Rename it, or leave it out with `crystalline provision skip {domain} skills/{}`.",
        printable_line(name),
        printable_line(name),
    )
}

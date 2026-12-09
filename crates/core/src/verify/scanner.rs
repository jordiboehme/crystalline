//! Discovering Domain roots and collecting their markdown files.
//!
//! Every path given to [`super::verify_paths`] directly is treated as one
//! Domain root - never a directory to search for nested `MANIFEST.md`
//! files. All `.md` files found recursively under a root are parsed;
//! dotfiles, dot-directories and the OKF reserved filenames (`index.md` and
//! `log.md`, which are never concept documents) are skipped.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use walkdir::WalkDir;

use crate::config::DomainConfig;
use crate::engram::Engram;
use crate::layout::{DomainLayout, PathClass, ReflectionMode, slash_rel};
use crate::parse::{self, ParseError};

use super::VerifyOptions;

/// A file discovered while scanning a Domain root.
pub(crate) struct ScannedFile {
    /// The path as constructed from the given root, used for display and as
    /// the [`super::Issue::path`].
    pub path: PathBuf,
    /// The path relative to the Domain root, used to match `required_files`
    /// entries and per-file token budgets.
    pub rel_path: PathBuf,
    /// The raw file contents.
    pub source: String,
    /// The parse outcome. `Err` short-circuits every rule except the
    /// format-family checks that report the parse failure itself.
    pub parsed: Result<Engram, ParseError>,
}

/// One Domain root and its scanned files.
pub(crate) struct Domain {
    /// The domain name: the MANIFEST's declared
    /// [`crate::manifest::Manifest::domain_name`] when it has one, otherwise
    /// the root's final path component.
    pub name: String,
    /// The root path, exactly as given.
    pub root: PathBuf,
    /// The index into `files` of `MANIFEST.md`, when present at the root.
    pub manifest_index: Option<usize>,
    /// Every `.md` file found under the root, sorted by path.
    pub files: Vec<ScannedFile>,
    /// The domain's `.crystalline.yaml`, or the default when absent or when
    /// `VerifyOptions::config_override` is set.
    pub config: DomainConfig,
    /// What went wrong reading the domain's `.crystalline.yaml`, reported by
    /// `run_rules` as `M108`. Always empty under
    /// `VerifyOptions::config_override`, whose file the CLI already refuses
    /// outright when it does not parse.
    pub config_problems: Vec<super::ConfigProblem>,
}

/// An error scanning the given paths: a usage or IO failure, distinct from a
/// verify [`super::Issue`], which represents a finding in an otherwise
/// readable file. Maps to exit code 2 at the CLI layer.
#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    /// The given path does not exist.
    #[error("path does not exist: {}", .0.display())]
    NotFound(PathBuf),
    /// The given path is not a directory.
    #[error("not a directory: {}", .0.display())]
    NotADirectory(PathBuf),
    /// An IO error while walking or reading a file.
    #[error("io error at {}: {source}", .path.display())]
    Io {
        /// The path involved.
        path: PathBuf,
        /// The underlying IO error.
        source: std::io::Error,
    },
}

pub(crate) fn scan<I, P>(paths: I, options: &VerifyOptions) -> Result<Vec<Domain>, ScanError>
where
    I: IntoIterator<Item = P>,
    P: AsRef<Path>,
{
    let mut domains = Vec::new();
    let mut seen_roots: HashSet<PathBuf> = HashSet::new();

    for p in paths {
        let root = p.as_ref().to_path_buf();
        let meta = std::fs::metadata(&root).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ScanError::NotFound(root.clone())
            } else {
                ScanError::Io {
                    path: root.clone(),
                    source: e,
                }
            }
        })?;
        if !meta.is_dir() {
            return Err(ScanError::NotADirectory(root));
        }
        if !seen_roots.insert(root.clone()) {
            continue;
        }

        let name = domain_name(&root);
        let files = collect_markdown_files(&root)?;
        let mut manifest_index = None;
        let mut scanned = Vec::with_capacity(files.len());
        for (i, path) in files.into_iter().enumerate() {
            let rel_path = super::forward_slashes(path.strip_prefix(&root).unwrap_or(&path));
            if rel_path == Path::new("MANIFEST.md") {
                manifest_index = Some(i);
            }
            let bytes = std::fs::read(&path).map_err(|e| ScanError::Io {
                path: path.clone(),
                source: e,
            })?;
            // A file that is not UTF-8 is a finding (`E006`), not a reason to
            // stop verifying the domain: it is kept with a lossy copy of its
            // text, which no rule reads, since it never parses.
            let (source, parsed) = match String::from_utf8(bytes) {
                Ok(source) => {
                    let parsed = parse::parse_engram(&source);
                    (source, parsed)
                }
                Err(e) => {
                    let valid = e.utf8_error().valid_up_to();
                    let bytes = e.into_bytes();
                    let line = bytes[..valid].iter().filter(|b| **b == b'\n').count() + 1;
                    (
                        String::from_utf8_lossy_owned(bytes),
                        Err(parse::ParseError::NotUtf8 { line }),
                    )
                }
            };
            scanned.push(ScannedFile {
                path,
                rel_path,
                source,
                parsed,
            });
        }

        let (domain_config, config_problems) = if let Some(over) = &options.config_override {
            (over.clone(), Vec::new())
        } else {
            let load = super::load_domain_config(&root);
            (load.config, load.problems)
        };

        domains.push(Domain {
            name,
            root,
            manifest_index,
            files: scanned,
            config: domain_config,
            config_problems,
        });
    }

    Ok(domains)
}

/// A [`ScannedFile`] over in-memory content, for the single-document checks:
/// the same parse the directory scan applies, with `rel_path` standing in for
/// both path fields since there is no filesystem underneath.
pub(crate) fn scanned_file_from_source(rel_path: &Path, source: &str) -> ScannedFile {
    ScannedFile {
        path: rel_path.to_path_buf(),
        rel_path: rel_path.to_path_buf(),
        source: source.to_string(),
        parsed: parse::parse_engram(source),
    }
}

/// The domain's name: the `domain_name` its MANIFEST declares
/// ([`crate::manifest::domain_name_at`]), or the root folder's name when the
/// MANIFEST declares none.
fn domain_name(root: &Path) -> String {
    crate::manifest::domain_name_at(root).unwrap_or_else(|| {
        root.file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| root.display().to_string())
    })
}

fn collect_markdown_files(root: &Path) -> Result<Vec<PathBuf>, ScanError> {
    // Folders the MANIFEST provisions from inside this root hold deployable
    // artifacts, not engrams to verify, so the layout prunes them with the
    // hidden ones and, while the domain keeps a Reflection, `reflections/`.
    // No artifact folder is known when the MANIFEST is absent or
    // unparseable. Verify runs without an index, so it only knows the
    // declared switch: while a switch is pending it skips the engrams still
    // under `reflections/`, which have to move out anyway.
    let layout = DomainLayout::at(
        root,
        ReflectionMode::declared(crate::manifest::reflection_at(root)),
    );
    let mut out = Vec::new();
    let walker = WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !layout.prunes_dir(&slash_rel(root, e.path())));
    for entry in walker {
        let entry = entry.map_err(|e| {
            let path = e
                .path()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| root.to_path_buf());
            ScanError::Io {
                path,
                source: e
                    .into_io_error()
                    .unwrap_or_else(|| std::io::Error::other("directory walk failed")),
            }
        })?;
        // The OKF reserved names are navigation surfaces, never concept
        // documents: a spec-correct `index.md` carries no frontmatter, so
        // verifying it would flag every frontmatter rule. The layout says
        // which files are engrams (an attachment folder's markdown is read
        // too, as it always was); the extension test is verify's own.
        // A skill folder's markdown (`assets/skills/<name>/...`, in any
        // letter case) is a skill file, never an engram, so it is not read.
        let rel = slash_rel(root, entry.path());
        if entry.file_type().is_file()
            && entry.path().extension().and_then(OsStr::to_str) == Some("md")
            && matches!(
                layout.classify(&rel),
                PathClass::Engram | PathClass::EngramAsset
            )
            && !crate::skill_engram::is_in_skill_folder(&rel)
        {
            out.push(entry.path().to_path_buf());
        }
    }
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, rel: &str, content: &str) {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn scan_names_a_domain_by_its_manifest_domain_name_else_the_folder_name() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a-knowledge");
        let b = dir.path().join("b");
        write(
            &a,
            "MANIFEST.md",
            "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\ndomain_name: a\n---\n\n## Scope\n\n- Scope text here for the domain\n\n## When to Use\n\n- When testing\n",
        );
        write(
            &b,
            "MANIFEST.md",
            "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n## Scope\n\n- Scope text here for the domain\n\n## When to Use\n\n- When testing\n",
        );

        let domains = scan([a.as_path(), b.as_path()], &VerifyOptions::default()).unwrap();

        assert_eq!(
            domains[0].name, "a",
            "MANIFEST domain_name wins over the folder name"
        );
        assert_eq!(
            domains[1].name, "b",
            "the folder name is still the fallback when the MANIFEST declares no domain_name"
        );
    }

    /// A `.md` file inside a skill folder is a skill file, never an engram,
    /// so verify does not read it. Other markdown under `assets/` is read as
    /// it always was.
    #[test]
    fn markdown_in_a_skill_folder_is_not_verified_as_an_engram() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            root,
            "MANIFEST.md",
            "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n## Scope\n\n- Scope text here for the domain\n\n## When to Use\n\n- When testing\n",
        );
        write(
            root,
            "assets/skills/n/references/guide.md",
            "# A guide with no frontmatter\n",
        );
        write(root, "assets/notes.md", "# Stray markdown\n");
        // Hand-made folders in another letter case, or with a name no skill
        // could have, hold skill files too (K004 reports such a folder).
        write(root, "assets/Skills/Up/guide.md", "# No frontmatter\n");
        write(
            root,
            "assets/skills/Bad_Name/guide.md",
            "# No frontmatter\n",
        );
        let files = collect_markdown_files(root).unwrap();
        assert!(
            !files.contains(&root.join("assets/skills/n/references/guide.md")),
            "{files:?}"
        );
        assert!(files.contains(&root.join("assets/notes.md")), "{files:?}");

        let report = crate::verify::verify_paths([root], &VerifyOptions::default()).unwrap();
        assert!(
            report
                .issues
                .iter()
                .all(|i| !i.path.to_string_lossy().contains("guide.md")),
            "{:?}",
            report.issues
        );
    }

    #[test]
    fn the_reflection_folder_is_not_verified_while_the_switch_is_on() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(
            root.join("MANIFEST.md"),
            "---\ntype: manifest\ntitle: eng\nreflection: on\n---\n\n## Scope\n\n- s\n\n## When to Use\n\n- w\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("reflections")).unwrap();
        std::fs::write(
            root.join("reflections/page.md"),
            "# A page with no frontmatter\n",
        )
        .unwrap();
        let files = collect_markdown_files(root).unwrap();
        assert!(
            files
                .iter()
                .all(|f| !f.starts_with(root.join("reflections"))),
            "{files:?}"
        );
    }
}

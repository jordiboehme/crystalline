//! `crystalline skill adopt <domain> <name>`: turn a domain's folder skill
//! (`<skills folder>/<name>/`, served because the MANIFEST's Provisioning
//! section declares the folder) into a skill engram.
//!
//! The plan is built and checked before anything moves
//! ([`crystalline_core::skill_engram::adopt_plan`]). Then the folder is
//! renamed to `.adopting-<name>`, which the skills scan skips, so the name is
//! free for the engram; each file is uploaded under `assets/skills/<name>/`,
//! the engram is written, and the renamed folder is removed. A failure on the
//! way deletes what was uploaded and renames the folder back, so the domain
//! ends with either the folder skill or the skill engram, never with
//! neither.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow, bail};
use base64::Engine as _;
use serde_json::{Value, json};

use crystalline_core::layout::{DomainLayout, PathClass, ReflectionMode};
use crystalline_core::served_skill::skills_roots;
use crystalline_core::skill_engram::{
    AdoptPlan, DEFAULT_SKILL_ENGRAM_FOLDER, SKILL_TYPE, adopt_plan, skill_asset_dir,
};
use crystalline_core::text::plural;

/// What `skill adopt` was asked to do.
pub(crate) struct Args {
    pub domain: String,
    pub name: String,
    pub folder: Option<String>,
    pub yes: bool,
    pub config: Option<PathBuf>,
    pub db: Option<PathBuf>,
    pub json: bool,
}

/// The folder skill a run adopts, found on disk.
struct Found {
    /// The domain's own folder.
    domain_root: PathBuf,
    /// The skills folder that holds the skill.
    skills_root: PathBuf,
    /// `<skills root>/<name>`.
    skill_dir: PathBuf,
}

pub(crate) async fn run(args: Args) -> anyhow::Result<()> {
    let loaded = crate::cmd::load(args.config.as_deref())?;
    let domain = loaded
        .name_table()
        .resolve(&args.domain)
        .unwrap_or(&args.domain)
        .to_string();
    let found = find_skill(&loaded.effective, &domain, &args.name)?;
    let folder = engram_folder(args.folder.as_deref())?;
    refuse_provisioned_folder(&found.domain_root, &folder)?;
    let plan = adopt_plan(&args.name, &found.skill_dir, &folder).map_err(|e| anyhow!(e))?;
    let parked = found.skills_root.join(parked_name(&args.name));
    refuse_leftovers(&found, &plan)?;

    // With --json the plan goes to stderr, so stdout stays one JSON value.
    print_plan(&plan, &found, args.json);
    if !args.yes {
        if !std::io::stdin().is_terminal() {
            bail!("stdin is not a terminal, so adopt cannot ask. Run it again with --yes.");
        }
        // Under --json stdout carries only the result, so the question and
        // the answer to a no go to stderr.
        let question = format!("adopt skill `{}`? [y/N] ", plan.name);
        if args.json {
            eprint!("{question}");
            std::io::stderr().flush()?;
        } else {
            print!("{question}");
            std::io::stdout().flush()?;
        }
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y") {
            if args.json {
                eprintln!("aborted, nothing changed");
            } else {
                println!("aborted, nothing changed");
            }
            return Ok(());
        }
    }

    std::fs::rename(&found.skill_dir, &parked).with_context(|| {
        format!(
            "cannot rename {} to {}",
            found.skill_dir.display(),
            parked.display()
        )
    })?;
    let tool = |name: &'static str, tool_args: Value| {
        let db = args.db.clone();
        let config = args.config.clone();
        async move {
            crystalline_service::run_tool(name, tool_args, db.as_deref(), config.as_deref()).await
        }
    };

    let mut landed: Vec<String> = Vec::new();
    // What each upload carried, by its path in the skill folder, so a file
    // edited after its upload is never removed with its newer bytes.
    let mut uploaded: Vec<(String, String)> = Vec::new();
    let expected_path = expected_engram_path(&plan);
    let outcome: anyhow::Result<Value> = async {
        // The folder may have changed while the question waited. What is
        // uploaded is planned again from the parked folder, and has to be
        // what the person said yes to: a file added since would otherwise be
        // lost to the removal at the end.
        unchanged_since(&plan, &parked)?;
        for (path, _) in &plan.files {
            // The file was moved with its folder: read it from there, from
            // a handle that never follows a link.
            let rel = path
                .strip_prefix(&skill_asset_dir(&plan.name))
                .unwrap_or(path);
            let bytes =
                read_plain_file(&parked.join(rel)).with_context(|| format!("cannot read {rel}"))?;
            uploaded.push((rel.to_string(), crate::receipt::sha256_hex(&bytes)));
            tool(
                "write_engram",
                json!({
                    "domain": domain,
                    "path": path,
                    "base64": base64::engine::general_purpose::STANDARD.encode(bytes),
                }),
            )
            .await
            .with_context(|| format!("uploading {path} failed"))?;
            landed.push(path.clone());
        }
        let receipt = tool(
            "write_engram",
            json!({
                "domain": domain,
                "title": plan.title,
                "content": plan.body,
                "folder": plan.engram_folder,
                "type": SKILL_TYPE,
                "metadata": plan.metadata,
            }),
        )
        .await
        .context("writing the skill engram failed")?;
        // Without a path in the receipt the engram is looked for where the
        // plan put it, and removed from there if anything goes wrong.
        let path = receipt
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or(&expected_path);
        // The folder is only removed once the engram is on disk.
        if !found.domain_root.join(path).is_file() {
            let _ = tool(
                "delete_engram",
                json!({ "domain": domain, "identifier": path }),
            )
            .await;
            bail!("the skill engram {path} is not on disk after the write");
        }
        Ok(receipt)
    }
    .await;

    match outcome {
        Ok(receipt) => {
            // A file added during the uploads is kept: the folder stays
            // parked, and the person is told where.
            if let Err(why) =
                unchanged_since(&plan, &parked).and_then(|()| unchanged_content(&uploaded, &parked))
            {
                bail!(
                    "skill `{}` is adopted, but its folder changed during the adoption ({why:#}). It was kept at {}. Check it, carry over what is missing, then remove it.",
                    plan.name,
                    parked.display()
                );
            }
            std::fs::remove_dir_all(&parked).with_context(|| {
                format!(
                    "skill `{}` is adopted, but {} could not be removed. Remove it by hand",
                    plan.name,
                    parked.display()
                )
            })?;
            if args.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "adopted": plan.name,
                        "engram": receipt,
                        "files": landed,
                        "removed": shown(&found.domain_root, &found.skill_dir),
                    }))?
                );
            } else {
                let path = receipt.get("path").and_then(Value::as_str).unwrap_or("");
                println!(
                    "adopted skill `{}` as {path} with {}; removed {}",
                    plan.name,
                    plural(landed.len(), "file", "files"),
                    shown(&found.domain_root, &found.skill_dir)
                );
            }
            Ok(())
        }
        Err(why) => {
            let mut left = Vec::new();
            for path in &landed {
                let removed = tool(
                    "delete_engram",
                    json!({ "domain": domain, "identifier": path }),
                )
                .await;
                // A file already gone (deleting the engram took its folder
                // with it) is not left behind.
                if removed.is_err() && found.domain_root.join(path).exists() {
                    left.push(path.clone());
                }
            }
            let back = std::fs::rename(&parked, &found.skill_dir);
            let mut message = format!("{why:#}\nadopt stopped.");
            match back {
                Ok(()) => message.push_str(&format!(
                    " The folder skill is back at {}.",
                    shown(&found.domain_root, &found.skill_dir)
                )),
                Err(e) => message.push_str(&format!(
                    " The folder skill could not be renamed back ({e}). It is at {}: rename it to {} by hand.",
                    parked.display(),
                    found.skill_dir.display()
                )),
            }
            if !landed.is_empty() {
                message.push_str(&format!(
                    " {} removed again.",
                    plural(
                        landed.len() - left.len(),
                        "uploaded file was",
                        "uploaded files were"
                    )
                ));
            }
            if !left.is_empty() {
                message.push_str(&format!(
                    " These uploads could not be removed: {}. Delete them by hand.",
                    left.join(", ")
                ));
            }
            Err(anyhow!(message))
        }
    }
}

/// The folder skill `name` of `domain`, refusing an unregistered domain, a
/// virtual one, one that reviews changes, one whose skills folder is not on
/// disk and a skill none of its skills folders holds. With several skills
/// folders, the first that holds the skill wins, as serving picks it.
fn find_skill(
    config: &crystalline_core::config::GlobalConfig,
    domain: &str,
    name: &str,
) -> anyhow::Result<Found> {
    let entry = config
        .domains
        .get(domain)
        .ok_or_else(|| anyhow!("domain `{domain}` is not registered."))?;
    let Some(domain_root) = entry.file_path() else {
        bail!("domain `{domain}` is virtual. Only a domain on disk has folder skills.");
    };
    if entry.is_overlay() {
        bail!(
            "domain `{domain}` reviews changes. Adopt removes the folder skill for everyone, so it works only on a domain that does not review changes."
        );
    }
    let roots = skills_roots(domain, entry);
    if roots.is_empty() {
        bail!("domain `{domain}` declares no skills folder in its MANIFEST.");
    }
    let on_disk: Vec<PathBuf> = roots.into_iter().filter(|root| root.is_dir()).collect();
    if on_disk.is_empty() {
        bail!("the skills folder of domain `{domain}` is not on disk.");
    }
    // A folder an earlier adopt parked and never moved on: the skill is
    // served by neither the folder nor an engram until it is put back.
    if let Some(parked) = on_disk
        .iter()
        .map(|root| root.join(parked_name(name)))
        .find(|parked| std::fs::symlink_metadata(parked).is_ok())
    {
        bail!(
            "{} is left from an adopt that did not finish. To recover: rename it back to {}, then delete anything under {} in domain `{domain}`. Then run adopt again.",
            parked.display(),
            name,
            skill_asset_dir(name),
        );
    }
    let skills_root = on_disk
        .into_iter()
        .find(|root| root.join(name).join("SKILL.md").is_file())
        .ok_or_else(|| anyhow!("domain `{domain}` has no folder skill `{name}`."))?;
    Ok(Found {
        skill_dir: skills_root.join(name),
        skills_root,
        domain_root,
    })
}

/// The engram folder `--folder` names, or `agent-skills`, as a plain
/// domain-relative path: slashes at either end and doubled ones dropped.
/// A `.` or `..` segment, a hidden segment, a backslash and a folder under
/// `assets/` are refused, so nothing moves before the write would refuse.
fn engram_folder(given: Option<&str>) -> anyhow::Result<String> {
    let given = given.unwrap_or(DEFAULT_SKILL_ENGRAM_FOLDER);
    let segments: Vec<&str> = given.split('/').filter(|s| !s.is_empty()).collect();
    let refuse = |why: &str| {
        anyhow!(
            "--folder `{given}` cannot hold a skill engram: {why}. Pick another folder with --folder, for example {DEFAULT_SKILL_ENGRAM_FOLDER}"
        )
    };
    if given.contains('\\') {
        return Err(refuse("use `/` between folders"));
    }
    if segments.iter().any(|s| s.starts_with('.')) {
        return Err(refuse("a folder name may not start with `.`"));
    }
    if segments
        .first()
        .is_some_and(|first| first.eq_ignore_ascii_case("assets"))
    {
        return Err(refuse("`assets/` holds files, not engrams"));
    }
    Ok(segments.join("/"))
}

/// Refuse an engram folder that lies inside a folder the MANIFEST's
/// Provisioning section declares: the write refuses it too, this only says
/// so before anything moves.
fn refuse_provisioned_folder(domain_root: &Path, folder: &str) -> anyhow::Result<()> {
    let probe = if folder.is_empty() {
        "x.md".to_string()
    } else {
        format!("{folder}/x.md")
    };
    if DomainLayout::at(domain_root, ReflectionMode::Off).classify(&probe) == PathClass::Artifact {
        bail!(
            "`{folder}/` is a folder the MANIFEST's Provisioning section declares, so a skill engram cannot live there. Pick another folder with --folder, for example {DEFAULT_SKILL_ENGRAM_FOLDER}"
        );
    }
    Ok(())
}

/// The name the skill folder `name` is parked under while it is adopted.
/// The skills scan skips it, as it skips every hidden folder.
fn parked_name(name: &str) -> String {
    format!(".adopting-{name}")
}

/// Refuse a run that would mix with files already under
/// `assets/skills/<name>/`, in any letter case of its three segments, as the
/// index reads a skill's path: an upload never replaces one, and on a disk
/// that tells case apart `Assets/Skills/N/` would hold the skill's files
/// beside the adopted ones. The first spelling that holds an entry is
/// named. A parked `.adopting-<name>` folder is refused earlier, in
/// [`find_skill`].
fn refuse_leftovers(found: &Found, plan: &AdoptPlan) -> anyhow::Result<()> {
    let mut folders = vec![(found.domain_root.clone(), String::new())];
    for segment in ["assets", "skills", plan.name.as_str()] {
        folders = folders
            .iter()
            .flat_map(|(dir, rel)| {
                dirs_named(dir, segment)
                    .into_iter()
                    .map(move |(path, name)| (path, format!("{rel}{name}/")))
            })
            .collect();
    }
    for (dir, rel) in folders {
        if std::fs::read_dir(&dir).is_ok_and(|mut entries| entries.next().is_some()) {
            bail!("{rel} already holds files. Delete them or adopt the skill under another name.");
        }
    }
    Ok(())
}

/// The folders in `dir` whose name is `name` in any letter case, each with
/// its name as the disk spells it, sorted. None when `dir` cannot be read.
fn dirs_named(dir: &Path, name: &str) -> Vec<(PathBuf, String)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(PathBuf, String)> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|entry| {
            let spelled = entry.file_name().to_string_lossy().into_owned();
            spelled
                .eq_ignore_ascii_case(name)
                .then(|| (entry.path(), spelled))
        })
        .collect();
    found.sort();
    found
}

/// Where the engram write puts the plan's engram: its folder and the slug of
/// its title.
fn expected_engram_path(plan: &AdoptPlan) -> String {
    let slug = crystalline_core::address::slugify(&plan.title);
    if plan.engram_folder.is_empty() {
        format!("{slug}.md")
    } else {
        format!("{}/{slug}.md", plan.engram_folder)
    }
}

/// Refuse when the folder skill at `dir` no longer gives `plan`: the plan
/// is built again and compared, files, frontmatter and body.
fn unchanged_since(plan: &AdoptPlan, dir: &Path) -> anyhow::Result<()> {
    let again = adopt_plan(&plan.name, dir, &plan.engram_folder).map_err(|e| anyhow!(e))?;
    let paths = |p: &AdoptPlan| {
        p.files
            .iter()
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>()
    };
    let (before, after) = (paths(plan), paths(&again));
    if before != after {
        let added: Vec<&String> = after.iter().filter(|p| !before.contains(p)).collect();
        let gone: Vec<&String> = before.iter().filter(|p| !after.contains(p)).collect();
        bail!(
            "the skill folder changed after the plan was shown (added: {}; gone: {})",
            list(&added),
            list(&gone)
        );
    }
    if again.title != plan.title || again.body != plan.body || again.metadata != plan.metadata {
        bail!("SKILL.md changed after the plan was shown");
    }
    Ok(())
}

/// The bytes of the plain file at `path`, read from one handle that does
/// not follow a link: on unix the open itself refuses a link
/// (`O_NOFOLLOW`) and does not wait on a named pipe (`O_NONBLOCK`),
/// elsewhere the path is checked first. The handle's own metadata must show
/// a plain file.
fn read_plain_file(path: &Path) -> anyhow::Result<Vec<u8>> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A file swapped for a named pipe would block the open until a
        // writer came; non-blocking, it opens at once and is refused below
        // as no plain file. A plain file reads the same either way.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(not(unix))]
    if !std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()) {
        bail!("{} is not a plain file", path.display());
    }
    let mut file = options.open(path).map_err(|e| {
        anyhow!(
            "{} is not a plain file that can be read: {e}",
            path.display()
        )
    })?;
    if !file.metadata()?.is_file() {
        bail!("{} is not a plain file", path.display());
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Refuse when a file in `dir` no longer holds the bytes its upload
/// carried: `uploaded` is each file's path in the skill folder with the
/// sha256 of what was uploaded.
fn unchanged_content(uploaded: &[(String, String)], dir: &Path) -> anyhow::Result<()> {
    for (rel, sent) in uploaded {
        let now = read_plain_file(&dir.join(rel)).map(|bytes| crate::receipt::sha256_hex(&bytes));
        if now.ok().as_ref() != Some(sent) {
            bail!("{rel} changed after it was uploaded");
        }
    }
    Ok(())
}

/// `paths` joined with commas, or `none`.
fn list(paths: &[&String]) -> String {
    if paths.is_empty() {
        "none".to_string()
    } else {
        paths
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// `path` relative to the domain root when it lies inside it, else in full.
fn shown(domain_root: &Path, path: &Path) -> String {
    match path.strip_prefix(domain_root) {
        Ok(rel) => rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/"),
        Err(_) => path.display().to_string(),
    }
}

/// The plan as a person reads it before saying yes.
fn print_plan(plan: &AdoptPlan, found: &Found, to_stderr: bool) {
    let mut lines = Vec::new();
    let version = plan
        .metadata
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let engram = expected_engram_path(plan);
    lines.push(format!("adopt skill `{}`:", plan.name));
    lines.push(format!(
        "  engram: {engram} (type skill, version {version})"
    ));
    if plan.files.is_empty() {
        lines.push("  files: none".to_string());
    } else {
        lines.push("  files:".to_string());
        for (path, _) in &plan.files {
            lines.push(format!("    {path}"));
        }
    }
    lines.push(format!(
        "  removes: {}",
        shown(&found.domain_root, &found.skill_dir)
    ));
    for note in &plan.notes {
        lines.push(format!("  note: {note}"));
    }
    for line in lines {
        if to_stderr {
            eprintln!("{line}");
        } else {
            println!("{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(dir: &Path) {
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            "---\nname: n\ndescription: d\n---\n\nRun [x](scripts/x.sh).\n",
        )
        .unwrap();
        std::fs::write(dir.join("scripts/x.sh"), "x").unwrap();
    }

    #[test]
    fn a_folder_that_changed_after_the_plan_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        skill(tmp.path());
        let plan = adopt_plan("n", tmp.path(), "agent-skills").unwrap();
        unchanged_since(&plan, tmp.path()).unwrap();

        std::fs::write(tmp.path().join("scripts/new.sh"), "y").unwrap();
        let err = unchanged_since(&plan, tmp.path()).unwrap_err().to_string();
        assert!(
            err.contains("added: assets/skills/n/scripts/new.sh"),
            "{err}"
        );

        std::fs::remove_file(tmp.path().join("scripts/new.sh")).unwrap();
        std::fs::write(
            tmp.path().join("SKILL.md"),
            "---\nname: n\ndescription: changed\n---\n\nRun [x](scripts/x.sh).\n",
        )
        .unwrap();
        let err = unchanged_since(&plan, tmp.path()).unwrap_err().to_string();
        assert!(err.contains("SKILL.md changed"), "{err}");

        skill(tmp.path());
        std::fs::write(tmp.path().join("tool.exe"), "MZ").unwrap();
        let err = unchanged_since(&plan, tmp.path()).unwrap_err().to_string();
        assert!(err.contains("tool.exe"), "{err}");
    }

    #[test]
    fn the_engram_folder_is_normalised_and_checked() {
        assert_eq!(engram_folder(None).unwrap(), "agent-skills");
        assert_eq!(engram_folder(Some("/a//b/")).unwrap(), "a/b");
        assert_eq!(engram_folder(Some("")).unwrap(), "");
        for bad in ["../x", "a/../b", "./a", ".h", "assets", "Assets/x", "a\\b"] {
            let err = engram_folder(Some(bad)).unwrap_err().to_string();
            assert!(err.contains("--folder"), "{bad}: {err}");
        }
    }

    #[test]
    fn a_plain_file_is_read_and_a_link_is_not() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.txt"), "hi").unwrap();
        assert_eq!(read_plain_file(&tmp.path().join("a.txt")).unwrap(), b"hi");
        assert!(read_plain_file(tmp.path()).is_err(), "a folder is no file");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tmp.path().join("a.txt"), tmp.path().join("b.txt")).unwrap();
            let err = read_plain_file(&tmp.path().join("b.txt"))
                .unwrap_err()
                .to_string();
            assert!(err.contains("plain file"), "{err}");
        }
    }

    /// A file swapped for a named pipe is refused at once instead of
    /// waiting for a writer that never comes.
    #[cfg(unix)]
    #[test]
    fn a_named_pipe_is_refused_without_waiting() {
        let tmp = tempfile::tempdir().unwrap();
        let fifo = tmp.path().join("pipe.sh");
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(read_plain_file(&fifo).map_err(|e| e.to_string()));
        });
        let result = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the read of a named pipe hung");
        let err = result.unwrap_err();
        assert!(err.contains("plain file"), "{err}");
    }

    #[test]
    fn a_file_edited_after_its_upload_is_noticed() {
        let tmp = tempfile::tempdir().unwrap();
        skill(tmp.path());
        let uploaded = vec![(
            "scripts/x.sh".to_string(),
            crate::receipt::sha256_hex(&read_plain_file(&tmp.path().join("scripts/x.sh")).unwrap()),
        )];
        unchanged_content(&uploaded, tmp.path()).unwrap();

        std::fs::write(tmp.path().join("scripts/x.sh"), "newer").unwrap();
        let err = unchanged_content(&uploaded, tmp.path())
            .unwrap_err()
            .to_string();
        assert!(err.contains("scripts/x.sh"), "{err}");
    }
}

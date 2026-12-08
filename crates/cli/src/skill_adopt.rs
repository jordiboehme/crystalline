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
    let folder = args
        .folder
        .as_deref()
        .unwrap_or(DEFAULT_SKILL_ENGRAM_FOLDER)
        .trim_matches('/')
        .to_string();
    refuse_provisioned_folder(&found.domain_root, &folder)?;
    let plan = adopt_plan(&args.name, &found.skill_dir, &folder).map_err(|e| anyhow!(e))?;
    let parked = found.skills_root.join(format!(".adopting-{}", args.name));
    refuse_leftovers(&found, &plan, &parked)?;

    // With --json the plan goes to stderr, so stdout stays one JSON value.
    print_plan(&plan, &found, args.json);
    if !args.yes {
        if !std::io::stdin().is_terminal() {
            bail!("stdin is not a terminal, so adopt cannot ask. Run it again with --yes.");
        }
        print!("adopt skill `{}`? [y/N] ", plan.name);
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y") {
            println!("aborted, nothing changed");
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
    let outcome: anyhow::Result<Value> = async {
        for (path, _) in &plan.files {
            // The file was moved with its folder: read it from there.
            let rel = path
                .strip_prefix(&skill_asset_dir(&plan.name))
                .unwrap_or(path);
            let bytes =
                std::fs::read(parked.join(rel)).with_context(|| format!("cannot read {rel}"))?;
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
        let path = receipt
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("the engram write returned no path"))?;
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

/// Refuse a run that would mix with what an earlier one left: files already
/// under `assets/skills/<name>/` (an upload never replaces one) and a
/// `.adopting-<name>` folder.
fn refuse_leftovers(found: &Found, plan: &AdoptPlan, parked: &Path) -> anyhow::Result<()> {
    let assets = found.domain_root.join(skill_asset_dir(&plan.name));
    let holds_files = std::fs::read_dir(&assets).is_ok_and(|mut entries| entries.next().is_some());
    if holds_files {
        bail!(
            "{} already holds files. Delete them or adopt the skill under another name.",
            skill_asset_dir(&plan.name)
        );
    }
    if parked.exists() {
        bail!(
            "{} is left from an earlier adopt. Move it away first.",
            parked.display()
        );
    }
    Ok(())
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
    let slug = crystalline_core::address::slugify(&plan.title);
    let engram = if plan.engram_folder.is_empty() {
        format!("{slug}.md")
    } else {
        format!("{}/{slug}.md", plan.engram_folder)
    };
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

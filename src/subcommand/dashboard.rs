//! Generate a private, self-contained slide catalog outside public output.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context};
use askama::Template;

use crate::{
    path::PublishPlan,
    project::Project,
    publish::{validate_output_dir, Publication},
};

use super::slide::{slide_kind, slide_links, slide_status, SlideLinks};

struct DashboardSlide {
    name: String,
    description: String,
    path: String,
    version: u8,
    created_unix: u64,
    updated_unix: u64,
    status: &'static str,
    kind: &'static str,
    links: SlideLinks,
    ogp_url: String,
}

#[derive(Template)]
#[template(path = "dashboard.html")]
struct DashboardTemplate<'a> {
    name: &'a str,
    slides: &'a [DashboardSlide],
    generated_unix: u64,
}

pub fn dashboard(project: &Project, output: Option<&Path>, open: bool) -> anyhow::Result<()> {
    Publication::plan(project)?;
    if !(project.conf.base_url.starts_with("https://")
        || project.conf.base_url.starts_with("http://"))
    {
        bail!("dashboard requires an HTTP(S) base_url");
    }
    let path = output_path(project, output)?;
    let full_history = has_full_git_history(&project.root_dir);
    let mut slides = project
        .slides
        .iter()
        .map(|slide| {
            Ok(DashboardSlide {
                name: slide.conf.name.clone(),
                description: slide.conf.description.clone().unwrap_or_default(),
                path: slide
                    .dir
                    .strip_prefix(&project.root_dir)
                    .unwrap_or(&slide.dir)
                    .display()
                    .to_string(),
                version: slide.conf.version,
                created_unix: if full_history {
                    git_created_at(&project.root_dir, &slide.dir.join("slide.toml")).unwrap_or(0)
                } else {
                    0
                },
                updated_unix: git_updated_at(&project.root_dir, &slide.dir).unwrap_or(0),
                status: slide_status(project, slide),
                kind: slide_kind(slide),
                links: slide_links(project, slide)?,
                ogp_url: if slide.conf.type_.is_marp() && !slide.conf.draft.unwrap_or(false) {
                    PublishPlan::for_slide(project, slide)
                        .ogp_image_paths
                        .first()
                        .map(|path| {
                            format!("{}/{}", project.conf.base_url.trim_end_matches('/'), path)
                        })
                        .unwrap_or_default()
                } else {
                    String::new()
                },
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    slides.sort_by(|a, b| {
        b.updated_unix
            .cmp(&a.updated_unix)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.path.cmp(&b.path))
    });
    let html = DashboardTemplate {
        name: &project.conf.name,
        slides: &slides,
        generated_unix: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    }
    .render()?;

    // A new private file beside the destination replaces it atomically.
    let parent = path.parent().context("dashboard output has no parent")?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(html.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(&path)
        .context("failed to publish private dashboard")?;
    println!("Private dashboard: {}", path.display());

    if open {
        open_browser(&path)?;
    }
    Ok(())
}

// Filesystem birth/modified times change when a repository is cloned.
fn has_full_git_history(root: &Path) -> bool {
    Command::new("git")
        .current_dir(root)
        .args(["rev-parse", "--is-shallow-repository"])
        .output()
        .is_ok_and(|output| {
            output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "false"
        })
}

fn git_created_at(root: &Path, config: &Path) -> Option<u64> {
    let relative = config.strip_prefix(root).ok()?;
    let output = Command::new("git")
        .current_dir(root)
        .args([
            "--literal-pathspecs",
            "log",
            "--follow",
            "--diff-filter=A",
            "--format=%at",
            "--",
        ])
        .arg(relative)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    // git log lists commits newest first; use the earliest addition,
    // following configuration-file renames.
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().parse::<u64>().ok())
        .last()
}

// Include source, metadata, images and archived versions under the slide
// directory, not just modifications to slide.toml.
fn git_updated_at(root: &Path, dir: &Path) -> Option<u64> {
    let relative = dir.strip_prefix(root).ok()?;
    let output = Command::new("git")
        .current_dir(root)
        .args(["--literal-pathspecs", "log", "-1", "--format=%at", "--"])
        .arg(relative)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

fn output_path(project: &Project, requested: Option<&Path>) -> anyhow::Result<PathBuf> {
    let public = validate_output_dir(project)?;
    let root = project.root_dir.canonicalize()?;
    let public = root.join(public.strip_prefix(&project.root_dir)?);
    let requested = match requested {
        Some(path) => project.root_dir.join(path),
        None => {
            let state = project.root_dir.join(".slide-flow");
            fs::create_dir_all(&state)?;
            state.join("dashboard.html")
        }
    };
    if requested.extension().and_then(|s| s.to_str()) != Some("html") {
        bail!("dashboard output must be an .html file");
    }
    let parent = requested
        .parent()
        .context("dashboard output has no parent")?
        .canonicalize()
        .context("dashboard output directory must already exist")?;
    let path = parent.join(
        requested
            .file_name()
            .context("dashboard output has no filename")?,
    );
    if path.starts_with(&public)
        || path.starts_with(root.join("src"))
        || path.starts_with(root.join(".git"))
        || path.components().any(|part| {
            part.as_os_str()
                .to_string_lossy()
                .starts_with(".slide-flow-")
        })
    {
        bail!("refusing dashboard output in public, source or transaction directories");
    }
    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() => bail!("dashboard destination must be a regular file"),
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    Ok(path)
}

fn open_browser(path: &Path) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    let mut command = Command::new("open");
    #[cfg(not(target_os = "macos"))]
    let mut command = Command::new("xdg-open");
    let status = command
        .arg(path)
        .status()
        .context("failed to open dashboard; open the HTML file manually")?;
    if !status.success() {
        bail!("browser opener failed: {status}");
    }
    Ok(())
}

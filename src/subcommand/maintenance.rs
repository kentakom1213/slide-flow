//! Explicit project validation and maintenance commands.

use std::{fs, io, path::Path, process::Command};

use anyhow::{bail, Context};

use crate::{
    images::clean_image_cache,
    project::Project,
    publish::{validate_cache_location, validate_output_dir, Publication},
    subcommand::{transaction::OutputTransaction, workspace::BuildSession},
};

pub fn check_project(project: &Project) -> anyhow::Result<()> {
    let output = validate_output_dir(project)?;
    validate_cache_location(project, &output)?;
    Publication::plan(project)?;
    let mut versions = 0;
    for root in &project.slides {
        let archives = project.get_archived_slides(root)?;
        if root.conf.draft.unwrap_or(false) {
            continue;
        }
        for slide in std::iter::once(root).chain(archives.iter()) {
            if slide.conf.draft.unwrap_or(false) {
                continue;
            }
            let source = if slide.conf.type_.is_marp() {
                slide.dir.join("slide.md")
            } else {
                slide.dir.join("slide.pdf")
            };
            if !fs::symlink_metadata(&source).is_ok_and(|meta| meta.is_file()) {
                bail!(
                    "required source missing or not a regular file: {}",
                    source.display()
                );
            }
            versions += 1;
        }
    }
    println!(
        "Project valid: {} managed slide(s), {versions} publishable version(s)",
        project.slides.len()
    );
    Ok(())
}

pub fn doctor(project: &Project) -> anyhow::Result<()> {
    println!("slide-flow {}", env!("CARGO_PKG_VERSION"));
    println!(
        "Platform: {}/{}",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let mut tools = vec![
        ("Marp", project.conf.build.marp_binary.as_str()),
        ("Git (optional)", "git"),
    ];
    if project.conf.images.enabled {
        if project.conf.images.png.enabled {
            tools.push(("PNG optimizer", project.conf.images.png.tool.as_str()));
        }
        if project.conf.images.jpeg.enabled {
            tools.push(("JPEG optimizer", project.conf.images.jpeg.tool.as_str()));
        }
        if project.conf.images.svg.enabled {
            tools.push(("SVG optimizer", project.conf.images.svg.tool.as_str()));
        }
    }
    for (label, tool) in tools {
        match Command::new(tool)
            .current_dir(&project.root_dir)
            .arg("--version")
            .output()
        {
            Ok(result) if result.status.success() => {
                let version = String::from_utf8_lossy(&result.stdout);
                println!(
                    "{label}: {tool} ({})",
                    version.lines().next().unwrap_or("available")
                );
            }
            Ok(result) => println!("{label}: {tool} (version probe failed: {})", result.status),
            Err(e) => println!("{label}: {tool} (unavailable: {e})"),
        }
    }
    println!(
        "Browser availability is verified by Marp when rendering; doctor is not a render test."
    );
    check_project(project)
}

fn remove_file_if_present(path: &Path) -> anyhow::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => {
            println!("Removed: {}", path.display());
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("cannot remove {}", path.display())),
    }
}

pub fn clean_project(project: &Project, cache: bool, outputs: bool) -> anyhow::Result<()> {
    let output = validate_output_dir(project)?;
    validate_cache_location(project, &output)?;
    // Acquiring the session also removes reserved stale input files.
    // Never delete the lock itself or discard an unrecovered transaction.
    let mut session = BuildSession::new(project)?;
    OutputTransaction::recover(project)?;
    let state = project.root_dir.join(".slide-flow");
    // Cache directory is configurable. Restrict destructive cleanup to a
    // dedicated subtree of the local state directory.
    if cache {
        let configured = project.root_dir.join(&project.conf.images.cache_dir);
        let cache_root = state.join("cache");
        if !configured.starts_with(&cache_root) {
            bail!("clean --cache requires images.cache_dir under .slide-flow/cache; refusing to remove {}", configured.display());
        }
        clean_image_cache(project)?;
        remove_file_if_present(&state.join("build-state.toml"))?;
        println!("Cleared image cache and incremental state");
    }
    // Remove only known temporary state files, not arbitrary user files.
    for entry in fs::read_dir(&state)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if let Some(id) = name.strip_suffix(".tmp").and_then(|name| {
            name.strip_prefix("build-state.")
                .or_else(|| name.strip_prefix("publication."))
        }) {
            if uuid::Uuid::parse_str(id).is_ok() {
                remove_file_if_present(&entry.path())?;
            }
        }
    }
    session.check_interrupted()?;
    if outputs && output.exists() {
        fs::remove_dir_all(&output)?;
        remove_file_if_present(&state.join("build-state.toml"))?;
        println!("Removed generated output: {}", output.display());
    }
    println!("Cleanup complete");
    Ok(())
}

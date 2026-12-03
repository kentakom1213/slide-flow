//! Local build state, independent of Git and the deployment provider.

use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::Context;
use blake3::Hasher;
use serde::{Deserialize, Serialize};

use crate::{
    fingerprint::{field, file_digest, tool_identity, tree_digest},
    project::Project,
};

const SCHEMA: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub input: String,
    pub output: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BuildState {
    schema: u32,
    pub snapshot: String,
    pub shared: String,
    pub slides: BTreeMap<String, Entry>,
}

impl Default for BuildState {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            snapshot: String::new(),
            shared: String::new(),
            slides: BTreeMap::new(),
        }
    }
}

impl BuildState {
    fn path(project: &Project) -> PathBuf {
        project.root_dir.join(".slide-flow/build-state.toml")
    }

    pub fn load(project: &Project) -> Self {
        let path = Self::path(project);
        match fs::read_to_string(&path) {
            Ok(contents) => match toml::from_str::<Self>(&contents) {
                Ok(state) if state.schema == SCHEMA => state,
                _ => {
                    log::warn!("invalid or outdated build state; rebuilding");
                    Self::default()
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(e) => {
                log::warn!("cannot read build state: {e}; rebuilding");
                Self::default()
            }
        }
    }

    /// Save only after the output transaction commits. A crash before this
    /// write leaves old state, which cannot validate changed output hashes.
    pub fn save(&self, project: &Project) -> anyhow::Result<()> {
        let path = Self::path(project);
        let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| -> anyhow::Result<()> {
            let mut file = OpenOptions::new().write(true).create_new(true).open(&temporary)?;
            file.write_all(toml::to_string(self)?.as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, &path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }
}

pub fn slide_key(project: &Project, path: &Path) -> anyhow::Result<String> {
    Ok(path.strip_prefix(&project.root_dir)?
        .to_str().context("slide path must be UTF-8")?.to_string())
}

/// First implementation uses one unit per slide root, including its archives.
/// Hash support directories and configured themes globally. For explicit
/// parent-relative references, conservatively include all of src.
pub fn inputs(project: &Project, optimize_images: bool) -> anyhow::Result<BTreeMap<PathBuf, String>> {
    let mut common = Hasher::new();
    field(&mut common, b"slide-flow-input-v1");
    field(&mut common, env!("CARGO_PKG_VERSION").as_bytes());
    field(&mut common, file_digest(&std::env::current_exe()?)?.as_bytes());
    field(&mut common, toml::to_string(&project.conf)?.as_bytes());
    field(&mut common, &[u8::from(optimize_images)]);
    field(&mut common, std::env::consts::OS.as_bytes());
    field(&mut common, std::env::consts::ARCH.as_bytes());
    field(&mut common, project.root_dir.as_os_str().as_encoded_bytes());
    for key in ["PATH", "LANG", "LC_ALL", "FONTCONFIG_FILE", "FONTCONFIG_PATH",
        "CHROME_PATH", "PUPPETEER_EXECUTABLE_PATH", "MARP_BROWSER_PATH"] {
        field(&mut common, key.as_bytes());
        if let Some(value) = std::env::var_os(key) {
            field(&mut common, value.as_encoded_bytes());
        } else {
            field(&mut common, b"<unset>");
        }
    }

    let has_marp = project.slides.iter().any(|slide| slide.conf.type_.is_marp() && !slide.conf.draft.unwrap_or(false));
    if has_marp {
        field(&mut common, tool_identity(&project.root_dir, &project.conf.build.marp_binary)?.as_bytes());
        for name in ["chromium", "chromium-browser", "google-chrome", "firefox", "node"] {
            field(&mut common, tool_identity(&project.root_dir, name)?.as_bytes());
        }
        // Font inventory changes invalidate render output. This is not a
        // complete hash of the browser's font environment.
        if let Ok(output) = Command::new("fc-list").output() {
            if output.status.success() {
                let mut fonts: Vec<_> = output.stdout.split(|b| *b == b'\n').collect();
                fonts.sort_unstable();
                for font in fonts {
                    field(&mut common, font);
                }
            }
        }
        if optimize_images && project.conf.images.enabled {
            for tool in [&project.conf.images.png.tool, &project.conf.images.jpeg.tool, &project.conf.images.svg.tool] {
                field(&mut common, tool_identity(&project.root_dir, tool)?.as_bytes());
            }
        }
    }
    field(&mut common, tree_digest(&project.root_dir.join(&project.conf.build.theme_dir))?.as_bytes());

    let src = project.root_dir.join("src");
    let mut support = fs::read_dir(&src)?.collect::<Result<Vec<_>, _>>()?;
    support.sort_by_key(|entry| entry.file_name());
    for entry in support {
        if !project.slides.iter().any(|slide| slide.dir == entry.path()) {
            field(&mut common, entry.file_name().as_encoded_bytes());
            field(&mut common, tree_digest(&entry.path())?.as_bytes());
        }
    }
    let common = common.finalize();
    let mut all_sources = None;
    let mut result = BTreeMap::new();
    for slide in &project.slides {
        if slide.conf.draft.unwrap_or(false) {
            continue;
        }
        let mut hash = Hasher::new();
        field(&mut hash, common.as_bytes());
        field(&mut hash, slide_key(project, &slide.dir)?.as_bytes());
        field(&mut hash, tree_digest(&slide.dir)?.as_bytes());
        if uses_parent_refs(&slide.dir)? {
            if all_sources.is_none() {
                all_sources = Some(tree_digest(&src)?);
            }
            if let Some(digest) = &all_sources {
                field(&mut hash, digest.as_bytes());
            }
        }
        result.insert(slide.dir.clone(), hash.finalize().to_hex().to_string());
    }
    Ok(result)
}

fn uses_parent_refs(dir: &Path) -> anyhow::Result<bool> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() && uses_parent_refs(&path)? {
            return Ok(true);
        }
        if kind.is_file() && path.extension().and_then(|ext| ext.to_str())
            .is_some_and(|ext| matches!(ext, "md" | "css" | "html" | "svg"))
        {
            if fs::read(&path)?.windows(3).any(|bytes| bytes == b"../") {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

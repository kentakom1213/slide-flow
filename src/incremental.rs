//! Local build state, independent of Git and the deployment provider.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Component, Path, PathBuf},
    process::Command,
};

use anyhow::Context;
use blake3::Hasher;
use regex::Regex;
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assets: Option<BTreeSet<String>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BuildState {
    schema: u32,
    pub snapshot: String,
    pub shared: String,
    #[serde(default)]
    pub common: BTreeMap<String, String>,
    pub slides: BTreeMap<String, Entry>,
}

impl Default for BuildState {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            snapshot: String::new(),
            shared: String::new(),
            common: BTreeMap::new(),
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
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)?;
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
    Ok(path
        .strip_prefix(&project.root_dir)?
        .to_str()
        .context("slide path must be UTF-8")?
        .to_string())
}

/// One unit per slide root, including its archives.
#[derive(Debug, PartialEq, Eq)]
pub struct Inputs {
    pub common: BTreeMap<String, String>,
    pub slides: BTreeMap<PathBuf, String>,
}

fn record(common: &mut BTreeMap<String, String>, name: impl Into<String>, value: &[u8]) {
    common.insert(name.into(), blake3::hash(value).to_hex().to_string());
}

pub fn inputs(project: &Project, optimize_images: bool) -> anyhow::Result<Inputs> {
    let mut common = BTreeMap::new();
    record(&mut common, "schema", b"slide-flow-input-v2");
    record(
        &mut common,
        "slide-flow-version",
        env!("CARGO_PKG_VERSION").as_bytes(),
    );
    record(
        &mut common,
        "slide-flow-binary",
        file_digest(&std::env::current_exe()?)?.as_bytes(),
    );
    record(
        &mut common,
        "project-config",
        toml::to_string(&project.conf)?.as_bytes(),
    );
    record(&mut common, "optimize-images", &[u8::from(optimize_images)]);
    record(
        &mut common,
        "platform",
        format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH).as_bytes(),
    );
    record(
        &mut common,
        "project-root",
        project.root_dir.as_os_str().as_encoded_bytes(),
    );

    for key in [
        "PATH",
        "LANG",
        "LC_ALL",
        "FONTCONFIG_FILE",
        "FONTCONFIG_PATH",
        "CHROME_PATH",
        "PUPPETEER_EXECUTABLE_PATH",
        "MARP_BROWSER_PATH",
    ] {
        let name = format!("env:{key}");
        if let Some(value) = std::env::var_os(key) {
            record(&mut common, name, value.as_encoded_bytes());
        } else {
            record(&mut common, name, b"<unset>");
        }
    }

    let has_marp = project
        .slides
        .iter()
        .any(|slide| slide.conf.type_.is_marp() && !slide.conf.draft.unwrap_or(false));
    if has_marp {
        record(
            &mut common,
            "marp",
            tool_identity(&project.root_dir, &project.conf.build.marp_binary)?.as_bytes(),
        );
        for name in [
            "chromium",
            "chromium-browser",
            "google-chrome",
            "firefox",
            "node",
        ] {
            record(
                &mut common,
                format!("tool:{name}"),
                tool_identity(&project.root_dir, name)?.as_bytes(),
            );
        }
        if let Ok(output) = Command::new("fc-list").output() {
            if output.status.success() {
                let mut fonts: Vec<_> = output.stdout.split(|b| *b == b'\n').collect();
                fonts.sort_unstable();
                let mut hash = Hasher::new();
                for font in fonts {
                    field(&mut hash, font);
                }
                record(&mut common, "font-list", hash.finalize().as_bytes());
            }
        }
        if optimize_images && project.conf.images.enabled {
            for (name, tool) in [
                ("png", &project.conf.images.png.tool),
                ("jpeg", &project.conf.images.jpeg.tool),
                ("svg", &project.conf.images.svg.tool),
            ] {
                record(
                    &mut common,
                    format!("optimizer:{name}"),
                    tool_identity(&project.root_dir, tool)?.as_bytes(),
                );
            }
        }
    }

    let references = References::new()?;
    let theme = project.root_dir.join(&project.conf.build.theme_dir);
    record(&mut common, "theme", tree_digest(&theme)?.as_bytes());
    if theme.is_dir() {
        record(
            &mut common,
            "theme-dependencies",
            references.external_digest(project, &theme)?.as_bytes(),
        );
    }
    let mut shared = Hasher::new();
    for (name, digest) in &common {
        field(&mut shared, name.as_bytes());
        field(&mut shared, digest.as_bytes());
    }
    let shared = shared.finalize();
    let mut slides = BTreeMap::new();
    for slide in &project.slides {
        if slide.conf.draft.unwrap_or(false) {
            continue;
        }
        let mut hash = Hasher::new();
        field(&mut hash, shared.as_bytes());
        field(&mut hash, slide_key(project, &slide.dir)?.as_bytes());
        field(&mut hash, tree_digest(&slide.dir)?.as_bytes());
        field(
            &mut hash,
            references.external_digest(project, &slide.dir)?.as_bytes(),
        );
        slides.insert(slide.dir.clone(), hash.finalize().to_hex().to_string());
    }
    Ok(Inputs { common, slides })
}

/// Extract common local Markdown, HTML, SVG and CSS references. Do not
/// interpret an arbitrary occurrence of "../" in prose or code as a
/// dependency on the whole source tree.
struct References {
    patterns: Vec<Regex>,
}

impl References {
    fn new() -> anyhow::Result<Self> {
        Ok(Self {
            patterns: [
                r#"\]\(\s*(?:<([^>\n]+)>|([^\s)]+))"#,
                r#"(?i)\b(?:src|href|poster)\s*=\s*(?:"([^"]+)"|'([^']+)')"#,
                r#"(?i)\burl\(\s*(?:"([^"]+)"|'([^']+)'|([^)\s]+))"#,
                r#"(?i)@import\s+(?:"([^"]+)"|'([^']+)')"#,
            ]
            .iter()
            .map(|pattern| Regex::new(pattern))
            .collect::<Result<_, _>>()?,
        })
    }

    fn external_digest(&self, project: &Project, root: &Path) -> anyhow::Result<String> {
        let root = normalize(root);
        let mut visited = BTreeSet::new();
        let mut external = BTreeMap::new();
        self.scan_tree(project, &root, &root, &mut visited, &mut external)?;
        let mut hash = Hasher::new();
        for (path, digest) in external {
            let key = path.strip_prefix(&project.root_dir).unwrap_or(&path);
            field(&mut hash, key.as_os_str().as_encoded_bytes());
            field(&mut hash, digest.as_bytes());
        }
        Ok(hash.finalize().to_hex().to_string())
    }

    fn scan_tree(
        &self,
        project: &Project,
        root: &Path,
        dir: &Path,
        visited: &mut BTreeSet<PathBuf>,
        external: &mut BTreeMap<PathBuf, String>,
    ) -> anyhow::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                self.scan_tree(project, root, &entry.path(), visited, external)?;
            } else if kind.is_file() {
                self.scan_file(project, root, &entry.path(), visited, external)?;
            }
        }
        Ok(())
    }

    fn scan_file(
        &self,
        project: &Project,
        root: &Path,
        path: &Path,
        visited: &mut BTreeSet<PathBuf>,
        external: &mut BTreeMap<PathBuf, String>,
    ) -> anyhow::Result<()> {
        if !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "md" | "css" | "html" | "svg"
                )
            })
            || !visited.insert(path.to_path_buf())
        {
            return Ok(());
        }
        let bytes = fs::read(path)?;
        let contents = String::from_utf8_lossy(&bytes);
        for pattern in &self.patterns {
            for captures in pattern.captures_iter(&contents) {
                let Some(raw) = captures.iter().skip(1).flatten().next() else {
                    continue;
                };
                let raw = raw.as_str();
                let value = raw.split(['#', '?']).next().unwrap_or_default();
                if value.is_empty() || value.contains(':') || Path::new(value).is_absolute() {
                    continue;
                }
                let target = normalize(
                    &path
                        .parent()
                        .context("reference has no parent")?
                        .join(value),
                );
                // Generated outputs and caches cannot be inputs to this
                // fingerprint. Arbitrary external dependencies remain the
                // responsibility of the caller (--force).
                if !target.starts_with(&project.root_dir)
                    || target.starts_with(project.root_dir.join(&project.conf.output_dir))
                    || target.starts_with(project.root_dir.join(".slide-flow"))
                    || target.starts_with(project.root_dir.join(&project.conf.images.cache_dir))
                    || target.starts_with(project.root_dir.join(".git"))
                    || target.starts_with(root)
                {
                    continue;
                }
                if external.contains_key(&target) {
                    continue;
                }
                // Directory hyperlinks are navigation, not render inputs.
                // Record missing files too so creating them invalidates reuse.
                match fs::symlink_metadata(&target) {
                    Ok(meta) if meta.is_dir() => continue,
                    Ok(meta) if meta.is_file() => {
                        external.insert(target.clone(), tree_digest(&target)?);
                        self.scan_file(project, root, &target, visited, external)?;
                    }
                    Ok(_) => anyhow::bail!("unsupported dependency: {}", target.display()),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        external.insert(target, "missing".to_string());
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Ok(())
    }
}

fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

//! Project-wide publication preflight and expected output inventory.

use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
};

use anyhow::{bail, Context};

use crate::{config::PathStrategy, path::PublishPlan, project::Project, slide::Slide};

#[derive(Debug)]
struct Claim {
    owner: PathBuf,
    directory: bool,
}

/// Expected generated files and exclusively owned asset directories.
#[derive(Debug, Default)]
pub struct Publication {
    claims: BTreeMap<PathBuf, Claim>,
}

impl Publication {
    pub fn plan(project: &Project) -> anyhow::Result<Self> {
        let output = validate_output_dir(project)?;
        let mut plan = Self::default();
        plan.claim("index.html", Path::new("project index"), false)?;
        plan.claim("images", Path::new("shared images"), true)?;

        for root in &project.slides {
            let archives = project.get_archived_slides(root)?;
            if root.conf.version == 0 {
                bail!("invalid version 0: {}", root.dir.display());
            }
            if root.conf.draft.unwrap_or(false) {
                continue;
            }
            let root_plan = PublishPlan::for_slide(project, root);
            plan.version(project, root, true, true)?;
            let canonical = root_plan.strategy == PathStrategy::CanonicalWithRedirects;
            for archive in &archives {
                if archive.conf.draft.unwrap_or(false) {
                    continue;
                }
                if root.conf.type_.is_marp() != archive.conf.type_.is_marp() {
                    bail!("mixed slide types in archive: {}", archive.dir.display());
                }
                let mut archive = archive.clone();
                if canonical && root.conf.type_.is_marp() {
                    archive.conf.path_strategy = Some(root_plan.strategy);
                }
                let archive_plan = PublishPlan::for_slide(project, &archive);
                if canonical
                    && (archive_plan.canonical_stem != root_plan.canonical_stem
                        || archive_plan.strategy != root_plan.strategy)
                {
                    bail!(
                        "archived canonical path differs from current slide: {}",
                        archive.dir.display()
                    );
                }
                plan.version(project, &archive, false, canonical)?;
            }
            if canonical {
                let versions = archives
                    .iter()
                    .chain(std::iter::once(root))
                    .filter(|slide| !slide.conf.draft.unwrap_or(false));
                for stem in
                    std::iter::once(&root_plan.canonical_stem).chain(root_plan.alias_stems.iter())
                {
                    plan.claim(format!("{stem}/pdf/index.html"), &root.dir, false)?;
                    if root.conf.type_.is_ipe() || stem != &root_plan.canonical_stem {
                        plan.claim(format!("{stem}/index.html"), &root.dir, false)?;
                    }
                    for version in versions.clone() {
                        let number = version.conf.version;
                        plan.claim(format!("{stem}/pdf/v{number}/index.html"), &root.dir, false)?;
                        if root.conf.type_.is_ipe() || stem != &root_plan.canonical_stem {
                            plan.claim(format!("{stem}/v{number}/index.html"), &root.dir, false)?;
                        }
                    }
                }
            }
        }

        for (path, claim) in &plan.claims {
            for ancestor in path.ancestors().skip(1) {
                if let Some(parent) = plan.claims.get(ancestor) {
                    bail!(
                        "publication path collision: {} ({}) is inside {} ({})",
                        path.display(),
                        claim.owner.display(),
                        ancestor.display(),
                        parent.owner.display()
                    );
                }
            }
            validate_existing_path(&output, path, claim.directory)?;
        }
        Ok(plan)
    }

    fn version(
        &mut self,
        project: &Project,
        slide: &Slide,
        latest: bool,
        html: bool,
    ) -> anyhow::Result<()> {
        let plan = PublishPlan::for_slide(project, slide);
        for stem in std::iter::once(&plan.canonical_stem).chain(plan.alias_stems.iter()) {
            validate_relative(Path::new(stem))
                .with_context(|| format!("invalid publication stem {stem:?}"))?;
        }
        for stem in plan.versioned_pdf_stems {
            self.claim(PathBuf::from(stem).with_extension("pdf"), &slide.dir, false)?;
        }
        if latest {
            for alias in plan.latest_pdf_aliases {
                self.claim(alias, &slide.dir, false)?;
            }
        }
        if html && slide.conf.type_.is_marp() {
            for path in plan.html_paths {
                self.claim(format!("{path}/index.html"), &slide.dir, false)?;
                self.claim(format!("{path}/images"), &slide.dir, true)?;
            }
            for path in plan.ogp_image_paths {
                self.claim(path, &slide.dir, false)?;
            }
        }
        Ok(())
    }

    fn claim(
        &mut self,
        path: impl AsRef<Path>,
        owner: &Path,
        directory: bool,
    ) -> anyhow::Result<()> {
        let path = path.as_ref().to_path_buf();
        validate_relative(&path)?;
        if let Some(previous) = self.claims.get(&path) {
            bail!(
                "publication path collision: {} ({} and {})",
                path.display(),
                previous.owner.display(),
                owner.display()
            );
        }
        self.claims.insert(
            path,
            Claim {
                owner: owner.to_path_buf(),
                directory,
            },
        );
        Ok(())
    }

    /// Remove expected files of selected slides from a copied snapshot before
    /// rendering. A successful no-op renderer must not pass validation using
    /// old files. Asset directories are replaced by the existing renderer.
    pub fn clear_selected_files(
        &self,
        output: &Path,
        roots: &std::collections::BTreeSet<PathBuf>,
    ) -> anyhow::Result<()> {
        for (path, claim) in &self.claims {
            if claim.directory || !roots.iter().any(|root| claim.owner.starts_with(root)) {
                continue;
            }
            match fs::remove_file(output.join(path)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// Reconcile a dedicated generated snapshot against the current plan.
    /// Asset directories are opaque for now; shared assets are pruned by a
    /// full build, not by guessing image references on partial builds.
    pub fn reconcile(&self, output: &Path) -> anyhow::Result<()> {
        self.reconcile_dir(output, Path::new(""))?;
        for (path, claim) in &self.claims {
            validate_existing_path(output, path, claim.directory)?;
            if !claim.directory && !output.join(path).is_file() {
                bail!(
                    "missing expected output {} (run build --all to rebuild a complete snapshot)",
                    path.display()
                );
            }
        }
        Ok(())
    }

    fn reconcile_dir(&self, output: &Path, relative: &Path) -> anyhow::Result<()> {
        for entry in fs::read_dir(output.join(relative))? {
            let entry = entry?;
            let path = relative.join(entry.file_name());
            let kind = entry.file_type()?;
            if kind.is_symlink() || (!kind.is_file() && !kind.is_dir()) {
                bail!("unexpected file type in staged output: {}", path.display());
            }
            if let Some(claim) = self.claims.get(&path) {
                if kind.is_dir() != claim.directory {
                    bail!("unexpected file type in staged output: {}", path.display());
                }
                // Check opaque assets for special files without pruning them.
                if claim.directory {
                    validate_asset_tree(&entry.path())?;
                }
            } else if kind.is_dir()
                && self
                    .claims
                    .keys()
                    .any(|expected| expected.starts_with(&path))
            {
                self.reconcile_dir(output, &path)?;
            } else if kind.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    /// Fingerprint all claimed outputs belonging to one slide root. Missing
    /// required files invalidate the entry. Image directories may be absent
    /// when optimized shared assets are used.
    pub fn slide_output_digest(
        &self,
        output: &Path,
        root: &Path,
    ) -> anyhow::Result<Option<String>> {
        use crate::fingerprint::{field, tree_digest};
        let mut hash = blake3::Hasher::new();
        for (path, claim) in &self.claims {
            if !claim.owner.starts_with(root) {
                continue;
            }
            let absolute = output.join(path);
            if !claim.directory && !absolute.is_file() {
                return Ok(None);
            }
            field(&mut hash, path.as_os_str().as_encoded_bytes());
            field(&mut hash, tree_digest(&absolute)?.as_bytes());
        }
        Ok(Some(hash.finalize().to_hex().to_string()))
    }

    pub fn retained_roots(&self) -> impl Iterator<Item = &std::ffi::OsStr> {
        self.claims.keys().filter_map(|path| path.iter().next())
    }
}

fn validate_relative(path: &Path) -> anyhow::Result<()> {
    let value = path.to_str().context("publication path must be UTF-8")?;
    if value.is_empty()
        || value
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || value
            .chars()
            .any(|c| c.is_control() || matches!(c, '\\' | ':' | '?' | '#' | '%'))
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        bail!("unsafe publication path: {value:?}");
    }
    Ok(())
}

pub fn validate_output_dir(project: &Project) -> anyhow::Result<PathBuf> {
    // The transaction journal and lock must not be redirected into the output.
    let state = project.root_dir.join(".slide-flow");
    match fs::symlink_metadata(&state) {
        Ok(meta) if !meta.is_dir() => bail!(
            "project state must be a real directory: {}",
            state.display()
        ),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    validate_output_location(&project.root_dir, &project.conf.output_dir)
}

/// The image cache remains outside the publication transaction. Do not allow
/// optimization or legacy cache cleanup to write into the live output tree.
pub fn validate_cache_location(project: &Project, output: &Path) -> anyhow::Result<()> {
    let configured = Path::new(&project.conf.images.cache_dir);
    let parts: Vec<_> = configured
        .components()
        .filter(|part| *part != Component::CurDir)
        .collect();
    if parts.is_empty()
        || parts
            .iter()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        bail!("images.cache_dir must be a project-relative directory for staged builds");
    }
    let mut cache = project.root_dir.clone();
    for part in parts {
        cache.push(part.as_os_str());
        match fs::symlink_metadata(&cache) {
            Ok(meta) if !meta.is_dir() => {
                bail!("image cache must be a real directory: {}", cache.display())
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    if cache.starts_with(output) || output.starts_with(&cache) {
        bail!("image cache overlaps published output: {}", cache.display());
    }
    for reserved in ["src", ".git", ".marp", "config.toml", "README.md"] {
        let path = project.root_dir.join(reserved);
        if cache.starts_with(&path) || path.starts_with(&cache) {
            bail!("image cache overlaps project data: {}", cache.display());
        }
    }
    let state = project.root_dir.join(".slide-flow");
    if cache.starts_with(&state) && !cache.starts_with(state.join("cache")) {
        bail!(
            "image cache overlaps local build state: {}",
            cache.display()
        );
    }
    Ok(())
}

pub(crate) fn validate_output_location(root: &Path, configured: &str) -> anyhow::Result<PathBuf> {
    let path = Path::new(configured);
    let parts: Vec<_> = path
        .components()
        .filter(|part| *part != Component::CurDir)
        .collect();
    if parts.is_empty()
        || parts
            .iter()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        bail!("output_dir must be a dedicated relative directory within the project");
    }
    let first = parts[0].as_os_str();
    if [
        "src",
        ".git",
        ".slide-flow",
        ".marp",
        "config.toml",
        "README.md",
    ]
    .iter()
    .any(|reserved| first == std::ffi::OsStr::new(reserved))
    {
        bail!("output_dir overlaps project data: {}", path.display());
    }
    if parts.iter().any(|part| {
        part.as_os_str()
            .to_string_lossy()
            .starts_with(".slide-flow-")
    }) {
        bail!(
            "output_dir uses a reserved transaction path: {}",
            path.display()
        );
    }
    let mut current = root.to_path_buf();
    for part in parts {
        current.push(part.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(meta) if !meta.is_dir() => bail!(
                "output directory is not a real directory: {}",
                current.display()
            ),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(current)
}

fn validate_asset_tree(dir: &Path) -> anyhow::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            validate_asset_tree(&entry.path())?;
        } else if !kind.is_file() {
            bail!("unexpected asset file type: {}", entry.path().display());
        }
    }
    Ok(())
}

fn validate_existing_path(root: &Path, relative: &Path, directory: bool) -> anyhow::Result<()> {
    let mut current = root.to_path_buf();
    let count = relative.components().count();
    for (index, part) in relative.components().enumerate() {
        current.push(part.as_os_str());
        let needs_directory = index + 1 < count || directory;
        match fs::symlink_metadata(&current) {
            Ok(meta)
                if (needs_directory && !meta.is_dir()) || (!needs_directory && !meta.is_file()) =>
            {
                bail!(
                    "unexpected file type at publication path: {}",
                    current.display()
                );
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::SlideType,
        subcommand::{add::add, init::init},
    };

    fn project_with_two(root: &Path) -> Project {
        init(root).unwrap();
        let project = Project::get(root.to_path_buf()).unwrap();
        add(&project, "first".to_string(), false, false, SlideType::Marp).unwrap();
        add(
            &project,
            "second".to_string(),
            false,
            false,
            SlideType::Marp,
        )
        .unwrap();
        Project::get(root.to_path_buf()).unwrap()
    }

    #[test]
    fn rejects_alias_collision_and_traversal() {
        let tmp = tempfile::tempdir().unwrap();
        let mut project = project_with_two(tmp.path());
        project.slides[0].conf.custom_path = Some(vec!["second".into()]);
        assert!(Publication::plan(&project).is_err());
        project.slides[0].conf.custom_path = Some(vec!["../outside".into()]);
        assert!(Publication::plan(&project).is_err());
    }

    #[test]
    fn canonical_version_collision_is_detected() {
        let tmp = tempfile::tempdir().unwrap();
        let mut project = project_with_two(tmp.path());
        project.conf.build.path_strategy = PathStrategy::CanonicalWithRedirects;
        project.slides[1].conf.custom_path = Some(vec!["first/v1".into()]);
        assert!(Publication::plan(&project).is_err());
    }

    #[test]
    fn nested_alias_retains_top_level_and_draft_is_excluded() {
        let tmp = tempfile::tempdir().unwrap();
        let mut project = project_with_two(tmp.path());
        project.slides[0].conf.custom_path = Some(vec!["talks/first".into()]);
        project.slides[1].conf.draft = Some(true);
        let plan = Publication::plan(&project).unwrap();
        assert!(plan.retained_roots().any(|root| root == "talks"));
        assert!(!plan.retained_roots().any(|root| root == "second"));
    }

    #[test]
    fn rejects_output_overlapping_source() {
        let tmp = tempfile::tempdir().unwrap();
        let mut project = project_with_two(tmp.path());
        project.conf.output_dir = "src/generated".into();
        assert!(Publication::plan(&project).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_output_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let project = project_with_two(tmp.path());
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("output")).unwrap();
        std::os::unix::fs::symlink(outside.path(), tmp.path().join("output/first")).unwrap();
        assert!(Publication::plan(&project).is_err());
    }
}

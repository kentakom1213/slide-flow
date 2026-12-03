use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context};

use crate::{
    config::{PathStrategy, ProjectConf, SlideConf},
    slide::Slide,
};

/// project information
#[derive(Debug)]
pub struct Project {
    /// directory stores `config.toml`
    pub root_dir: PathBuf,
    /// project configuration
    pub conf: ProjectConf,
    /// list of slides
    pub slides: Vec<Slide>,
}

impl Project {
    /// create a new project
    pub fn get(root_dir: PathBuf) -> anyhow::Result<Self> {
        // read project configuration
        let conf_path = root_dir.join("config.toml");
        let Ok(conf_str) = std::fs::read_to_string(&conf_path) else {
            bail!(
                "The project config file does not exist: {}",
                conf_path.to_string_lossy()
            );
        };
        let conf: ProjectConf = toml::from_str(&conf_str)?;
        // get slide list
        let slides = Self::get_slide_list(&root_dir)?;

        Ok(Self {
            root_dir,
            conf,
            slides,
        })
    }

    /// get slide list
    fn get_slide_list(root_dir: &Path) -> anyhow::Result<Vec<Slide>> {
        let mut slides = Vec::new();
        for entry in fs::read_dir(root_dir.join("src"))? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_symlink() && path.is_dir() {
                bail!(
                    "symlinked slide directory is not supported: {}",
                    path.display()
                );
            }
            if !kind.is_dir() {
                continue;
            }
            // Only slide.toml marks a managed slide. Standalone Marp/Ipe
            // experiments and other unmanaged directories are not published.
            let conf_path = path.join("slide.toml");
            match fs::symlink_metadata(&conf_path) {
                Ok(_) => slides.push(Self::get_slide_inner(root_dir, &path)?),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if path.join("slide.md").is_file() || path.join("slide.ipe").is_file() {
                        log::warn!("Skipping slide without slide.toml: {}", path.display());
                    }
                }
                Err(e) => {
                    return Err(e)
                        .with_context(|| format!("cannot inspect {}", conf_path.display()))
                }
            }
        }
        slides.sort_by(|a, b| a.dir.cmp(&b.dir));

        Ok(slides)
    }

    /// get slide list
    fn get_slide_inner(root_dir: &Path, dir: &Path) -> anyhow::Result<Slide> {
        // directory name
        let dir = if dir.is_absolute() {
            dir.to_path_buf()
        } else {
            root_dir.join(dir)
        };
        // path to config file
        let conf_path = dir.join("slide.toml");
        // read config file
        let conf_str = fs::read_to_string(&conf_path)
            .with_context(|| format!("cannot read slide config {}", conf_path.display()))?;
        let conf: SlideConf = toml::from_str(&conf_str)
            .with_context(|| format!("invalid slide config {}", conf_path.display()))?;

        Ok(Slide { dir, conf })
    }

    /// get config files for all slides
    pub fn get_slide_conf_list(&self) -> Vec<SlideConf> {
        self.slides.iter().map(|slide| slide.conf.clone()).collect()
    }

    /// get specific slide
    pub fn get_slide(&self, dir: &Path) -> anyhow::Result<Slide> {
        if let Ok(slide) = Self::get_slide_inner(&self.root_dir, dir) {
            return Ok(slide);
        }

        // support versioned source alias like `src/<slide>_v2`
        if let Some((base, version)) = split_versioned_alias(dir) {
            let base_dir = dir.with_file_name(base);
            if let Ok(slide) = Self::get_slide_inner(&self.root_dir, &base_dir) {
                if slide.conf.version == version {
                    return Ok(slide);
                }
            }

            let archived_dir = base_dir.join(format!("v{version}"));
            if let Ok(slide) = Self::get_slide_inner(&self.root_dir, &archived_dir) {
                return Ok(slide);
            }
        }

        Self::get_slide_inner(&self.root_dir, dir)
    }

    pub fn get_slide_by_index(&self, index: usize) -> anyhow::Result<Slide> {
        self.slides
            .get(index)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("The slide number is out of range: {}", index + 1))
    }

    pub fn get_slide_root(&self, dir: &Path) -> anyhow::Result<Slide> {
        let slide = self.get_slide(dir)?;
        let root_dir = root_slide_dir(&slide.dir);
        Self::get_slide_inner(&self.root_dir, &root_dir)
    }

    pub fn path_strategy(&self, slide: &Slide) -> PathStrategy {
        slide
            .conf
            .path_strategy
            .unwrap_or(self.conf.build.path_strategy)
    }

    /// get archived versions of a slide (src/<slide>/v*)
    pub fn get_archived_slides(&self, slide: &Slide) -> anyhow::Result<Vec<Slide>> {
        let mut archived = Vec::new();
        for entry in fs::read_dir(&slide.dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(number) = name.to_str().and_then(|s| s.strip_prefix('v')) else {
                continue;
            };
            if number.is_empty() || !number.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                bail!(
                    "symlinked archive is not supported: {}",
                    entry.path().display()
                );
            }
            if !kind.is_dir() {
                continue;
            }
            let version: u8 = number
                .parse()
                .with_context(|| format!("invalid archive directory {}", entry.path().display()))?;
            let item = Self::get_slide_inner(&self.root_dir, &entry.path())?;
            if version == 0
                || version >= slide.conf.version
                || item.conf.version != version
                || number != version.to_string()
            {
                bail!(
                    "invalid archived version: {} (config version {}, latest version {})",
                    item.dir.display(),
                    item.conf.version,
                    slide.conf.version
                );
            }
            archived.push(item);
        }
        archived.sort_by_key(|slide| slide.conf.version);

        Ok(archived)
    }
}

fn split_versioned_alias(path: &Path) -> Option<(String, u8)> {
    let file_name = path.file_name()?.to_str()?;
    let (base, version) = file_name.rsplit_once("_v")?;
    let version: u8 = version.parse().ok()?;
    if base.is_empty() {
        return None;
    }
    Some((base.to_string(), version))
}

fn root_slide_dir(dir: &Path) -> PathBuf {
    let Some(file_name) = dir.file_name().and_then(|s| s.to_str()) else {
        return dir.to_path_buf();
    };

    if file_name.starts_with('v') && file_name[1..].chars().all(|c| c.is_ascii_digit()) {
        return dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| dir.to_path_buf());
    }

    dir.to_path_buf()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::{
        config::SlideType,
        subcommand::{add::add, init::init, version::bump},
    };

    use super::Project;

    #[test]
    fn test_get_slide_list_ignores_non_directory_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        init(root).unwrap();
        std::fs::write(root.join("src/.DS_Store"), "").unwrap();

        let project = Project::get(root.to_path_buf()).unwrap();
        assert_eq!(project.slides.len(), 0);
    }

    #[test]
    fn unmanaged_slide_sources_without_config_are_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        init(tmp.path()).unwrap();
        for (name, source) in [("ipe-test", "slide.ipe"), ("marp-test", "slide.md")] {
            let dir = tmp.path().join("src").join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join(source), "test source").unwrap();
        }
        let project = Project::get(tmp.path().to_path_buf()).unwrap();
        assert!(project.slides.is_empty());
    }

    #[test]
    fn malformed_slide_config_is_not_silently_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        init(tmp.path()).unwrap();
        let dir = tmp.path().join("src/broken");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("slide.toml"), "not valid toml").unwrap();
        assert!(Project::get(tmp.path().to_path_buf())
            .unwrap_err()
            .to_string()
            .contains("broken"));
    }

    #[test]
    fn malformed_archive_is_not_silently_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        init(tmp.path()).unwrap();
        let project = Project::get(tmp.path().to_path_buf()).unwrap();
        add(&project, "intro".to_string(), false, false, SlideType::Marp).unwrap();
        let project = Project::get(tmp.path().to_path_buf()).unwrap();
        bump(&project, "src/intro".into()).unwrap();
        std::fs::write(tmp.path().join("src/intro/v1/slide.toml"), "broken").unwrap();
        let project = Project::get(tmp.path().to_path_buf()).unwrap();
        assert!(project.get_archived_slides(&project.slides[0]).is_err());
    }

    #[test]
    fn test_get_slide_accepts_versioned_alias() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        init(root).unwrap();
        let project = Project::get(root.to_path_buf()).unwrap();
        add(&project, "intro".to_string(), false, false, SlideType::Marp).unwrap();
        bump(
            &Project::get(root.to_path_buf()).unwrap(),
            "src/intro".into(),
        )
        .unwrap();

        let project = Project::get(root.to_path_buf()).unwrap();
        let latest = project
            .get_slide(std::path::Path::new("src/intro_v2"))
            .unwrap();
        assert_eq!(latest.conf.version, 2);

        let archived = project
            .get_slide(std::path::Path::new("src/intro_v1"))
            .unwrap();
        assert_eq!(archived.conf.version, 1);
        assert!(archived.dir.to_string_lossy().ends_with("src/intro/v1"));
    }

    #[test]
    fn test_get_slide_root_resolves_archived_version_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        init(root).unwrap();
        let project = Project::get(root.to_path_buf()).unwrap();
        add(&project, "intro".to_string(), false, false, SlideType::Marp).unwrap();
        bump(
            &Project::get(root.to_path_buf()).unwrap(),
            "src/intro".into(),
        )
        .unwrap();

        let project = Project::get(root.to_path_buf()).unwrap();
        let slide = project.get_slide_root(Path::new("src/intro/v1")).unwrap();

        assert_eq!(slide.conf.version, 2);
        assert!(slide.dir.to_string_lossy().ends_with("src/intro"));
    }
}

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{anyhow, bail, Context};
use regex::{Captures, Regex};

use crate::{
    config::{ImageOptimizeMode, ImagesConf},
    fingerprint::{field, file_digest, tool_identity},
    project::Project,
    slide::Slide,
};

#[derive(Debug, Clone)]
pub struct OptimizeOptions {
    pub dry_run: bool,
    pub force: bool,
}

pub enum ImageRewriteMode {
    CacheRelativeToMarkdown,
    PublicAssets { base_dir: PathBuf },
}

#[derive(Debug, Clone)]
pub struct ImageRef {
    original: String,
    path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct OptimizedImage {
    original: String,
    source_path: PathBuf,
    cache_path: PathBuf,
    optimized: bool,
    cached: bool,
}

#[derive(Debug, Clone, Default)]
pub struct OptimizeReport {
    pub images: Vec<OptimizedImage>,
    pub dry_run: bool,
}

impl OptimizeReport {
    pub fn is_empty(&self) -> bool {
        self.images.is_empty()
    }

    pub fn log(&self, slide: &Slide) {
        if self.is_empty() {
            log::info!(
                "optimize images: {} ... no images",
                slide.dir.to_string_lossy()
            );
            return;
        }

        let optimized = self.images.iter().filter(|image| image.optimized).count();
        let cached = self.images.iter().filter(|image| image.cached).count();
        log::info!(
            "optimize images: {} ... {} image(s), {} optimized, {} cached",
            slide.dir.to_string_lossy(),
            self.images.len(),
            optimized,
            cached
        );
    }
}

impl OptimizedImage {
    pub fn cache_path(&self) -> &Path {
        &self.cache_path
    }

    /// Public identity is the actual optimized content.
    pub fn public_name(&self) -> anyhow::Result<String> {
        let extension = self
            .cache_path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("");
        let digest = file_digest(&self.cache_path)?;
        Ok(if extension.is_empty() {
            digest
        } else {
            format!("{digest}.{extension}")
        })
    }
}

pub fn optimize_slide_images(
    project: &Project,
    slide: &Slide,
    options: &OptimizeOptions,
) -> anyhow::Result<OptimizeReport> {
    let markdown_path = slide.dir.join("slide.md");
    let contents = fs::read_to_string(&markdown_path)?;
    let refs = collect_image_refs(slide, &contents)?;
    optimize_image_refs(project, slide, refs, options)
}

pub fn prepare_optimized_markdown(
    project: &Project,
    slide: &Slide,
    contents: &str,
    options: &OptimizeOptions,
    rewrite_mode: ImageRewriteMode,
) -> anyhow::Result<(String, OptimizeReport)> {
    if !project.conf.images.enabled {
        return Ok((contents.to_string(), OptimizeReport::default()));
    }

    let refs = collect_image_refs(slide, contents)?;
    let report = optimize_image_refs(project, slide, refs, options)?;
    let rewritten = rewrite_image_refs(contents, &slide.dir, &report.images, rewrite_mode)?;

    Ok((rewritten, report))
}

pub fn clean_image_cache(project: &Project) -> anyhow::Result<PathBuf> {
    let cache_dir = project.root_dir.join(&project.conf.images.cache_dir);
    let public_images_dir = project
        .root_dir
        .join(&project.conf.output_dir)
        .join("images");

    if cache_dir == public_images_dir || cache_dir.starts_with(&public_images_dir) {
        bail!(
            "refusing to remove public image output directory as cache: {}",
            cache_dir.to_string_lossy()
        );
    }

    if cache_dir.exists() {
        fs::remove_dir_all(&cache_dir)?;
    }

    Ok(cache_dir)
}

fn collect_image_refs(slide: &Slide, contents: &str) -> anyhow::Result<Vec<ImageRef>> {
    let markdown = Regex::new(r#"!\[[^\]]*\]\((?P<url>[^)\s]+)(?:\s+"[^"]*")?\)"#)?;
    let html = Regex::new(r#"<img\b[^>]*\bsrc=["'](?P<url>[^"']+)["'][^>]*>"#)?;
    let mut refs = Vec::new();

    for caps in markdown.captures_iter(contents) {
        push_image_ref(slide, &mut refs, &caps)?;
    }
    for caps in html.captures_iter(contents) {
        push_image_ref(slide, &mut refs, &caps)?;
    }

    refs.sort_by(|a, b| a.original.cmp(&b.original));
    refs.dedup_by(|a, b| a.original == b.original);
    Ok(refs)
}

fn push_image_ref(slide: &Slide, refs: &mut Vec<ImageRef>, caps: &Captures) -> anyhow::Result<()> {
    let Some(url) = caps.name("url").map(|m| m.as_str()) else {
        return Ok(());
    };

    if should_skip_url(url) {
        return Ok(());
    }

    let path_part = url.split(['?', '#']).next().unwrap_or(url);
    let path = slide.dir.join(path_part);
    if !path.exists() || !path.is_file() {
        return Ok(());
    }

    refs.push(ImageRef {
        original: url.to_string(),
        path,
    });

    Ok(())
}

fn should_skip_url(url: &str) -> bool {
    url.starts_with("http://")
        || url.starts_with("https://")
        || url.starts_with("data:")
        || url.starts_with('/')
        || url.starts_with('#')
}

fn optimize_image_refs(
    project: &Project,
    slide: &Slide,
    refs: Vec<ImageRef>,
    options: &OptimizeOptions,
) -> anyhow::Result<OptimizeReport> {
    let cache_dir = project.root_dir.join(&project.conf.images.cache_dir);
    if !options.dry_run {
        fs::create_dir_all(&cache_dir)?;
    }

    let mut images = Vec::new();
    let mut tools: BTreeMap<String, String> = BTreeMap::new();
    for image_ref in refs {
        let extension = image_ref
            .path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let conf = &project.conf.images;
        let tool = match extension.as_str() {
            "png" if conf.png.enabled => Some(&conf.png.tool),
            "jpg" | "jpeg" if conf.jpeg.enabled => Some(&conf.jpeg.tool),
            "svg" if conf.svg.enabled => Some(&conf.svg.tool),
            _ => None,
        };
        let identity = if let Some(tool) = tool {
            if !tools.contains_key(tool) {
                tools.insert(tool.clone(), tool_identity(&project.root_dir, tool)?);
            }
            tools.get(tool).map(String::as_str).unwrap_or("")
        } else {
            ""
        };
        let cache_path = cache_dir.join(format!(
            "{}.{}",
            cache_key(&image_ref.path, conf, &extension, identity)?,
            extension
        ));

        let cached = cache_path.exists() && !options.force;
        let mut optimized = false;

        if !cached && !options.dry_run {
            // Never expose a partially written cache entry after a failed
            // optimizer or interruption. Preserve the real image extension.
            let temporary = cache_dir.join(format!(".tmp-{}.{}", uuid::Uuid::new_v4(), extension));
            let result = (|| -> anyhow::Result<bool> {
                let optimized = optimize_one(conf, &image_ref.path, &temporary)?;
                fs::rename(&temporary, &cache_path)?;
                Ok(optimized)
            })();
            if result.is_err() {
                let _ = fs::remove_file(&temporary);
            }
            optimized = result.with_context(|| image_ref.path.display().to_string())?;
        }

        images.push(OptimizedImage {
            original: image_ref.original,
            source_path: image_ref.path,
            cache_path,
            optimized,
            cached,
        });
    }

    let report = OptimizeReport {
        images,
        dry_run: options.dry_run,
    };
    report.log(slide);
    Ok(report)
}

fn cache_key(
    path: &Path,
    conf: &ImagesConf,
    extension: &str,
    tool: &str,
) -> anyhow::Result<String> {
    let mut hash = blake3::Hasher::new();
    field(&mut hash, b"slide-flow-image-v3");
    // Raster images are self-contained. Keep other formats path-scoped
    // because external references or tool behavior can be location-dependent.
    if !matches!(extension, "png" | "jpg" | "jpeg" | "webp" | "gif") {
        field(
            &mut hash,
            path.canonicalize()?.as_os_str().as_encoded_bytes(),
        );
    }
    field(&mut hash, file_digest(path)?.as_bytes());
    field(&mut hash, extension.as_bytes());
    field(&mut hash, toml::to_string(conf)?.as_bytes());
    field(&mut hash, tool.as_bytes());
    Ok(hash.finalize().to_hex().to_string())
}

fn optimize_one(conf: &ImagesConf, input: &Path, output: &Path) -> anyhow::Result<bool> {
    let extension = input
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    match extension.as_str() {
        "png" if conf.png.enabled => run_oxipng(conf, input, output),
        "jpg" | "jpeg" if conf.jpeg.enabled => run_jpegoptim(conf, input, output),
        "svg" if conf.svg.enabled => run_svgo(conf, input, output),
        _ => {
            fs::copy(input, output)?;
            Ok(false)
        }
    }
}

fn run_oxipng(conf: &ImagesConf, input: &Path, output: &Path) -> anyhow::Result<bool> {
    if !command_exists(&conf.png.tool) {
        return missing_tool(conf, &conf.png.tool, input, output);
    }

    let mut cmd = Command::new(&conf.png.tool);
    cmd.arg("-o")
        .arg(conf.png.level.to_string())
        .arg("--out")
        .arg(output);

    if conf.strip_metadata {
        cmd.arg("--strip").arg("safe");
    }

    cmd.arg(input);
    run_optimizer(cmd)?;
    Ok(true)
}

fn run_jpegoptim(conf: &ImagesConf, input: &Path, output: &Path) -> anyhow::Result<bool> {
    if !command_exists(&conf.jpeg.tool) {
        return missing_tool(conf, &conf.jpeg.tool, input, output);
    }

    fs::copy(input, output)?;

    let mut cmd = Command::new(&conf.jpeg.tool);
    if conf.strip_metadata {
        cmd.arg("--strip-all");
    }
    if conf.mode == ImageOptimizeMode::Lossy {
        cmd.arg(format!("--max={}", conf.jpeg.quality));
    }
    cmd.arg(output);
    run_optimizer(cmd)?;
    Ok(true)
}

fn run_svgo(conf: &ImagesConf, input: &Path, output: &Path) -> anyhow::Result<bool> {
    if !command_exists(&conf.svg.tool) {
        return missing_tool(conf, &conf.svg.tool, input, output);
    }

    let mut cmd = Command::new(&conf.svg.tool);
    cmd.arg(input).arg("-o").arg(output);
    run_optimizer(cmd)?;
    Ok(true)
}

fn missing_tool(
    conf: &ImagesConf,
    tool: &str,
    input: &Path,
    output: &Path,
) -> anyhow::Result<bool> {
    if conf.fail_on_missing_tool {
        return Err(anyhow!("image optimizer is missing: {tool}"));
    }

    log::warn!(
        "image optimizer is missing: {}; copy without optimization: {}",
        tool,
        input.to_string_lossy()
    );
    fs::copy(input, output)?;
    Ok(false)
}

fn command_exists(command: &str) -> bool {
    Command::new(command)
        .arg("--version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn run_optimizer(mut command: Command) -> anyhow::Result<()> {
    let output = command.output()?;
    if output.status.success() {
        return Ok(());
    }

    Err(anyhow!(
        "optimizer failed: {}",
        String::from_utf8_lossy(&output.stderr)
    ))
}

fn rewrite_image_refs(
    contents: &str,
    markdown_dir: &Path,
    images: &[OptimizedImage],
    rewrite_mode: ImageRewriteMode,
) -> anyhow::Result<String> {
    let mut rewritten = contents.to_string();

    for image in images {
        let relative = match &rewrite_mode {
            ImageRewriteMode::CacheRelativeToMarkdown => {
                relative_path(markdown_dir, &image.cache_path)
            }
            ImageRewriteMode::PublicAssets { base_dir } => base_dir.join(image.public_name()?),
        };
        let replacement = preserve_suffix(&image.original, &relative);
        rewritten = rewritten.replace(&image.original, &replacement);
    }

    Ok(rewritten)
}

fn preserve_suffix(original: &str, replacement_path: &Path) -> String {
    let suffix = original
        .find(['?', '#'])
        .map(|index| &original[index..])
        .unwrap_or_default();

    format!("{}{}", replacement_path.to_string_lossy(), suffix)
}

pub fn relative_path(from_dir: &Path, to_path: &Path) -> PathBuf {
    let from_components: Vec<_> = from_dir.components().collect();
    let to_components: Vec<_> = to_path.components().collect();
    let common_len = from_components
        .iter()
        .zip(to_components.iter())
        .take_while(|(a, b)| a == b)
        .count();

    let mut relative = PathBuf::new();
    for _ in common_len..from_components.len() {
        relative.push("..");
    }
    for component in &to_components[common_len..] {
        relative.push(component.as_os_str());
    }

    if relative.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        relative
    }
}

/// Reconcile only the reserved generated optimized-image directory.
/// The caller must supply the complete inventory for the staged snapshot.
pub fn reconcile_public_assets(output: &Path, assets: &BTreeSet<String>) -> anyhow::Result<()> {
    let dir = output.join("images/optimized");
    for name in assets {
        let path = Path::new(name);
        if path.components().count() != 1 || path.file_name() != Some(path.as_os_str()) {
            bail!("invalid public asset name: {name}");
        }
        let file = dir.join(name);
        if !fs::symlink_metadata(&file)?.is_file() {
            bail!("missing public asset: {}", file.display());
        }
        let digest = file_digest(&file)?;
        if file.file_stem().and_then(|stem| stem.to_str()) != Some(digest.as_str()) {
            bail!(
                "public asset content does not match its name: {}",
                file.display()
            );
        }
    }
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if !entry.file_type()?.is_file() {
            bail!(
                "unexpected entry in optimized asset directory: {}",
                entry.path().display()
            );
        }
        if !name.to_str().is_some_and(|name| assets.contains(name)) {
            fs::remove_file(entry.path())?;
            log::info!(
                "removed unreferenced optimized asset: {}",
                entry.path().display()
            );
        }
    }
    Ok(())
}

pub fn print_report(report: &OptimizeReport, project: &Project) {
    if report.is_empty() {
        println!("No images found.");
        return;
    }

    for image in &report.images {
        let action = if image.cached {
            "cached"
        } else if report.dry_run {
            "would optimize"
        } else if image.optimized {
            "optimized"
        } else {
            "copied"
        };
        println!(
            "{} -> {} ({action})",
            display_path(project, &image.source_path),
            display_path(project, &image.cache_path)
        );
    }
}

fn display_path(project: &Project, path: &Path) -> String {
    path.strip_prefix(&project.root_dir)
        .unwrap_or(path)
        .to_string_lossy()
        .to_string()
}

#[cfg(test)]
mod tests {
    use crate::{
        config::{ImagesConf, ProjectConf},
        project::Project,
    };

    use super::clean_image_cache;

    #[test]
    fn clean_image_cache_refuses_public_optimized_images() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let public_image = root
            .join("output")
            .join("images")
            .join("optimized")
            .join("example.png");
        std::fs::create_dir_all(public_image.parent().unwrap()).unwrap();
        std::fs::write(&public_image, "fake").unwrap();

        let conf = ProjectConf {
            output_dir: "output".to_string(),
            images: ImagesConf {
                cache_dir: "output/images/optimized".to_string(),
                ..ImagesConf::default()
            },
            ..ProjectConf::default()
        };
        let project = Project {
            root_dir: root.to_path_buf(),
            conf,
            slides: vec![],
        };

        let error = clean_image_cache(&project).unwrap_err();

        assert!(error
            .to_string()
            .contains("refusing to remove public image output directory"));
        assert!(public_image.exists());
    }
}

#[cfg(test)]
mod cache_fingerprint_tests {
    use super::*;

    #[test]
    fn same_size_image_change_invalidates_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let image = tmp.path().join("test.png");
        let conf = ImagesConf::default();
        fs::write(&image, b"abc").unwrap();
        let first = cache_key(&image, &conf, "png", "optimizer-v1").unwrap();
        fs::write(&image, b"def").unwrap();
        let second = cache_key(&image, &conf, "png", "optimizer-v1").unwrap();
        assert_ne!(first, second);
        assert_ne!(
            second,
            cache_key(&image, &conf, "png", "optimizer-v2").unwrap()
        );
    }
}

#[cfg(test)]
mod shared_asset_tests {
    use super::*;

    #[test]
    fn identical_raster_inputs_share_cache_key() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a.png");
        let b = tmp.path().join("b.png");
        fs::write(&a, b"same").unwrap();
        fs::write(&b, b"same").unwrap();
        let conf = ImagesConf::default();
        assert_eq!(
            cache_key(&a, &conf, "png", "optimizer").unwrap(),
            cache_key(&b, &conf, "png", "optimizer").unwrap()
        );
        assert_ne!(
            cache_key(&a, &conf, "svg", "optimizer").unwrap(),
            cache_key(&b, &conf, "svg", "optimizer").unwrap()
        );
    }

    #[test]
    fn reconcile_removes_only_unreferenced_public_assets() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("images/optimized");
        fs::create_dir_all(&dir).unwrap();
        let digest = blake3::hash(b"keep").to_hex().to_string();
        let name = format!("{digest}.png");
        fs::write(dir.join(&name), b"keep").unwrap();
        fs::write(dir.join("old.png"), b"old").unwrap();
        let assets = BTreeSet::from([name.clone()]);
        reconcile_public_assets(tmp.path(), &assets).unwrap();
        assert!(dir.join(&name).is_file());
        assert!(!dir.join("old.png").exists());
    }
}

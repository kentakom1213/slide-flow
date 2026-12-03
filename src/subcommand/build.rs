//! build slides locally

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use colored::Colorize;
use tokio::{process::Command, sync::Semaphore, task::JoinSet};

use super::workspace::{BuildSession, Interrupt, TempInput};

use crate::{
    config::{ImagesConf, PathStrategy, SlideConf},
    images::{
        optimize_slide_images, prepare_optimized_markdown, relative_path, ImageRewriteMode,
        OptimizeOptions, OptimizeReport,
    },
    path::{legacy_file_stems, PublishPlan},
    project::Project,
    slide::Slide,
};

/// build commands and their information
pub enum BuildCommand {
    /// build command for PDF
    PDF {
        /// target directory
        dir: PathBuf,
        /// build command
        command: Command,
        /// slide configuration
        conf: SlideConf,
        /// shared temporary Marp input, kept alive until all consumers finish
        temp_input: Option<Arc<TempInput>>,
    },
    /// build command for HTML
    HTML {
        /// target directory
        dir: PathBuf,
        /// build command
        command: Command,
        /// slide configuration
        conf: SlideConf,
        /// shared temporary Marp input, kept alive until all consumers finish
        temp_input: Option<Arc<TempInput>>,
    },
    /// build command for OGP image
    OGPImage {
        /// target directory
        dir: PathBuf,
        /// build command
        command: Command,
        /// slide configuration
        conf: SlideConf,
        /// shared temporary Marp input, kept alive until all consumers finish
        temp_input: Option<Arc<TempInput>>,
    },
    /// Render once, then copy the completed artifact to equivalent URLs.
    RenderAndCopy {
        dir: PathBuf,
        command: Command,
        conf: SlideConf,
        temp_input: Option<Arc<TempInput>>,
        build_type: &'static str,
        source: PathBuf,
        destinations: Vec<PathBuf>,
    },
}

/// Run build commands without a project lock (for library callers).
/// CLI builds use BuildSession to lock the project before preparing inputs.
pub fn build(
    commands: impl Iterator<Item = BuildCommand>,
    max_concurrent: usize,
) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    let mut interrupt = {
        let _enter = runtime.enter();
        Interrupt::new()?
    };
    runtime.block_on(execute(commands, max_concurrent, &mut interrupt))
}

impl BuildSession {
    pub fn run(
        &mut self,
        commands: impl Iterator<Item = BuildCommand>,
        max_concurrent: usize,
    ) -> anyhow::Result<()> {
        self.runtime
            .block_on(execute(commands, max_concurrent, &mut self.interrupt))
    }
}

async fn execute(
    commands: impl Iterator<Item = BuildCommand>,
    max_concurrent: usize,
    interrupt: &mut Interrupt,
) -> anyhow::Result<()> {
    if max_concurrent == 0 {
        anyhow::bail!("build concurrency must be at least 1");
    }
    let semaphore = Arc::new(Semaphore::new(max_concurrent));
    let mut tasks = JoinSet::new();

    for cmd in commands.filter(|cmd| match cmd {
        BuildCommand::HTML { conf, .. }
        | BuildCommand::PDF { conf, .. }
        | BuildCommand::OGPImage { conf, .. }
        | BuildCommand::RenderAndCopy { conf, .. } => !conf.draft.unwrap_or(false),
    }) {
        let (dir, build_type, command, temp_input, copies) = match cmd {
            BuildCommand::PDF {
                dir,
                command,
                temp_input,
                ..
            } => (dir, "PDF", command, temp_input, None),
            BuildCommand::HTML {
                dir,
                command,
                temp_input,
                ..
            } => (dir, "HTML", command, temp_input, None),
            BuildCommand::OGPImage {
                dir,
                command,
                temp_input,
                ..
            } => (dir, "OGP", command, temp_input, None),
            BuildCommand::RenderAndCopy {
                dir,
                command,
                temp_input,
                build_type,
                source,
                destinations,
                ..
            } => (
                dir,
                build_type,
                command,
                temp_input,
                Some((source, destinations)),
            ),
        };
        let semaphore = semaphore.clone();
        tasks.spawn(async move {
            // Keep the input alive while queued and while the subprocess runs.
            let _temp_input = temp_input;
            let _permit = semaphore.acquire_owned().await.unwrap();
            let command_debug = format!("{command:?}");
            let error = match run_command(command).await {
                Ok(output) if output.status.success() => {
                    let copied = match copies {
                        Some((source, destinations)) => {
                            copy_rendered_artifact(&source, &destinations)
                        }
                        None => Ok(()),
                    };
                    match copied {
                        Ok(()) => {
                            log::info!(
                                "build {}: {} ... {}",
                                build_type,
                                dir.display(),
                                "done".green()
                            );
                            return true;
                        }
                        Err(e) => format!("artifact copy failed: {e:#}"),
                    }
                }
                Ok(output) => format!(
                    "{}\n{}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim_end()
                ),
                Err(e) => e.to_string(),
            };
            log::error!(
                "build {}: {} ... {}",
                build_type,
                dir.display(),
                "failed".red()
            );
            log::error!("command: {}", command_debug);
            log::error!("error: {}", error);
            false
        });
    }

    let mut failures = 0;
    loop {
        tokio::select! {
            biased;
            _ = interrupt.wait() => {
                // Abort queued work and drop active subprocess guards before returning.
                tasks.abort_all();
                while tasks.join_next().await.is_some() {}
                anyhow::bail!("build interrupted");
            }
            result = tasks.join_next() => match result {
                Some(Ok(true)) => {}
                Some(Ok(false)) => failures += 1,
                Some(Err(e)) => {
                    log::error!("build task failed: {e}");
                    failures += 1;
                }
                None => break,
            }
        }
    }
    if failures > 0 {
        anyhow::bail!("{failures} build command(s) failed");
    }
    Ok(())
}

/// Copy only after a successful renderer invocation.
fn copy_rendered_artifact(source: &Path, destinations: &[PathBuf]) -> anyhow::Result<()> {
    if !fs::symlink_metadata(source)?.is_file() {
        anyhow::bail!(
            "renderer did not produce a regular file: {}",
            source.display()
        );
    }
    for destination in destinations {
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(source, destination)?;
    }
    Ok(())
}

/// Kill Marp on cancellation, including descendants in its process group on Unix.
async fn run_command(mut command: Command) -> std::io::Result<std::process::Output> {
    use std::process::Stdio;
    command
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    let child = command.spawn()?;
    #[cfg(unix)]
    let mut group = ProcessGroup(child.id());
    let result = child.wait_with_output().await;
    #[cfg(unix)]
    if result.as_ref().is_ok_and(|output| output.status.success()) {
        group.0 = None;
    }
    result
}

#[cfg(unix)]
struct ProcessGroup(Option<u32>);

#[cfg(unix)]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            // SAFETY: process_group(0) creates a separate group with the child's PID.
            // Signal the group on cancellation/failure, never the parent's group.
            unsafe {
                libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
            }
        }
    }
}

#[cfg(test)]
fn prepare_marp_input(
    project: &Project,
    slide: &Slide,
) -> anyhow::Result<(PathBuf, Option<Arc<TempInput>>)> {
    prepare_marp_input_with_options(
        project,
        slide,
        &OptimizeOptions {
            dry_run: false,
            force: false,
        },
        false,
        ImageRewriteMode::CacheRelativeToMarkdown,
        None,
    )
}

fn prepare_marp_input_with_options(
    project: &Project,
    slide: &Slide,
    optimize_options: &OptimizeOptions,
    optimize_images: bool,
    rewrite_mode: ImageRewriteMode,
    temp_dir: Option<&Path>,
) -> anyhow::Result<(PathBuf, Option<Arc<TempInput>>)> {
    let original_path = slide.dir.join("slide.md");
    let suffix = project.conf.template.suffix.trim_end();

    if suffix.is_empty() && (!optimize_images || !project.conf.images.enabled) {
        return Ok((original_path, None));
    }

    let mut contents = fs::read_to_string(&original_path)?;
    if optimize_images {
        contents =
            prepare_optimized_markdown(project, slide, &contents, optimize_options, rewrite_mode)?
                .0;
    }

    contents.push_str("\n\n");
    contents.push_str(suffix);
    contents.push('\n');

    let temp_dir = temp_dir.unwrap_or(&slide.dir);
    std::fs::create_dir_all(temp_dir)?;
    let temp_input = Arc::new(TempInput::create(temp_dir, contents.as_bytes())?);
    Ok((temp_input.path().to_path_buf(), Some(temp_input)))
}

/// generate file stems for output files
pub fn make_file_stems(slide: &Slide) -> Vec<String> {
    legacy_file_stems(slide)
}

/// append `_v<version>` to file stems and use them as published URLs
pub fn make_versioned_stems(slide: &Slide) -> Vec<String> {
    make_file_stems(slide)
        .into_iter()
        .map(|stem| format!("{stem}_v{}", slide.conf.version))
        .collect()
}

/// latest PDF aliases (`<stem>.pdf`) for current slide
pub fn make_latest_pdf_aliases(slide: &Slide) -> Vec<String> {
    make_file_stems(slide)
        .into_iter()
        .map(|stem| format!("{stem}.pdf"))
        .collect()
}

/// generate build commands for PDF
pub fn build_pdf_commands<'a>(
    project: &'a Project,
    slide: &'a Slide,
) -> anyhow::Result<Vec<BuildCommand>> {
    build_pdf_commands_with_options(
        project,
        slide,
        &OptimizeOptions {
            dry_run: false,
            force: false,
        },
        true,
    )
}

pub fn build_pdf_commands_with_options(
    project: &Project,
    slide: &Slide,
    optimize_options: &OptimizeOptions,
    optimize_images: bool,
) -> anyhow::Result<Vec<BuildCommand>> {
    let plan = PublishPlan::for_slide(project, slide);
    let output = project.root_dir.join(&project.conf.output_dir);
    let paths = plan
        .versioned_pdf_stems
        .iter()
        .map(|stem| output.join(stem).with_extension("pdf"))
        .collect();
    render_shared_artifact(
        project,
        slide,
        optimize_options,
        optimize_images,
        paths,
        "PDF",
    )
}

/// Render the versioned PDF once, then materialize all its latest aliases.
pub fn build_pdf_artifacts_with_options(
    project: &Project,
    slide: &Slide,
    optimize_options: &OptimizeOptions,
    optimize_images: bool,
) -> anyhow::Result<Vec<BuildCommand>> {
    let plan = PublishPlan::for_slide(project, slide);
    let output = project.root_dir.join(&project.conf.output_dir);
    let mut paths: Vec<_> = plan
        .versioned_pdf_stems
        .iter()
        .map(|stem| output.join(stem).with_extension("pdf"))
        .collect();
    paths.extend(plan.latest_pdf_aliases.iter().map(|name| output.join(name)));
    render_shared_artifact(
        project,
        slide,
        optimize_options,
        optimize_images,
        paths,
        "PDF",
    )
}

/// Generate build commands for latest PDF aliases (library compatibility).
pub fn build_pdf_latest_alias_commands(
    project: &Project,
    slide: &Slide,
) -> anyhow::Result<Vec<BuildCommand>> {
    build_pdf_latest_alias_commands_with_options(
        project,
        slide,
        &OptimizeOptions {
            dry_run: false,
            force: false,
        },
        true,
    )
}

pub fn build_pdf_latest_alias_commands_with_options(
    project: &Project,
    slide: &Slide,
    optimize_options: &OptimizeOptions,
    optimize_images: bool,
) -> anyhow::Result<Vec<BuildCommand>> {
    let output = project.root_dir.join(&project.conf.output_dir);
    let paths = PublishPlan::for_slide(project, slide)
        .latest_pdf_aliases
        .iter()
        .map(|name| output.join(name))
        .collect();
    render_shared_artifact(
        project,
        slide,
        optimize_options,
        optimize_images,
        paths,
        "PDF",
    )
}

fn render_shared_artifact(
    project: &Project,
    slide: &Slide,
    optimize_options: &OptimizeOptions,
    optimize_images: bool,
    paths: Vec<PathBuf>,
    build_type: &'static str,
) -> anyhow::Result<Vec<BuildCommand>> {
    let mut paths = paths.into_iter();
    let Some(source) = paths.next() else {
        return Ok(vec![]);
    };
    if let Some(parent) = source.parent() {
        fs::create_dir_all(parent)?;
    }
    let (input_path, temp_input) = prepare_marp_input_with_options(
        project,
        slide,
        optimize_options,
        optimize_images,
        ImageRewriteMode::CacheRelativeToMarkdown,
        None,
    )?;
    let mut command = Command::new(&project.conf.build.marp_binary);
    command
        .arg("--theme-set")
        .arg(&project.conf.build.theme_dir)
        .arg("--html")
        .arg("true")
        .arg("-o")
        .arg(&source);
    match build_type {
        "PDF" => {
            command.arg("--pdf");
        }
        "OGP" => {
            command.arg("--image").arg("png");
        }
        _ => anyhow::bail!("unsupported shared render type: {build_type}"),
    }
    command
        .arg("--allow-local-files")
        .arg("--title")
        .arg(&slide.conf.name)
        .arg("--author")
        .arg(&project.conf.author)
        .arg("--description")
        .arg(slide.conf.description.clone().unwrap_or_default())
        .arg(&input_path);

    Ok(vec![BuildCommand::RenderAndCopy {
        dir: slide.dir.clone(),
        command,
        conf: slide.conf.clone(),
        temp_input,
        build_type,
        source,
        destinations: paths.collect(),
    }])
}

/// generate build commands for HTML
pub fn build_html_commands<'a>(
    project: &'a Project,
    slide: &'a Slide,
) -> anyhow::Result<Vec<BuildCommand>> {
    build_html_commands_with_options(
        project,
        slide,
        &OptimizeOptions {
            dry_run: false,
            force: false,
        },
        true,
    )
}

pub fn build_html_commands_with_options<'a>(
    project: &'a Project,
    slide: &'a Slide,
    optimize_options: &OptimizeOptions,
    optimize_images: bool,
) -> anyhow::Result<Vec<BuildCommand>> {
    let output_paths = PublishPlan::for_slide(project, slide).html_paths;
    if output_paths.is_empty() {
        return Ok(vec![]);
    }

    let make_command = |output_stem: &str, input_path: &Path| {
        let mut cmd = Command::new(&project.conf.build.marp_binary);

        cmd.arg("--theme-set")
            .arg(&project.conf.build.theme_dir)
            .arg("--html")
            .arg("true")
            .arg("-o")
            .arg(
                project
                    .root_dir
                    .join(&project.conf.output_dir)
                    .join(&output_stem)
                    .join("index.html"),
            )
            .arg("--title")
            .arg(&slide.conf.name)
            .arg("--author")
            .arg(&project.conf.author)
            .arg("--description")
            .arg(slide.conf.description.clone().unwrap_or_default())
            .arg("--bespoke.osc=false")
            .arg(&input_path);

        cmd
    };

    output_paths
        .into_iter()
        .map(|path| {
            let output_root = project.root_dir.join(&project.conf.output_dir).join(&path);
            let rewrite_mode = if optimize_images && project.conf.images.enabled {
                let shared_images_dir = project
                    .root_dir
                    .join(&project.conf.output_dir)
                    .join(optimized_html_images_dir());
                ImageRewriteMode::PublicAssets {
                    base_dir: relative_path(&output_root, &shared_images_dir),
                }
            } else {
                ImageRewriteMode::CacheRelativeToMarkdown
            };
            let temp_dir = if optimize_images && project.conf.images.enabled {
                Some(output_root.as_path())
            } else {
                None
            };
            let (input_path, temp_input) = prepare_marp_input_with_options(
                project,
                slide,
                optimize_options,
                optimize_images,
                rewrite_mode,
                temp_dir,
            )?;

            Ok(BuildCommand::HTML {
                command: make_command(&path, &input_path),
                temp_input,
                conf: slide.conf.clone(),
                dir: slide.dir.clone(),
            })
        })
        .collect()
}

/// generate build commands for OGP images
pub fn build_ogp_image_commands<'a>(
    project: &'a Project,
    slide: &'a Slide,
) -> anyhow::Result<Vec<BuildCommand>> {
    build_ogp_image_commands_with_options(
        project,
        slide,
        &OptimizeOptions {
            dry_run: false,
            force: false,
        },
        true,
    )
}

pub fn build_ogp_image_commands_with_options(
    project: &Project,
    slide: &Slide,
    optimize_options: &OptimizeOptions,
    optimize_images: bool,
) -> anyhow::Result<Vec<BuildCommand>> {
    let output = project.root_dir.join(&project.conf.output_dir);
    let paths = PublishPlan::for_slide(project, slide)
        .ogp_image_paths
        .iter()
        .map(|path| output.join(path))
        .collect();
    render_shared_artifact(
        project,
        slide,
        optimize_options,
        optimize_images,
        paths,
        "OGP",
    )
}

/// copy ipe slide pdf to output directory
pub fn copy_ipe_pdf(
    project: &Project,
    slide: &Slide,
    include_latest_alias: bool,
) -> anyhow::Result<()> {
    if slide.conf.draft.unwrap_or(false) {
        return Ok(());
    }
    let source_pdf_path = slide.dir.join("slide.pdf");
    let output_dir = project
        .root_dir
        .join(&project.conf.output_dir)
        .to_path_buf();
    std::fs::create_dir_all(&output_dir)?;
    let plan = PublishPlan::for_slide(project, slide);

    for stem in plan.versioned_pdf_stems {
        let destination = output_dir.join(stem).with_extension("pdf");
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(&source_pdf_path, destination)?;
    }

    if include_latest_alias {
        for file_name in plan.latest_pdf_aliases {
            let destination = output_dir.join(file_name);
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(&source_pdf_path, destination)?;
        }
    }

    Ok(())
}

/// copy images to output directory
pub fn copy_images_html(project: &Project, slide: &Slide) -> anyhow::Result<()> {
    copy_images_html_with_options(project, slide, true)
}

pub fn copy_images_html_with_options(
    project: &Project,
    slide: &Slide,
    optimize_images: bool,
) -> anyhow::Result<()> {
    copy_images_and_collect_assets(project, slide, optimize_images).map(|_| ())
}

/// Return the shared public images materialized for this version.
pub fn copy_images_and_collect_assets(
    project: &Project,
    slide: &Slide,
    optimize_images: bool,
) -> anyhow::Result<BTreeSet<String>> {
    if slide.conf.draft.unwrap_or(false) {
        return Ok(BTreeSet::new());
    }
    let report = if optimize_images && project.conf.images.enabled {
        Some(optimize_slide_images(
            project,
            slide,
            &OptimizeOptions {
                dry_run: false,
                force: false,
            },
        )?)
    } else {
        None
    };

    let assets = if let Some(report) = &report {
        copy_optimized_images(project, report)?
    } else {
        BTreeSet::new()
    };

    for stem in PublishPlan::for_slide(project, slide).html_paths {
        let target_images_dir = project
            .root_dir
            .join(&project.conf.output_dir)
            .join(&stem)
            .join("images");

        if target_images_dir.exists() {
            std::fs::remove_dir_all(&target_images_dir)?;
        }

        let output_root = project.root_dir.join(&project.conf.output_dir).join(&stem);
        remove_legacy_html_image_cache(&output_root, &project.conf.images)?;

        if report.is_none() {
            std::fs::create_dir_all(&target_images_dir)?;
            copy_images(slide, &target_images_dir)?;
        }
    }

    Ok(assets)
}

pub fn write_alias_redirects(
    project: &Project,
    slide: &Slide,
    archived_slides: &[Slide],
) -> anyhow::Result<()> {
    let plan = PublishPlan::for_slide(project, slide);
    if plan.strategy != PathStrategy::CanonicalWithRedirects || slide.conf.draft.unwrap_or(false) {
        return Ok(());
    }

    write_redirect(
        project,
        &format!("{}/pdf/index.html", plan.canonical_stem),
        &absolute_url(
            project,
            &format!("{}_v{}.pdf", plan.canonical_stem, slide.conf.version),
        ),
        &absolute_url(project, &format!("{}/ogp.png", plan.canonical_stem)),
        slide,
    )?;

    for version in archived_slides.iter().chain(std::iter::once(slide)) {
        if version.conf.draft.unwrap_or(false) {
            continue;
        }

        write_redirect(
            project,
            &format!(
                "{}/pdf/v{}/index.html",
                plan.canonical_stem, version.conf.version
            ),
            &absolute_url(
                project,
                &format!("{}_v{}.pdf", plan.canonical_stem, version.conf.version),
            ),
            &absolute_url(
                project,
                &format!("{}/v{}/ogp.png", plan.canonical_stem, version.conf.version),
            ),
            &version,
        )?;
    }

    for alias in &plan.alias_stems {
        write_redirect(
            project,
            &format!("{alias}/index.html"),
            &absolute_url(project, &format!("{}/", plan.canonical_stem)),
            &absolute_url(project, &format!("{}/ogp.png", plan.canonical_stem)),
            slide,
        )?;

        write_redirect(
            project,
            &format!("{alias}/pdf/index.html"),
            &absolute_url(
                project,
                &format!("{}_v{}.pdf", plan.canonical_stem, slide.conf.version),
            ),
            &absolute_url(project, &format!("{}/ogp.png", plan.canonical_stem)),
            slide,
        )?;

        for version in archived_slides.iter().chain(std::iter::once(slide)) {
            if version.conf.draft.unwrap_or(false) {
                continue;
            }

            write_redirect(
                project,
                &format!("{alias}/v{}/index.html", version.conf.version),
                &absolute_url(
                    project,
                    &format!("{}/v{}/", plan.canonical_stem, version.conf.version),
                ),
                &absolute_url(
                    project,
                    &format!("{}/v{}/ogp.png", plan.canonical_stem, version.conf.version),
                ),
                &version,
            )?;

            write_redirect(
                project,
                &format!("{alias}/pdf/v{}/index.html", version.conf.version),
                &absolute_url(
                    project,
                    &format!("{}_v{}.pdf", plan.canonical_stem, version.conf.version),
                ),
                &absolute_url(
                    project,
                    &format!("{}/v{}/ogp.png", plan.canonical_stem, version.conf.version),
                ),
                &version,
            )?;
        }
    }

    Ok(())
}

/// write redirect pages for an Ipe PDF slide
pub fn write_ipe_redirects(
    project: &Project,
    slide: &Slide,
    archived_slides: &[Slide],
) -> anyhow::Result<()> {
    let plan = PublishPlan::for_slide(project, slide);
    if plan.strategy != PathStrategy::CanonicalWithRedirects || slide.conf.draft.unwrap_or(false) {
        return Ok(());
    }

    let latest_pdf_url = absolute_url(
        project,
        &format!("{}_v{}.pdf", plan.canonical_stem, slide.conf.version),
    );
    write_ipe_redirect(
        project,
        &format!("{}/pdf/index.html", plan.canonical_stem),
        &latest_pdf_url,
        slide,
    )?;
    write_ipe_redirect(
        project,
        &format!("{}/index.html", plan.canonical_stem),
        &absolute_url(project, &format!("{}/pdf/", plan.canonical_stem)),
        slide,
    )?;

    for version in archived_slides.iter().chain(std::iter::once(slide)) {
        if version.conf.draft.unwrap_or(false) {
            continue;
        }

        let version_pdf_url = absolute_url(
            project,
            &format!("{}_v{}.pdf", plan.canonical_stem, version.conf.version),
        );
        write_ipe_redirect(
            project,
            &format!(
                "{}/pdf/v{}/index.html",
                plan.canonical_stem, version.conf.version
            ),
            &version_pdf_url,
            version,
        )?;
        write_ipe_redirect(
            project,
            &format!(
                "{}/v{}/index.html",
                plan.canonical_stem, version.conf.version
            ),
            &absolute_url(
                project,
                &format!("{}/pdf/v{}/", plan.canonical_stem, version.conf.version),
            ),
            version,
        )?;
    }

    for alias in &plan.alias_stems {
        write_ipe_redirect(
            project,
            &format!("{alias}/index.html"),
            &absolute_url(project, &format!("{}/", plan.canonical_stem)),
            slide,
        )?;
        write_ipe_redirect(
            project,
            &format!("{alias}/pdf/index.html"),
            &absolute_url(project, &format!("{}/pdf/", plan.canonical_stem)),
            slide,
        )?;

        for version in archived_slides.iter().chain(std::iter::once(slide)) {
            if version.conf.draft.unwrap_or(false) {
                continue;
            }

            write_ipe_redirect(
                project,
                &format!("{alias}/v{}/index.html", version.conf.version),
                &absolute_url(
                    project,
                    &format!("{}/v{}/", plan.canonical_stem, version.conf.version),
                ),
                version,
            )?;
            write_ipe_redirect(
                project,
                &format!("{alias}/pdf/v{}/index.html", version.conf.version),
                &absolute_url(
                    project,
                    &format!("{}/pdf/v{}/", plan.canonical_stem, version.conf.version),
                ),
                version,
            )?;
        }
    }

    Ok(())
}

fn write_redirect(
    project: &Project,
    relative_path: &str,
    target_url: &str,
    og_image_url: &str,
    slide: &Slide,
) -> anyhow::Result<()> {
    let output_path = project
        .root_dir
        .join(&project.conf.output_dir)
        .join(relative_path);

    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    std::fs::write(
        output_path,
        redirect_html(project, slide, target_url, og_image_url),
    )?;
    Ok(())
}

fn write_ipe_redirect(
    project: &Project,
    relative_path: &str,
    target_url: &str,
    slide: &Slide,
) -> anyhow::Result<()> {
    let output_path = project
        .root_dir
        .join(&project.conf.output_dir)
        .join(relative_path);

    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    std::fs::write(output_path, ipe_redirect_html(slide, target_url))?;
    Ok(())
}

fn redirect_html(project: &Project, slide: &Slide, target_url: &str, og_image_url: &str) -> String {
    let title = html_escape(&slide.conf.name);
    let description = html_escape(&slide.conf.description.clone().unwrap_or_default());
    let target = html_escape(target_url);
    let og_image = html_escape(og_image_url);
    let js_target = js_string_escape(target_url);
    let site_name = html_escape(&project.conf.name);

    format!(
        r#"<!doctype html>
<html lang="ja">
  <head>
    <meta charset="utf-8" />
    <title>{title}</title>
    <link rel="canonical" href="{target}" />
    <meta http-equiv="refresh" content="0; url={target}" />
    <meta name="description" content="{description}" />
    <meta property="og:type" content="website" />
    <meta property="og:title" content="{title}" />
    <meta property="og:description" content="{description}" />
    <meta property="og:url" content="{target}" />
    <meta property="og:site_name" content="{site_name}" />
    <meta property="og:image" content="{og_image}" />
    <meta name="twitter:card" content="summary_large_image" />
    <meta name="twitter:title" content="{title}" />
    <meta name="twitter:description" content="{description}" />
    <meta name="twitter:image" content="{og_image}" />
    <script>location.replace("{js_target}");</script>
  </head>
  <body>
    <p>Redirecting to <a href="{target}">{target}</a></p>
  </body>
</html>
"#
    )
}

fn ipe_redirect_html(slide: &Slide, target_url: &str) -> String {
    let title = html_escape(&slide.conf.name);
    let description = html_escape(&slide.conf.description.clone().unwrap_or_default());
    let target = html_escape(target_url);
    let js_target = js_string_escape(target_url);

    format!(
        r#"<!doctype html>
<html lang="ja">
  <head>
    <meta charset="utf-8" />
    <title>{title}</title>
    <link rel="canonical" href="{target}" />
    <meta http-equiv="refresh" content="0; url={target}" />
    <meta name="description" content="{description}" />
    <script>location.replace("{js_target}");</script>
  </head>
  <body>
    <p>Redirecting to <a href="{target}">{target}</a></p>
  </body>
</html>
"#
    )
}

fn absolute_url(project: &Project, path: &str) -> String {
    format!("{}/{}", project.conf.base_url.trim_end_matches('/'), path)
}

fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn js_string_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// copy images
fn copy_images(slide: &Slide, target_images_dir: &Path) -> anyhow::Result<()> {
    let slide_images_dir = slide.image_dir();

    if !slide_images_dir.exists() {
        return Ok(());
    }

    let images = std::fs::read_dir(&slide_images_dir)?;

    for image in images.filter_map(|e| e.ok()) {
        let path = image.path();
        let file_name = path.file_name().unwrap();

        if file_name.to_string_lossy().starts_with('.') {
            continue;
        }

        let save_path = target_images_dir.join(file_name);
        if save_path.exists() {
            anyhow::bail!(
                "The image file already exists: {}",
                save_path.to_string_lossy()
            );
        }

        std::fs::copy(&path, &save_path)?;
    }

    Ok(())
}

fn remove_legacy_html_image_cache(
    output_root: &Path,
    images_conf: &ImagesConf,
) -> anyhow::Result<()> {
    let legacy_target_cache_dir = output_root.join(&images_conf.cache_dir);
    if legacy_target_cache_dir.exists() {
        std::fs::remove_dir_all(&legacy_target_cache_dir)?;
    }

    Ok(())
}

fn copy_optimized_images(
    project: &Project,
    report: &OptimizeReport,
) -> anyhow::Result<BTreeSet<String>> {
    let mut assets = BTreeSet::new();
    if report.is_empty() {
        return Ok(assets);
    }

    let target_dir = project
        .root_dir
        .join(&project.conf.output_dir)
        .join(optimized_html_images_dir());
    std::fs::create_dir_all(&target_dir)?;

    for image in &report.images {
        let file_name = image.public_name()?;
        let target = target_dir.join(&file_name);
        if !target.exists()
            || crate::fingerprint::file_digest(&target)?
                != crate::fingerprint::file_digest(image.cache_path())?
        {
            std::fs::copy(image.cache_path(), target)?;
        }
        assets.insert(file_name);
    }

    Ok(assets)
}

fn optimized_html_images_dir() -> PathBuf {
    PathBuf::from("images").join("optimized")
}

#[cfg(test)]
mod test_build {
    use super::{
        build, build_ogp_image_commands, copy_ipe_pdf, prepare_marp_input, write_alias_redirects,
        write_ipe_redirects, BuildCommand,
    };
    use crate::config::{
        BuildConf, ImagesConf, PathStrategy, ProjectConf, SlideConf, SlideType, TemplateConf,
    };
    use crate::project::Project;
    use crate::slide::Slide;

    #[test]
    fn prepare_marp_input_returns_original_when_suffix_is_empty() {
        let root = tempfile::tempdir().unwrap();
        let slide_dir = root.path().join("src").join("intro");
        std::fs::create_dir_all(&slide_dir).unwrap();
        std::fs::write(slide_dir.join("slide.md"), "# title\n").unwrap();

        let project = Project {
            root_dir: root.path().to_path_buf(),
            conf: ProjectConf {
                name: "demo".to_string(),
                author: "author".to_string(),
                base_url: "https://example.com".to_string(),
                output_dir: "output".to_string(),
                template: TemplateConf {
                    slide: String::new(),
                    index: String::new(),
                    suffix: String::new(),
                },
                build: BuildConf::default(),
                images: ImagesConf::default(),
            },
            slides: vec![],
        };
        let slide = Slide {
            dir: slide_dir.clone(),
            conf: SlideConf {
                name: "intro".to_string(),
                version: 1,
                secret: None,
                custom_path: None,
                draft: None,
                description: None,
                title_prefix: None,
                type_: SlideType::Marp,
                bibliography: None,
                path_strategy: None,
            },
        };

        let (input_path, temp_input) = prepare_marp_input(&project, &slide).unwrap();

        assert_eq!(input_path, slide_dir.join("slide.md"));
        assert!(temp_input.is_none());
    }

    #[test]
    fn prepare_marp_input_appends_suffix_to_temp_file() {
        let root = tempfile::tempdir().unwrap();
        let slide_dir = root.path().join("src").join("intro");
        std::fs::create_dir_all(&slide_dir).unwrap();
        std::fs::write(slide_dir.join("slide.md"), "# title").unwrap();

        let project = Project {
            root_dir: root.path().to_path_buf(),
            conf: ProjectConf {
                name: "demo".to_string(),
                author: "author".to_string(),
                base_url: "https://example.com".to_string(),
                output_dir: "output".to_string(),
                template: TemplateConf {
                    slide: String::new(),
                    index: String::new(),
                    suffix: "<script src=\"/shared.js\"></script>".to_string(),
                },
                build: BuildConf::default(),
                images: ImagesConf::default(),
            },
            slides: vec![],
        };
        let slide = Slide {
            dir: slide_dir.clone(),
            conf: SlideConf {
                name: "intro".to_string(),
                version: 1,
                secret: None,
                custom_path: None,
                draft: None,
                description: None,
                title_prefix: None,
                type_: SlideType::Marp,
                bibliography: None,
                path_strategy: None,
            },
        };

        let (input_path, temp_input) = prepare_marp_input(&project, &slide).unwrap();
        let temp_input = temp_input.unwrap();
        let contents = std::fs::read_to_string(&input_path).unwrap();

        assert_eq!(input_path, temp_input.path());
        drop(temp_input);
        assert!(!input_path.exists());
        assert!(contents.ends_with("<script src=\"/shared.js\"></script>\n"));
        assert!(contents.starts_with("# title\n"));
    }

    #[test]
    fn write_alias_redirects_creates_html_and_pdf_redirects() {
        let root = tempfile::tempdir().unwrap();
        let output_dir = root.path().join("output");
        std::fs::create_dir_all(&output_dir).unwrap();

        let project = Project {
            root_dir: root.path().to_path_buf(),
            conf: ProjectConf {
                name: "demo".to_string(),
                author: "author".to_string(),
                base_url: "https://example.com/slides/".to_string(),
                output_dir: "output".to_string(),
                template: TemplateConf::default(),
                build: BuildConf {
                    theme_dir: ".marp/themes".to_string(),
                    marp_binary: "marp".to_string(),
                    path_strategy: PathStrategy::CanonicalWithRedirects,
                },
                images: ImagesConf::default(),
            },
            slides: vec![],
        };
        let latest = Slide {
            dir: root.path().join("src/intro"),
            conf: SlideConf {
                name: "intro".to_string(),
                version: 2,
                secret: Some("uuid".to_string()),
                custom_path: Some(vec!["talks".to_string()]),
                draft: None,
                description: Some("description".to_string()),
                title_prefix: None,
                type_: SlideType::Marp,
                bibliography: None,
                path_strategy: None,
            },
        };
        let archived = Slide {
            dir: root.path().join("src/intro/v1"),
            conf: SlideConf {
                version: 1,
                ..latest.conf.clone()
            },
        };

        write_alias_redirects(&project, &latest, &[archived]).unwrap();

        let latest_html = std::fs::read_to_string(output_dir.join("talks/index.html")).unwrap();
        let v1_html = std::fs::read_to_string(output_dir.join("talks/v1/index.html")).unwrap();
        let pdf_html = std::fs::read_to_string(output_dir.join("talks/pdf/index.html")).unwrap();
        let pdf_v2_html =
            std::fs::read_to_string(output_dir.join("talks/pdf/v2/index.html")).unwrap();
        let canonical_pdf_html =
            std::fs::read_to_string(output_dir.join("uuid/pdf/index.html")).unwrap();
        let canonical_pdf_v1_html =
            std::fs::read_to_string(output_dir.join("uuid/pdf/v1/index.html")).unwrap();
        let canonical_pdf_v2_html =
            std::fs::read_to_string(output_dir.join("uuid/pdf/v2/index.html")).unwrap();

        assert!(latest_html.contains("https://example.com/slides/uuid/"));
        assert!(latest_html.contains(
            r#"<meta property="og:image" content="https://example.com/slides/uuid/ogp.png" />"#
        ));
        assert!(latest_html.contains(
            r#"<meta name="twitter:image" content="https://example.com/slides/uuid/ogp.png" />"#
        ));
        assert!(v1_html.contains("https://example.com/slides/uuid/v1/"));
        assert!(v1_html.contains(
            r#"<meta property="og:image" content="https://example.com/slides/uuid/v1/ogp.png" />"#
        ));
        assert!(pdf_html.contains("https://example.com/slides/uuid_v2.pdf"));
        assert!(pdf_html.contains(
            r#"<meta property="og:image" content="https://example.com/slides/uuid/ogp.png" />"#
        ));
        assert!(pdf_v2_html.contains("https://example.com/slides/uuid_v2.pdf"));
        assert!(pdf_v2_html.contains(
            r#"<meta property="og:image" content="https://example.com/slides/uuid/v2/ogp.png" />"#
        ));
        assert!(canonical_pdf_html.contains("https://example.com/slides/uuid_v2.pdf"));
        assert!(canonical_pdf_html.contains(
            r#"<meta property="og:image" content="https://example.com/slides/uuid/ogp.png" />"#
        ));
        assert!(canonical_pdf_v1_html.contains("https://example.com/slides/uuid_v1.pdf"));
        assert!(canonical_pdf_v1_html.contains(
            r#"<meta property="og:image" content="https://example.com/slides/uuid/v1/ogp.png" />"#
        ));
        assert!(canonical_pdf_v2_html.contains("https://example.com/slides/uuid_v2.pdf"));
        assert!(canonical_pdf_v2_html.contains(
            r#"<meta property="og:image" content="https://example.com/slides/uuid/v2/ogp.png" />"#
        ));
    }

    fn test_build_command(command: tokio::process::Command) -> BuildCommand {
        BuildCommand::OGPImage {
            dir: std::path::PathBuf::from("test-slide"),
            command,
            conf: toml::from_str("name = \"test\"\nversion = 1").unwrap(),
            temp_input: None,
        }
    }

    #[cfg(unix)]
    #[test]
    fn shared_input_survives_until_all_consumers_finish() {
        use std::sync::Arc;
        let dir = tempfile::tempdir().unwrap();
        let input = Arc::new(super::TempInput::create(dir.path(), b"# slide").unwrap());
        let path = input.path().to_path_buf();
        let mut slow = tokio::process::Command::new("sh");
        slow.args(["-c", "sleep 0.2; test -f \"$1\"", "sh"])
            .arg(&path);
        let mut fast = tokio::process::Command::new("sh");
        fast.args(["-c", "test -f \"$1\"", "sh"]).arg(&path);
        let commands = [slow, fast]
            .into_iter()
            .map(|command| BuildCommand::PDF {
                dir: dir.path().to_path_buf(),
                command,
                conf: toml::from_str("name = \"test\"\nversion = 1").unwrap(),
                temp_input: Some(input.clone()),
            })
            .collect::<Vec<_>>();
        drop(input);
        assert!(build(commands.into_iter(), 2).is_ok());
        assert!(!path.exists());
    }

    #[test]
    fn skipped_draft_releases_temporary_input() {
        use std::sync::Arc;
        let dir = tempfile::tempdir().unwrap();
        let input = Arc::new(super::TempInput::create(dir.path(), b"# draft").unwrap());
        let path = input.path().to_path_buf();
        let command = BuildCommand::PDF {
            dir: dir.path().to_path_buf(),
            command: tokio::process::Command::new("not-a-real-executable"),
            conf: toml::from_str("name = \"draft\"\nversion = 1\ndraft = true").unwrap(),
            temp_input: Some(input),
        };
        assert!(build(std::iter::once(command), 1).is_ok());
        assert!(!path.exists());
    }

    #[test]
    fn build_reports_missing_executable() {
        let dir = tempfile::tempdir().unwrap();
        let command = tokio::process::Command::new(dir.path().join("missing-executable"));
        let result = build(std::iter::once(test_build_command(command)), 1);
        assert!(result.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn build_reports_nonzero_exit_status() {
        let mut command = tokio::process::Command::new("sh");
        command.args(["-c", "echo render-failed >&2; exit 7"]);
        let result = build(std::iter::once(test_build_command(command)), 1);
        assert!(result.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn build_waits_for_remaining_commands_after_failure() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("finished");
        let missing = tokio::process::Command::new(dir.path().join("missing-executable"));
        let mut successful = tokio::process::Command::new("sh");
        successful.args(["-c", "touch \"$1\"", "sh"]).arg(&marker);
        let commands = [test_build_command(missing), test_build_command(successful)];
        assert!(build(commands.into_iter(), 1).is_err());
        assert!(marker.exists());
    }

    #[cfg(unix)]
    #[test]
    fn build_accepts_zero_exit_status() {
        let mut command = tokio::process::Command::new("sh");
        command.args(["-c", "exit 0"]);
        assert!(build(std::iter::once(test_build_command(command)), 1).is_ok());
    }

    #[test]
    fn build_ogp_image_commands_only_for_canonical_strategy() {
        let root = tempfile::tempdir().unwrap();
        let slide_dir = root.path().join("src").join("intro");
        std::fs::create_dir_all(&slide_dir).unwrap();
        std::fs::write(slide_dir.join("slide.md"), "# title\n").unwrap();

        let mut project = Project {
            root_dir: root.path().to_path_buf(),
            conf: ProjectConf {
                name: "demo".to_string(),
                author: "author".to_string(),
                base_url: "https://example.com".to_string(),
                output_dir: "output".to_string(),
                template: TemplateConf::default(),
                build: BuildConf::default(),
                images: ImagesConf::default(),
            },
            slides: vec![],
        };
        let slide = Slide {
            dir: slide_dir,
            conf: SlideConf {
                name: "intro".to_string(),
                version: 2,
                secret: Some("uuid".to_string()),
                custom_path: Some(vec!["talks".to_string()]),
                draft: None,
                description: None,
                title_prefix: None,
                type_: SlideType::Marp,
                bibliography: None,
                path_strategy: None,
            },
        };

        assert_eq!(build_ogp_image_commands(&project, &slide).unwrap().len(), 0);

        project.conf.build.path_strategy = PathStrategy::CanonicalWithRedirects;
        let commands = build_ogp_image_commands(&project, &slide).unwrap();

        assert_eq!(commands.len(), 1);
        assert!(
            matches!(&commands[0], BuildCommand::RenderAndCopy { build_type: "OGP", destinations, .. } if destinations.len() == 1)
        );
    }

    #[test]
    fn copy_ipe_pdf_writes_to_marp_compatible_pdf_paths() {
        let root = tempfile::tempdir().unwrap();
        let latest_dir = root.path().join("src/figure-talk");
        let archived_dir = latest_dir.join("v1");
        std::fs::create_dir_all(&archived_dir).unwrap();
        std::fs::write(latest_dir.join("slide.pdf"), "latest").unwrap();
        std::fs::write(archived_dir.join("slide.pdf"), "archived").unwrap();
        let project = Project {
            root_dir: root.path().to_path_buf(),
            conf: ProjectConf {
                name: "demo".to_string(),
                author: "author".to_string(),
                base_url: "https://example.com".to_string(),
                output_dir: "docs".to_string(),
                template: TemplateConf::default(),
                build: BuildConf::default(),
                images: ImagesConf::default(),
            },
            slides: vec![],
        };
        let latest = Slide {
            dir: latest_dir,
            conf: SlideConf {
                name: "figure-talk".to_string(),
                version: 2,
                secret: Some("uuid".to_string()),
                custom_path: None,
                draft: None,
                description: None,
                title_prefix: None,
                type_: SlideType::Ipe,
                bibliography: None,
                path_strategy: None,
            },
        };
        let archived = Slide {
            dir: archived_dir,
            conf: SlideConf {
                version: 1,
                ..latest.conf.clone()
            },
        };

        copy_ipe_pdf(&project, &latest, true).unwrap();
        copy_ipe_pdf(&project, &archived, false).unwrap();

        assert_eq!(
            std::fs::read_to_string(root.path().join("docs/uuid_v2.pdf")).unwrap(),
            "latest"
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join("docs/uuid_v1.pdf")).unwrap(),
            "archived"
        );
    }

    #[test]
    fn write_ipe_redirects_creates_canonical_and_alias_pages_without_ogp() {
        let root = tempfile::tempdir().unwrap();
        let project = Project {
            root_dir: root.path().to_path_buf(),
            conf: ProjectConf {
                name: "demo".to_string(),
                author: "author".to_string(),
                base_url: "https://example.com/slides/".to_string(),
                output_dir: "docs".to_string(),
                template: TemplateConf::default(),
                build: BuildConf {
                    theme_dir: ".marp/themes".to_string(),
                    marp_binary: "marp".to_string(),
                    path_strategy: PathStrategy::CanonicalWithRedirects,
                },
                images: ImagesConf::default(),
            },
            slides: vec![],
        };
        let latest = Slide {
            dir: root.path().join("src/figure-talk"),
            conf: SlideConf {
                name: "figure-talk".to_string(),
                version: 2,
                secret: Some("uuid".to_string()),
                custom_path: Some(vec!["talks".to_string()]),
                draft: None,
                description: Some("A figure talk".to_string()),
                title_prefix: None,
                type_: SlideType::Ipe,
                bibliography: None,
                path_strategy: None,
            },
        };
        let archived = Slide {
            dir: latest.dir.join("v1"),
            conf: SlideConf {
                version: 1,
                ..latest.conf.clone()
            },
        };

        write_ipe_redirects(&project, &latest, &[archived]).unwrap();

        let canonical = std::fs::read_to_string(root.path().join("docs/uuid/index.html")).unwrap();
        let canonical_pdf =
            std::fs::read_to_string(root.path().join("docs/uuid/pdf/index.html")).unwrap();
        let canonical_version =
            std::fs::read_to_string(root.path().join("docs/uuid/pdf/v1/index.html")).unwrap();
        let alias = std::fs::read_to_string(root.path().join("docs/talks/pdf/index.html")).unwrap();

        assert!(canonical.contains("https://example.com/slides/uuid/pdf/"));
        assert!(canonical_pdf.contains("https://example.com/slides/uuid_v2.pdf"));
        assert!(canonical_version.contains("https://example.com/slides/uuid_v1.pdf"));
        assert!(alias.contains("https://example.com/slides/uuid/pdf/"));
        assert!(!canonical.contains("og:image"));
        assert!(!canonical.contains("twitter:image"));
    }
}

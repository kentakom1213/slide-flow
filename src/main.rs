use clap::Parser;
use slide_flow::{
    config::PathStrategy,
    fingerprint::tree_digest,
    images::{clean_image_cache, optimize_slide_images, print_report, OptimizeOptions},
    incremental::{self, BuildState, Entry},
    parser::{
        Cmd, ImagesCommands, MigrateCommands, OptionalTargetArgs, ProjectCommands, PruneCommands,
        RequiredTargetArgs, SlidesCommands,
        SubCommands::{
            Bib, Build, Check, Clean, Doctor, Images, Init, Migrate, Prepare,
            Project as ProjectCmd, Prune, Slide, Toc,
        },
    },
    project::Project,
    publish::{validate_output_dir, Publication},
    slide::Slide as SlideData,
    subcommand::{
        add::add,
        bib::update_bibliography,
        build::{
            build_html_commands_with_options, build_ogp_image_commands_with_options,
            build_pdf_artifacts_with_options, build_pdf_commands_with_options,
            copy_images_and_collect_assets, copy_ipe_pdf, write_alias_redirects,
            write_ipe_redirects,
        },
        index::put_index,
        init::init,
        list::list,
        maintenance::{check_project, clean_project, doctor},
        migrate::{apply, plan, status, ApplyOptions},
        pre_commit::{
            prune_stale_outputs, refresh_project_files, refresh_project_readme, write_project_index,
        },
        slide::{show, show_interactive},
        transaction::OutputTransaction,
        version::bump,
        workspace::BuildSession,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

fn init_logger() {
    env_logger::Builder::new()
        .format(|buf, record| writeln!(buf, "[{}] {}", record.level(), record.args()))
        .filter_level(log::LevelFilter::Warn)
        .filter_module("slide_flow", log::LevelFilter::Info)
        .parse_default_env()
        .init();
}

fn runner() -> anyhow::Result<()> {
    // initialize logger
    init_logger();

    // get current directory
    let root_dir = std::env::current_dir()?;

    // parse command line arguments
    let parser = Cmd::parse();

    // get project information
    let project = Project::get(root_dir.clone());

    if matches!(parser.subcommand, Init) {
        // if init command, check if the project already exists
        if project.is_ok() {
            log::error!("The project already exists.");
        } else {
            // if not, create a new project
            init(&root_dir)?;
        }
        return Ok(());
    }

    let project = project?;

    // run subcommand
    match parser.subcommand {
        Init => unreachable!(),
        Build {
            targets,
            concurrent,
            no_optimize_images,
            force,
            dry_run,
        } => {
            let slides = resolve_optional_targets(&project, &targets)?;
            build_slides(
                &project,
                &slides,
                concurrent,
                !no_optimize_images,
                all_targets(&targets),
                force,
                dry_run,
            )
        }
        Prepare {
            targets,
            no_refresh,
            no_toc,
            no_bib,
            no_build,
            no_optimize_images,
            concurrent,
            dry_run,
            force,
        } => {
            let slides = resolve_optional_targets(&project, &targets)?;
            prepare(
                &project,
                &slides,
                PrepareOptions {
                    refresh: !no_refresh,
                    full_build: all_targets(&targets),
                    toc: !no_toc,
                    bib: !no_bib,
                    build: !no_build,
                    optimize_images: !no_optimize_images,
                    concurrent,
                    dry_run,
                    force,
                },
            )
        }
        Check => check_project(&project),
        Doctor => doctor(&project),
        Clean {
            cache,
            outputs,
            all,
        } => clean_project(&project, cache || all, outputs || all),
        Toc { targets, quiet } => {
            let slides = resolve_required_targets(&project, &targets)?;
            update_toc(&slides, quiet)
        }
        Bib { targets } => {
            let slides = resolve_required_targets(&project, &targets)?;
            update_bib(&slides)
        }
        Prune { command } => match command {
            PruneCommands::Outputs { dry_run, apply } => {
                if apply && !dry_run {
                    validate_output_dir(&project)?;
                    let _session = BuildSession::new(&project)?;
                    OutputTransaction::recover(&project)?;
                    prune_stale_outputs(&project, true)
                } else {
                    prune_stale_outputs(&project, false)
                }
            }
        },
        ProjectCmd { command } => match command {
            ProjectCommands::List => list(&project),
            ProjectCommands::Show => show_project(&project),
            ProjectCommands::Refresh => {
                validate_output_dir(&project)?;
                let _session = BuildSession::new(&project)?;
                OutputTransaction::recover(&project)?;
                refresh_project_files(&project)
            }
        },
        Images { command } => match command {
            ImagesCommands::Optimize {
                targets,
                dry_run,
                force,
            } => {
                let slides = resolve_required_targets(&project, &targets)?;
                for slide in &slides {
                    let report = optimize_slide_images(
                        &project,
                        slide,
                        &OptimizeOptions { dry_run, force },
                    )?;
                    print_report(&report, &project);
                }
                Ok(())
            }
            ImagesCommands::Clean => {
                let output = validate_output_dir(&project)?;
                slide_flow::publish::validate_cache_location(&project, &output)?;
                let _session = BuildSession::new(&project)?;
                OutputTransaction::recover(&project)?;
                let configured = project.root_dir.join(&project.conf.images.cache_dir);
                if !configured.starts_with(project.root_dir.join(".slide-flow/cache")) {
                    anyhow::bail!(
                        "refusing to remove cache outside .slide-flow/cache: {}",
                        configured.display()
                    );
                }
                let cache_dir = clean_image_cache(&project)?;
                println!("Removed image cache: {}", cache_dir.to_string_lossy());
                Ok(())
            }
        },
        Migrate { command } => match command {
            MigrateCommands::Plan { dir } => plan(&project, dir),
            MigrateCommands::Status => status(&project),
            MigrateCommands::Apply {
                dir,
                metadata_only,
                redirects_only,
                artifacts,
                remove_legacy_artifacts,
                concurrent,
            } => apply(
                &project,
                dir,
                ApplyOptions {
                    metadata_only,
                    redirects_only,
                    artifacts,
                    remove_legacy_artifacts,
                    concurrent,
                },
            ),
        },
        Slide { command } => match command {
            SlidesCommands::Add {
                name,
                secret,
                public,
                draft,
                type_,
            } => add(
                &project,
                name,
                secret || !public,
                draft,
                type_.unwrap_or_default(),
            ),
            SlidesCommands::Show { selector, verbose } => match selector {
                Some(selector) => show(&project, &selector, verbose),
                None => show_interactive(&project, verbose),
            },
            SlidesCommands::Archive { dir } => bump(&project, dir),
        },
    }
}

struct PrepareOptions {
    refresh: bool,
    full_build: bool,
    toc: bool,
    bib: bool,
    build: bool,
    optimize_images: bool,
    concurrent: usize,
    dry_run: bool,
    force: bool,
}

fn resolve_required_targets(
    project: &Project,
    targets: &RequiredTargetArgs,
) -> anyhow::Result<Vec<SlideData>> {
    if targets.all {
        return Ok(project.slides.clone());
    }

    if targets.changed {
        return changed_slides(project);
    }

    explicit_slides(project, &targets.directories)
}

fn all_targets(targets: &OptionalTargetArgs) -> bool {
    targets.all || (!targets.changed && targets.directories.is_empty())
}

fn resolve_optional_targets(
    project: &Project,
    targets: &OptionalTargetArgs,
) -> anyhow::Result<Vec<SlideData>> {
    if all_targets(targets) {
        return Ok(project.slides.clone());
    }
    if targets.changed {
        log::warn!("--changed selects Git working-tree changes only; prefer build without a target for content-based incremental builds");
        return changed_slides(project);
    }
    explicit_slides(project, &targets.directories)
}

fn explicit_slides(project: &Project, directories: &[PathBuf]) -> anyhow::Result<Vec<SlideData>> {
    directories
        .iter()
        .map(|dir| project.get_slide(dir))
        .collect::<anyhow::Result<Vec<_>>>()
}

fn changed_slides(project: &Project) -> anyhow::Result<Vec<SlideData>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(&project.root_dir)
        .arg("status")
        .arg("--porcelain=v1")
        .arg("-z")
        .arg("--untracked-files=all")
        .arg("--")
        .arg("src")
        .output()
        .map_err(|e| anyhow::anyhow!("failed to run git status: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!(
            "failed to detect changed slides with git: {}",
            stderr.trim()
        );
    }

    // NUL-separated porcelain paths are unquoted, including Japanese
    // names and whitespace. Rename/copy entries have a second path.
    let stdout = String::from_utf8(output.stdout)?;
    let mut dirs = BTreeSet::new();
    let mut records = stdout.split_terminator('\0');
    while let Some(record) = records.next() {
        let status = record
            .as_bytes()
            .get(..2)
            .ok_or_else(|| anyhow::anyhow!("invalid git status record"))?;
        let path = record
            .get(3..)
            .ok_or_else(|| anyhow::anyhow!("invalid git status path"))?;
        let mut paths = vec![path];
        if status.iter().any(|code| matches!(code, b'R' | b'C')) {
            paths.push(
                records
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("missing git rename source"))?,
            );
        }
        for path in paths {
            let mut components = Path::new(path).components();
            if components.next().and_then(|c| c.as_os_str().to_str()) != Some("src") {
                continue;
            }
            if let Some(name) = components.next() {
                dirs.insert(PathBuf::from("src").join(name.as_os_str()));
            }
        }
    }

    dirs.into_iter()
        .filter_map(|dir| match project.get_slide(&dir) {
            Ok(slide) => Some(Ok(slide)),
            Err(e) => {
                log::warn!(
                    "skip changed path without managed slide {}: {}",
                    dir.display(),
                    e
                );
                None
            }
        })
        .collect()
}

fn update_toc(slides: &[SlideData], quiet: bool) -> anyhow::Result<()> {
    for slide in slides.iter().filter(|slide| slide.conf.type_.is_marp()) {
        log::info!("Put index to slide: {}", slide.dir.to_string_lossy());
        let toc = put_index(slide)?;
        if !quiet {
            println!("{toc}");
        }
    }

    Ok(())
}

fn update_bib(slides: &[SlideData]) -> anyhow::Result<()> {
    for slide in slides.iter().filter(|slide| slide.conf.type_.is_marp()) {
        update_bibliography(slide.clone())?;
    }

    Ok(())
}

fn prepare(project: &Project, slides: &[SlideData], options: PrepareOptions) -> anyhow::Result<()> {
    if options.refresh || options.build {
        Publication::plan(project)?;
    }
    if options.dry_run {
        println!("Targets:");
        for slide in slides {
            println!("- {}", display_project_path(project, &slide.dir));
        }

        println!("Planned steps:");
        print_planned_step(options.refresh, "project refresh");
        print_planned_step(options.toc, "toc");
        print_planned_step(options.bib, "bib");
        print_planned_step(options.build, "build");
        print_planned_step(options.build, "prune stale outputs");
        if options.build && !options.toc && !options.bib {
            return build_slides(
                project,
                slides,
                options.concurrent,
                options.optimize_images,
                options.full_build,
                options.force,
                true,
            );
        }
        if options.build {
            println!("Exact rebuild decisions depend on the preceding source updates. Use build --dry-run after preparing.");
        }
        return Ok(());
    }

    if options.refresh {
        refresh_project_readme(project)?;
    }
    if options.toc {
        update_toc(slides, true)?;
    }
    if options.bib {
        update_bib(slides)?;
    }
    if options.build {
        build_slides(
            project,
            slides,
            options.concurrent,
            options.optimize_images,
            options.full_build,
            options.force,
            false,
        )?;
    }

    Ok(())
}

fn print_planned_step(enabled: bool, label: &str) {
    if enabled {
        println!("- {label}");
    }
}

fn show_project(project: &Project) -> anyhow::Result<()> {
    println!("Project root: {}", project.root_dir.to_string_lossy());
    println!(
        "Output directory: {}",
        project
            .root_dir
            .join(&project.conf.output_dir)
            .to_string_lossy()
    );
    println!(
        "Source directory: {}",
        project.root_dir.join("src").to_string_lossy()
    );
    println!("Managed slides: {}", project.slides.len());
    Ok(())
}

fn display_project_path(project: &Project, path: &Path) -> String {
    path.strip_prefix(&project.root_dir)
        .unwrap_or(path)
        .to_string_lossy()
        .to_string()
}

fn build_slides(
    project: &Project,
    slides: &[SlideData],
    concurrent: usize,
    optimize_images: bool,
    full_build: bool,
    force: bool,
    dry_run: bool,
) -> anyhow::Result<()> {
    if concurrent == 0 {
        anyhow::bail!("build concurrency must be at least 1");
    }
    let output = validate_output_dir(project)?;
    slide_flow::publish::validate_cache_location(project, &output)?;
    let mut session = if dry_run {
        if project
            .root_dir
            .join(".slide-flow/publication.toml")
            .exists()
        {
            anyhow::bail!(
                "unfinished publication transaction; run slide-flow clean before previewing"
            );
        }
        None
    } else {
        let session = BuildSession::new(project)?;
        OutputTransaction::recover(project)?;
        Some(session)
    };
    let publication = Publication::plan(project)?;
    let mut roots = BTreeSet::new();
    for slide in slides {
        let root = project
            .slides
            .iter()
            .find(|root| slide.dir == root.dir || slide.dir.parent() == Some(root.dir.as_path()))
            .ok_or_else(|| anyhow::anyhow!("unmanaged build target: {}", slide.dir.display()))?;
        roots.insert(root.dir.clone());
    }
    let inputs = incremental::inputs(project, optimize_images)?;
    let previous = BuildState::load(project);
    if !previous.common.is_empty() {
        let changed: BTreeSet<_> = previous
            .common
            .keys()
            .chain(inputs.common.keys())
            .filter(|key| previous.common.get(*key) != inputs.common.get(*key))
            .collect();
        for key in changed {
            log::info!("common input changed: {key}");
        }
    } else {
        log::info!("no compatible common input fingerprints; initializing");
    }
    let snapshot = tree_digest(&output)?;
    let shared = tree_digest(&output.join("images"))?;
    let shared_valid = previous.shared == shared;
    if !full_build && !previous.shared.is_empty() && !shared_valid {
        anyhow::bail!("shared output assets changed; run build --all");
    }

    let mut dirty = BTreeSet::new();
    let mut next = BuildState::default();
    next.common = inputs.common.clone();
    for (root, input) in &inputs.slides {
        let key = incremental::slide_key(project, root)?;
        let output_digest = publication.slide_output_digest(&output, root)?;
        let old = previous.slides.get(&key);
        let outputs_valid = old
            .zip(output_digest.as_ref())
            .is_some_and(|(entry, digest)| entry.output == *digest);
        let selected = roots.contains(root);
        let valid = shared_valid && outputs_valid && old.is_some_and(|entry| entry.input == *input);
        if selected && (force || !valid) {
            let reason = if force {
                "forced"
            } else if old.is_none() {
                "no previous build state"
            } else if !shared_valid {
                "shared assets changed"
            } else if !outputs_valid {
                "output missing or changed"
            } else if previous.common != inputs.common {
                "common input changed"
            } else {
                "slide input or dependency changed"
            };
            log::info!("build: {} ({reason})", display_project_path(project, root));
            dirty.insert(root.clone());
        } else {
            if selected {
                log::info!("skip: {} (unchanged)", display_project_path(project, root));
            }
            // Keep the old fingerprint for an unselected slide; do not
            // certify new input until that slide has actually been rendered.
            if shared_valid && outputs_valid {
                if let Some(entry) = old {
                    next.slides.insert(key, entry.clone());
                }
            }
        }
    }

    let unchanged = dirty.is_empty()
        && previous.snapshot == snapshot
        && next.slides.len() == previous.slides.len()
        && next.slides.len() == inputs.slides.len();
    if dry_run {
        for root in &project.slides {
            if roots.contains(&root.dir) && root.conf.draft.unwrap_or(false) {
                log::info!("skip: {} (draft)", display_project_path(project, &root.dir));
            }
        }
        let active: BTreeSet<_> = inputs
            .slides
            .keys()
            .map(|root| incremental::slide_key(project, root))
            .collect::<anyhow::Result<_>>()?;
        for key in previous.slides.keys().filter(|key| !active.contains(*key)) {
            log::info!("remove: {key} (no longer published)");
        }
        println!(
            "{} slide(s) would rebuild; snapshot reconciliation: {}",
            dirty.len(),
            if unchanged { "not needed" } else { "needed" }
        );
        return Ok(());
    }
    let session = session.as_mut().expect("non-preview build has a session");
    if unchanged {
        session.check_interrupted()?;
        log::info!("no changes; keeping published snapshot");
        return Ok(());
    }

    // Start fresh when every active slide is rebuilt, otherwise keep an
    // independent copy of the previous snapshot for unchanged outputs.
    let fresh = full_build && dirty.len() == inputs.slides.len();
    let transaction = OutputTransaction::begin(project, !fresh)?;
    let staged = transaction.staged_project(project)?;
    let stage_output = staged.root_dir.join(&staged.conf.output_dir);
    publication.clear_selected_files(&stage_output, &dirty)?;
    let mut rendered_assets = render_slides(&staged, &dirty, session, concurrent, optimize_images)?;
    write_project_index(&staged)?;
    publication.reconcile(&stage_output)?;

    // Never bless results when source/configuration changed during a build.
    let latest = Project::get(project.root_dir.clone())?;
    if incremental::inputs(&latest, optimize_images)? != inputs {
        anyhow::bail!("build inputs changed during rendering; retry the build");
    }
    for root in &dirty {
        let key = incremental::slide_key(project, root)?;
        let input = inputs
            .slides
            .get(root)
            .expect("dirty root must have input")
            .clone();
        let output_digest = publication
            .slide_output_digest(&stage_output, root)?
            .ok_or_else(|| anyhow::anyhow!("missing outputs for {}", root.display()))?;
        next.slides.insert(
            key,
            Entry {
                input,
                output: output_digest,
                assets: Some(rendered_assets.remove(root).ok_or_else(|| {
                    anyhow::anyhow!("missing asset inventory for {}", root.display())
                })?),
            },
        );
    }
    // Only prune once every active output has a trustworthy asset inventory.
    if next.slides.len() == inputs.slides.len()
        && next.slides.values().all(|entry| entry.assets.is_some())
    {
        let assets: BTreeSet<_> = next
            .slides
            .values()
            .filter_map(|entry| entry.assets.as_ref())
            .flatten()
            .cloned()
            .collect();
        slide_flow::images::reconcile_public_assets(&stage_output, &assets)?;
    }
    next.shared = tree_digest(&stage_output.join("images"))?;
    next.snapshot = tree_digest(&stage_output)?;
    session.check_interrupted()?;
    transaction.commit()?;
    next.save(project)?;
    log::info!("{} slide(s) rebuilt", dirty.len());
    Ok(())
}

fn render_slides(
    project: &Project,
    roots: &BTreeSet<PathBuf>,
    session: &mut BuildSession,
    concurrent: usize,
    optimize_images: bool,
) -> anyhow::Result<BTreeMap<PathBuf, BTreeSet<String>>> {
    let mut assets = BTreeMap::new();
    let slides = project
        .slides
        .iter()
        .filter(|slide| roots.contains(&slide.dir));
    let optimize_options = OptimizeOptions {
        dry_run: false,
        force: false,
    };
    let mut cmds = vec![];
    let mut preparation_failed = false;

    for target_slide in slides {
        if target_slide.conf.draft.unwrap_or(false) {
            continue;
        }
        let slide_assets = assets
            .entry(target_slide.dir.clone())
            .or_insert_with(BTreeSet::new);
        let Ok(archived_slides) = project.get_archived_slides(target_slide) else {
            preparation_failed = true;
            log::error!(
                "Failed to load archived slide versions: {}",
                target_slide.dir.to_string_lossy()
            );
            continue;
        };

        if target_slide.conf.type_.is_ipe() {
            if let Err(e) = copy_ipe_pdf(project, target_slide, true) {
                preparation_failed = true;
                log::error!("Failed to pdf: {}", e);
            }
            for archived in &archived_slides {
                if let Err(e) = copy_ipe_pdf(project, archived, false) {
                    preparation_failed = true;
                    log::error!("Failed to archived pdf: {}", e);
                }
            }
            if let Err(e) = write_ipe_redirects(project, target_slide, &archived_slides) {
                preparation_failed = true;
                log::error!("Failed to write Ipe redirects: {}", e);
            }
            log::info!("Copy PDF: {}", target_slide.dir.to_string_lossy());
            continue;
        }

        match copy_images_and_collect_assets(project, target_slide, optimize_images) {
            Ok(names) => slide_assets.extend(names),
            Err(e) => {
                preparation_failed = true;
                log::error!("Failed to copy images: {}", e);
                continue;
            }
        }

        match build_html_commands_with_options(
            project,
            target_slide,
            &optimize_options,
            optimize_images,
        ) {
            Ok(build_cmds) => cmds.extend(build_cmds),
            Err(e) => {
                preparation_failed = true;
                log::error!("Failed to prepare HTML build: {}", e);
                continue;
            }
        }

        match build_pdf_artifacts_with_options(
            project,
            target_slide,
            &optimize_options,
            optimize_images,
        ) {
            Ok(build_cmds) => cmds.extend(build_cmds),
            Err(e) => {
                preparation_failed = true;
                log::error!("Failed to prepare PDF build: {}", e);
                continue;
            }
        }

        match build_ogp_image_commands_with_options(
            project,
            target_slide,
            &optimize_options,
            optimize_images,
        ) {
            Ok(build_cmds) => cmds.extend(build_cmds),
            Err(e) => {
                preparation_failed = true;
                log::error!("Failed to prepare OGP image build: {}", e);
                continue;
            }
        }

        let root_path_strategy = project.path_strategy(target_slide);
        let build_archived_html = root_path_strategy == PathStrategy::CanonicalWithRedirects;

        for archived in &archived_slides {
            if archived.conf.draft.unwrap_or(false) {
                continue;
            }
            let mut archived = archived.clone();
            if root_path_strategy == PathStrategy::CanonicalWithRedirects {
                archived.conf.path_strategy = Some(root_path_strategy);
            }

            if archived.conf.type_.is_marp() {
                if build_archived_html {
                    match copy_images_and_collect_assets(project, &archived, optimize_images) {
                        Ok(names) => slide_assets.extend(names),
                        Err(e) => {
                            preparation_failed = true;
                            log::error!(
                                "Failed to copy archived images {}: {}",
                                archived.dir.display(),
                                e
                            );
                            continue;
                        }
                    }

                    match build_html_commands_with_options(
                        project,
                        &archived,
                        &optimize_options,
                        optimize_images,
                    ) {
                        Ok(archived_cmds) => cmds.extend(archived_cmds),
                        Err(e) => {
                            preparation_failed = true;
                            log::error!(
                                "Failed to prepare archived HTML build {}: {}",
                                archived.dir.to_string_lossy(),
                                e
                            );
                        }
                    }

                    match build_ogp_image_commands_with_options(
                        project,
                        &archived,
                        &optimize_options,
                        optimize_images,
                    ) {
                        Ok(archived_cmds) => cmds.extend(archived_cmds),
                        Err(e) => {
                            preparation_failed = true;
                            log::error!(
                                "Failed to prepare archived OGP image build {}: {}",
                                archived.dir.to_string_lossy(),
                                e
                            );
                        }
                    }
                }

                match build_pdf_commands_with_options(
                    project,
                    &archived,
                    &optimize_options,
                    optimize_images,
                ) {
                    Ok(archived_cmds) => cmds.extend(archived_cmds),
                    Err(e) => {
                        preparation_failed = true;
                        log::error!(
                            "Failed to prepare archived PDF build {}: {}",
                            archived.dir.to_string_lossy(),
                            e
                        );
                    }
                }
            }
        }

        if let Err(e) = write_alias_redirects(project, target_slide, &archived_slides) {
            preparation_failed = true;
            log::error!("Failed to write alias redirects: {}", e);
        }
    }

    session.run(cmds.into_iter(), concurrent)?;
    if preparation_failed {
        anyhow::bail!("one or more build preparation steps failed");
    }
    Ok(assets)
}

fn main() {
    // main function
    let res = runner();

    // error handling
    if let Err(e) = res {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use slide_flow::{
        config::{SlideConf, SlideType},
        slide::Slide,
    };

    use super::{update_bib, update_toc};

    #[test]
    fn skips_ipe_slides_when_updating_toc_and_bibliography() {
        let root = tempfile::tempdir().unwrap();
        let ipe_contents = "<ipe version=\"70218\"></ipe>\n";
        std::fs::write(root.path().join("slide.ipe"), ipe_contents).unwrap();
        let slide = Slide {
            dir: root.path().to_path_buf(),
            conf: SlideConf {
                name: "figure-talk".to_string(),
                version: 1,
                secret: None,
                custom_path: None,
                draft: None,
                description: None,
                title_prefix: None,
                type_: SlideType::Ipe,
                bibliography: None,
                path_strategy: None,
            },
        };

        update_toc(std::slice::from_ref(&slide), true).unwrap();
        update_bib(std::slice::from_ref(&slide)).unwrap();

        assert_eq!(
            std::fs::read_to_string(slide.slide_path()).unwrap(),
            ipe_contents
        );
    }
}

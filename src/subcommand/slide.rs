use std::{
    io::{self, IsTerminal, Write},
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{bail, Context};

use crate::{
    config::PathStrategy, path::PublishPlan, project::Project, slide::Slide,
    template::PublishedSlide,
};

pub fn show(project: &Project, selector: &str) -> anyhow::Result<()> {
    let slide = resolve_selector(project, selector)?;
    println!("{}", render(project, &slide)?);
    Ok(())
}

pub fn show_interactive(project: &Project) -> anyhow::Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() || !io::stderr().is_terminal() {
        bail!("Specify a slide number or path in non-interactive environments");
    }

    if let Some(slide) = select_slide(project)? {
        println!("{}", render(project, &slide)?);
    }
    Ok(())
}

fn select_slide(project: &Project) -> anyhow::Result<Option<Slide>> {
    if project.slides.is_empty() {
        bail!("No managed slides found");
    }

    let candidates = project
        .slides
        .iter()
        .enumerate()
        .map(|(index, slide)| selection_row(project, index, slide))
        .collect::<Vec<_>>()
        .join("\n");

    let mut child = Command::new("fzf")
        .args([
            "--no-multi",
            "--height=40%",
            "--layout=reverse",
            "--prompt",
            "Slide> ",
        ])
        // Do not allow user defaults to change the output format or selection behavior.
        .env_remove("FZF_DEFAULT_OPTS")
        .env_remove("FZF_DEFAULT_OPTS_FILE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .context("Could not launch fzf; install fzf or specify a slide number or path")?;

    let write_result = child
        .stdin
        .take()
        .context("Could not open fzf input")?
        .write_all(candidates.as_bytes());
    let output = child.wait_with_output().context("Could not wait for fzf")?;

    // Esc/Ctrl-C (130), or no selection (1), is a normal cancellation.
    if matches!(output.status.code(), Some(1 | 130)) {
        return Ok(None);
    }
    if !output.status.success() {
        bail!("fzf failed: {}", output.status);
    }
    write_result.context("Could not send slide candidates to fzf")?;

    let selected = String::from_utf8(output.stdout).context("Invalid UTF-8 from fzf")?;
    let number = selection_number(&selected)?;
    Ok(Some(resolve_selector(project, &number.to_string())?))
}

fn selection_row(project: &Project, index: usize, slide: &Slide) -> String {
    let status = if slide.conf.draft.unwrap_or(false) {
        "Draft"
    } else if PublishedSlide::from_slide(project, slide).public {
        "Public"
    } else {
        "Unlisted"
    };
    let kind = if slide.conf.type_.is_marp() {
        "Marp"
    } else {
        "Ipe"
    };

    format!(
        "{}\t{}\tv{}\t{}\t{}\t{}",
        index + 1,
        single_line(&slide.conf.name),
        slide.conf.version,
        kind,
        status,
        single_line(slide.conf.description.as_deref().unwrap_or_default())
    )
}

// Keep one candidate per line, even when metadata contains newlines or terminal controls.
fn single_line(value: &str) -> String {
    value
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

fn selection_number(selected: &str) -> anyhow::Result<usize> {
    let (number, _) = selected.split_once('\t').context("Invalid fzf selection")?;
    let number = number
        .parse::<usize>()
        .context("Invalid slide number from fzf")?;
    if number == 0 {
        bail!("Invalid slide number from fzf");
    }
    Ok(number)
}

fn resolve_selector(project: &Project, selector: &str) -> anyhow::Result<Slide> {
    if let Ok(number) = selector.parse::<usize>() {
        if number == 0 {
            bail!("Slide number must be 1 or greater");
        }
        return project.get_slide_by_index(number - 1);
    }

    project.get_slide_root(Path::new(selector))
}

fn render(project: &Project, slide: &Slide) -> anyhow::Result<String> {
    let archived = project.get_archived_slides(slide)?;
    let versions = archived
        .into_iter()
        .chain(std::iter::once(slide.clone()))
        .collect::<Vec<_>>();

    let relative_dir = slide
        .dir
        .strip_prefix(&project.root_dir)
        .unwrap_or(&slide.dir)
        .display()
        .to_string();

    let custom_path = slide
        .conf
        .custom_path
        .clone()
        .unwrap_or_default()
        .join(", ");

    let mut lines = vec![
        format!("no: {}", slide_number(project, slide)),
        format!("path: {relative_dir}"),
        format!("name: {}", slide.conf.name),
        format!("version: {}", slide.conf.version),
        format!(
            "type: {}",
            if slide.conf.type_.is_marp() {
                "marp"
            } else {
                "ipe"
            }
        ),
        format!("draft: {}", slide.conf.draft.unwrap_or(false)),
        format!(
            "secret: {}",
            slide.conf.secret.clone().unwrap_or_else(|| "-".to_string())
        ),
        format!(
            "custom_path: {}",
            if custom_path.is_empty() {
                "-"
            } else {
                &custom_path
            }
        ),
        format!(
            "description: {}",
            slide
                .conf
                .description
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "-".to_string())
        ),
        "urls:".to_string(),
    ];

    for version in versions {
        lines.push(format!("  v{}:", version.conf.version));
        let plan = PublishPlan::for_slide(project, &version);
        let primary_alias = plan.alias_stems.first();

        if version.dir == slide.dir {
            match plan.strategy {
                PathStrategy::Legacy => {
                    for url in plan
                        .html_stems
                        .iter()
                        .map(|stem| join_url(&project.conf.base_url, &stem))
                    {
                        lines.push(format!("    html: {url}"));
                    }

                    for url in plan
                        .latest_pdf_aliases
                        .iter()
                        .map(|file| join_url(&project.conf.base_url, &file))
                    {
                        lines.push(format!("    pdf_latest: {url}"));
                    }
                }
                PathStrategy::CanonicalWithRedirects => {
                    let html_path = primary_alias.unwrap_or(&plan.canonical_stem);
                    lines.push(format!(
                        "    html: {}",
                        join_url(&project.conf.base_url, &format!("{html_path}/"))
                    ));

                    if let Some(alias) = primary_alias {
                        lines.push(format!(
                            "    pdf_latest: {}",
                            join_url(&project.conf.base_url, &format!("{alias}/pdf/"))
                        ));
                    }
                }
            }
        }

        match plan.strategy {
            PathStrategy::Legacy => {
                for url in plan
                    .versioned_pdf_stems
                    .iter()
                    .map(|stem| join_url(&project.conf.base_url, &format!("{stem}.pdf")))
                {
                    lines.push(format!("    pdf: {url}"));
                }
            }
            PathStrategy::CanonicalWithRedirects => {
                if let Some(alias) = primary_alias {
                    lines.push(format!(
                        "    html: {}",
                        join_url(
                            &project.conf.base_url,
                            &format!("{alias}/v{}/", version.conf.version)
                        )
                    ));
                    lines.push(format!(
                        "    pdf: {}",
                        join_url(
                            &project.conf.base_url,
                            &format!("{alias}/pdf/v{}/", version.conf.version)
                        )
                    ));
                } else {
                    lines.push(format!(
                        "    html: {}",
                        join_url(
                            &project.conf.base_url,
                            &format!("{}/v{}/", plan.canonical_stem, version.conf.version)
                        )
                    ));
                    lines.push(format!(
                        "    pdf: {}",
                        join_url(
                            &project.conf.base_url,
                            &format!("{}/pdf/v{}/", plan.canonical_stem, version.conf.version)
                        )
                    ));
                }
            }
        }
    }

    Ok(lines.join("\n"))
}

fn slide_number(project: &Project, slide: &Slide) -> usize {
    project
        .slides
        .iter()
        .position(|candidate| candidate.dir == slide.dir)
        .map(|idx| idx + 1)
        .unwrap_or(0)
}

fn join_url(base_url: &str, path: &str) -> String {
    format!("{}/{}", base_url.trim_end_matches('/'), path)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use crate::{
        config::SlideType,
        project::Project,
        subcommand::{add::add, init::init, version::bump},
    };

    use super::{render, resolve_selector, selection_number, selection_row};

    #[test]
    fn selection_rows_include_searchable_metadata_and_status() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        init(root).unwrap();
        let project = Project::get(root.to_path_buf()).unwrap();
        add(&project, "alpha".to_string(), false, false, SlideType::Marp).unwrap();
        add(&project, "beta".to_string(), true, false, SlideType::Ipe).unwrap();
        add(&project, "gamma".to_string(), true, true, SlideType::Marp).unwrap();

        let project = Project::get(root.to_path_buf()).unwrap();
        let mut slide = project.get_slide_root(Path::new("src/alpha")).unwrap();
        slide.conf.description = Some("研究会\n概要\t詳細".to_string());

        let row = selection_row(&project, 0, &slide);
        assert_eq!(row, "1\talpha\tv1\tMarp\tPublic\t研究会 概要 詳細");
        assert_eq!(selection_number(&row).unwrap(), 1);

        let slide = project.get_slide_root(Path::new("src/beta")).unwrap();
        assert!(selection_row(&project, 1, &slide).contains("\tIpe\tUnlisted\t"));

        let slide = project.get_slide_root(Path::new("src/gamma")).unwrap();
        assert!(selection_row(&project, 2, &slide).contains("\tMarp\tDraft\t"));
    }

    #[test]
    fn selection_number_rejects_invalid_output() {
        assert!(selection_number("").is_err());
        assert!(selection_number("0\talpha").is_err());
        assert!(selection_number("src/alpha\talpha").is_err());
    }

    #[test]
    fn test_resolve_selector_accepts_slide_number() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        init(root).unwrap();
        let project = Project::get(root.to_path_buf()).unwrap();
        add(&project, "alpha".to_string(), false, false, SlideType::Marp).unwrap();

        let project = Project::get(root.to_path_buf()).unwrap();
        let slide = resolve_selector(&project, "1").unwrap();

        assert_eq!(slide.conf.name, "alpha");
    }

    #[test]
    fn test_render_includes_urls_for_each_version() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        init(root).unwrap();
        let config = root.join("config.toml");
        let config_str = std::fs::read_to_string(&config).unwrap();
        let config_str =
            config_str.replace("https://example.com/", "https://slides.example.com/base/");
        std::fs::write(&config, config_str).unwrap();

        let project = Project::get(root.to_path_buf()).unwrap();
        add(&project, "intro".to_string(), false, false, SlideType::Marp).unwrap();
        let slide_conf_path = root.join("src/intro/slide.toml");
        let slide_conf = std::fs::read_to_string(&slide_conf_path).unwrap();
        let slide_conf = slide_conf.replace("custom_path = []", "custom_path = [\"talks\"]");
        std::fs::write(&slide_conf_path, slide_conf).unwrap();

        bump(
            &Project::get(root.to_path_buf()).unwrap(),
            PathBuf::from("src/intro"),
        )
        .unwrap();

        let project = Project::get(root.to_path_buf()).unwrap();
        let output = render(
            &project,
            &project.get_slide_root(Path::new("src/intro")).unwrap(),
        )
        .unwrap();

        eprintln!("{output}");

        assert!(output.contains("no: 1"));
        assert!(output.contains("path: src/intro"));
        assert!(output.contains("  v1:"));
        assert!(output.contains("    pdf: https://slides.example.com/base/talks/pdf/v1/"));
        assert!(output.contains("  v2:"));
        assert!(output.contains("    html: https://slides.example.com/base/talks"));
        assert!(output.contains("    pdf_latest: https://slides.example.com/base/talks/pdf/"));
        assert!(output.contains("    pdf: https://slides.example.com/base/talks/pdf/v2/"));
    }

    #[test]
    fn test_render_uses_alias_urls_for_canonical_strategy() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        init(root).unwrap();
        let config = root.join("config.toml");
        let config_str = std::fs::read_to_string(&config).unwrap();
        let config_str = config_str
            .replace("https://example.com/", "https://slides.example.com/base/")
            .replace(
                "path_strategy = \"legacy\"",
                "path_strategy = \"canonical-with-redirects\"",
            );
        std::fs::write(&config, config_str).unwrap();

        let project = Project::get(root.to_path_buf()).unwrap();
        add(&project, "intro".to_string(), true, false, SlideType::Marp).unwrap();
        let slide_conf_path = root.join("src/intro/slide.toml");
        let slide_conf = std::fs::read_to_string(&slide_conf_path).unwrap();
        let slide_conf = slide_conf.replace("custom_path = []", "custom_path = [\"talks\"]");
        std::fs::write(&slide_conf_path, slide_conf).unwrap();

        bump(
            &Project::get(root.to_path_buf()).unwrap(),
            PathBuf::from("src/intro"),
        )
        .unwrap();

        let project = Project::get(root.to_path_buf()).unwrap();
        let output = render(
            &project,
            &project.get_slide_root(Path::new("src/intro")).unwrap(),
        )
        .unwrap();

        assert!(output.contains("    html: https://slides.example.com/base/talks"));
        assert!(output.contains("    html: https://slides.example.com/base/talks/v1/"));
        assert!(output.contains("    html: https://slides.example.com/base/talks/v2/"));
        assert!(output.contains("    pdf_latest: https://slides.example.com/base/talks/pdf/"));
        assert!(output.contains("    pdf: https://slides.example.com/base/talks/pdf/v1/"));
        assert!(output.contains("    pdf: https://slides.example.com/base/talks/pdf/v2/"));
    }
}

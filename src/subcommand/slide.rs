use std::{
    fmt,
    io::{self, IsTerminal},
    path::Path,
};

use anyhow::bail;
use inquire::{InquireError, Select};

use crate::{
    config::PathStrategy, path::PublishPlan, project::Project, slide::Slide,
    template::PublishedSlide,
};

use super::table::format_rows;

pub fn show(project: &Project, selector: &str, verbose: bool) -> anyhow::Result<()> {
    let slide = resolve_selector(project, selector)?;
    println!("{}", render_output(project, &slide, verbose)?);
    Ok(())
}

pub fn show_interactive(project: &Project, verbose: bool) -> anyhow::Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() || !io::stderr().is_terminal() {
        bail!("Specify a slide number or path in non-interactive environments");
    }

    if let Some(slide) = select_slide(project)? {
        println!("{}", render_output(project, &slide, verbose)?);
    }
    Ok(())
}

#[derive(Debug)]
struct SlideCandidate {
    index: usize,
    label: String,
}

impl fmt::Display for SlideCandidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label)
    }
}

fn select_slide(project: &Project) -> anyhow::Result<Option<Slide>> {
    if project.slides.is_empty() {
        bail!("No managed slides found");
    }

    let candidates = slide_candidates(project);

    match Select::new("Slide:", candidates)
        .with_help_message("Type to search, Enter to select, Esc to cancel")
        .prompt()
    {
        Ok(candidate) => project.get_slide_by_index(candidate.index).map(Some),
        Err(InquireError::OperationCanceled | InquireError::OperationInterrupted) => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn slide_candidates(project: &Project) -> Vec<SlideCandidate> {
    let rows = project
        .slides
        .iter()
        .enumerate()
        .map(|(index, slide)| selection_row(project, index, slide))
        .collect::<Vec<_>>();

    format_rows(&rows)
        .into_iter()
        .enumerate()
        .map(|(index, label)| SlideCandidate { index, label })
        .collect()
}

pub(super) fn slide_status(project: &Project, slide: &Slide) -> &'static str {
    if slide.conf.draft.unwrap_or(false) {
        "Draft"
    } else if PublishedSlide::from_slide(project, slide).public {
        "Public"
    } else {
        "Unlisted"
    }
}

pub(super) fn slide_kind(slide: &Slide) -> &'static str {
    if slide.conf.type_.is_marp() {
        "Marp"
    } else {
        "Ipe"
    }
}

fn selection_row(project: &Project, index: usize, slide: &Slide) -> [String; 6] {
    [
        (index + 1).to_string(),
        single_line(&slide.conf.name),
        format!("v{}", slide.conf.version),
        slide_kind(slide).to_string(),
        slide_status(project, slide).to_string(),
        single_line(slide.conf.description.as_deref().unwrap_or_default()),
    ]
}

// Keep one candidate per line, even when metadata contains newlines or terminal controls.
fn single_line(value: &str) -> String {
    value
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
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

fn render_output(project: &Project, slide: &Slide, verbose: bool) -> anyhow::Result<String> {
    if verbose {
        render(project, slide)
    } else {
        render_summary(project, slide)
    }
}

fn render_summary(project: &Project, slide: &Slide) -> anyhow::Result<String> {
    let path = slide
        .dir
        .strip_prefix(&project.root_dir)
        .unwrap_or(&slide.dir);
    let description = single_line(slide.conf.description.as_deref().unwrap_or_default());
    let description = if description.trim().is_empty() {
        "-"
    } else {
        description.trim()
    };
    let mut lines = vec![
        single_line(&slide.conf.name),
        format!("  Path:         {}", path.display()),
        format!("  Type:         {}", slide_kind(slide)),
        format!("  Version:      v{}", slide.conf.version),
        format!("  Status:       {}", slide_status(project, slide)),
        format!("  Description:  {description}"),
        String::new(),
        "Latest".to_string(),
    ];

    let links = slide_links(project, slide)?;
    if links.latest.pdf.is_empty() {
        lines.push("  Not published (Draft)".to_string());
    } else {
        push_summary_urls(&links.latest, "  ", &mut lines);
    }

    lines.push(String::new());
    lines.push("Versions".to_string());
    for version in links.versions {
        let suffix = if version.draft { " (Draft)" } else { "" };
        lines.push(format!("  v{}{suffix}", version.number));
        push_summary_urls(&version.urls, "    ", &mut lines);
    }
    Ok(lines.join("\n"))
}

#[derive(Default)]
pub(super) struct SlideUrls {
    pub html: String,
    pub pdf: String,
}

pub(super) struct VersionLinks {
    pub number: u8,
    pub draft: bool,
    pub urls: SlideUrls,
}

pub(super) struct SlideLinks {
    pub latest: SlideUrls,
    pub versions: Vec<VersionLinks>,
}

pub(super) fn slide_links(project: &Project, slide: &Slide) -> anyhow::Result<SlideLinks> {
    let root_plan = PublishPlan::for_slide(project, slide);
    let root_draft = slide.conf.draft.unwrap_or(false);
    let stem = root_plan
        .alias_stems
        .first()
        .unwrap_or(&root_plan.canonical_stem);
    let latest = if root_draft {
        SlideUrls::default()
    } else {
        let (html, pdf) = match root_plan.strategy {
            PathStrategy::Legacy => (stem.clone(), format!("{stem}.pdf")),
            PathStrategy::CanonicalWithRedirects => (format!("{stem}/"), format!("{stem}/pdf/")),
        };
        make_urls(project, slide, &html, &pdf)
    };

    let mut versions = project.get_archived_slides(slide)?;
    versions.push(slide.clone());
    versions.sort_by_key(|version| std::cmp::Reverse(version.conf.version));
    let versions = versions
        .into_iter()
        .map(|version| {
            let number = version.conf.version;
            let draft = version.conf.draft.unwrap_or(false);
            // Publication skips the entire root, including its archives, when draft.
            let urls = if root_draft || draft {
                SlideUrls::default()
            } else if root_plan.strategy == PathStrategy::CanonicalWithRedirects {
                make_urls(
                    project,
                    &version,
                    &format!("{stem}/v{number}/"),
                    &format!("{stem}/pdf/v{number}/"),
                )
            } else {
                let plan = PublishPlan::for_slide(project, &version);
                match plan.strategy {
                    PathStrategy::Legacy => SlideUrls {
                        html: String::new(),
                        pdf: plan
                            .versioned_pdf_stems
                            .first()
                            .map(|pdf| join_url(&project.conf.base_url, &format!("{pdf}.pdf")))
                            .unwrap_or_default(),
                    },
                    PathStrategy::CanonicalWithRedirects => {
                        let stem = &plan.canonical_stem;
                        make_urls(
                            project,
                            &version,
                            &format!("{stem}/v{number}/"),
                            &format!("{stem}_v{number}.pdf"),
                        )
                    }
                }
            };
            VersionLinks {
                number,
                draft,
                urls,
            }
        })
        .collect();
    Ok(SlideLinks { latest, versions })
}

fn make_urls(project: &Project, slide: &Slide, html: &str, pdf: &str) -> SlideUrls {
    SlideUrls {
        html: if slide.conf.type_.is_marp() {
            join_url(&project.conf.base_url, html)
        } else {
            String::new()
        },
        pdf: join_url(&project.conf.base_url, pdf),
    }
}

fn push_summary_urls(urls: &SlideUrls, indent: &str, lines: &mut Vec<String>) {
    if !urls.html.is_empty() {
        lines.push(format!("{indent}HTML: {}", urls.html));
    }
    if !urls.pdf.is_empty() {
        lines.push(format!("{indent}PDF:  {}", urls.pdf));
    }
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
                        .map(|stem| join_url(&project.conf.base_url, stem))
                    {
                        lines.push(format!("    html: {url}"));
                    }

                    for url in plan
                        .latest_pdf_aliases
                        .iter()
                        .map(|file| join_url(&project.conf.base_url, file))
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

    use super::{render, render_summary, resolve_selector, selection_row, slide_candidates};
    use unicode_width::UnicodeWidthStr;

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
        assert_eq!(
            row,
            ["1", "alpha", "v1", "Marp", "Public", "研究会 概要 詳細"].map(str::to_string)
        );

        let slide = project.get_slide_root(Path::new("src/beta")).unwrap();
        let row = selection_row(&project, 1, &slide);
        assert_eq!(row[3], "Ipe");
        assert_eq!(row[4], "Unlisted");

        let slide = project.get_slide_root(Path::new("src/gamma")).unwrap();
        let row = selection_row(&project, 2, &slide);
        assert_eq!(row[3], "Marp");
        assert_eq!(row[4], "Draft");
    }

    #[test]
    fn candidates_align_columns_and_preserve_slide_indices() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        init(root).unwrap();
        let project = Project::get(root.to_path_buf()).unwrap();
        add(&project, "alpha".to_string(), false, false, SlideType::Marp).unwrap();
        add(&project, "日本語".to_string(), true, false, SlideType::Marp).unwrap();

        let project = Project::get(root.to_path_buf()).unwrap();
        let candidates = slide_candidates(&project);
        assert_eq!(candidates.len(), 2);

        let mut version_columns = Vec::new();
        for (index, candidate) in candidates.iter().enumerate() {
            assert_eq!(candidate.index, index);
            assert!(candidate.label.contains(&project.slides[index].conf.name));
            let (prefix, _) = candidate.label.split_once("v1").unwrap();
            version_columns.push(prefix.width());
        }
        assert_eq!(version_columns[0], version_columns[1]);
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
    fn summary_has_latest_links_and_descending_versions() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        init(root).unwrap();
        let project = Project::get(root.to_path_buf()).unwrap();
        add(&project, "intro".to_string(), true, false, SlideType::Marp).unwrap();
        bump(
            &Project::get(root.to_path_buf()).unwrap(),
            PathBuf::from("src/intro"),
        )
        .unwrap();

        let project = Project::get(root.to_path_buf()).unwrap();
        let slide = project.get_slide_root(Path::new("src/intro")).unwrap();
        let stem = slide.conf.secret.as_ref().unwrap();
        let summary = render_summary(&project, &slide).unwrap();
        assert!(summary.starts_with("intro\n  Path:"));
        assert!(summary.contains("Status:       Unlisted"));
        assert!(summary.contains(&format!(
            "Latest\n  HTML: {}/{}/\n  PDF:  {}/{}/pdf/",
            project.conf.base_url.trim_end_matches('/'),
            stem,
            project.conf.base_url.trim_end_matches('/'),
            stem
        )));
        assert!(summary.find("  v2\n").unwrap() < summary.find("  v1\n").unwrap());
        assert!(!summary.contains("secret:"));
        assert!(!summary.contains("custom_path:"));
    }

    #[test]
    fn summary_omits_html_for_ipe_and_links_for_drafts() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        init(root).unwrap();
        let project = Project::get(root.to_path_buf()).unwrap();
        add(&project, "figure".to_string(), false, false, SlideType::Ipe).unwrap();
        add(&project, "draft".to_string(), true, true, SlideType::Marp).unwrap();
        let project = Project::get(root.to_path_buf()).unwrap();

        let ipe = render_summary(
            &project,
            &project.get_slide_root(Path::new("src/figure")).unwrap(),
        )
        .unwrap();
        assert!(ipe.contains("Type:         Ipe"));
        assert!(ipe.contains("PDF:"));
        assert!(!ipe.contains("HTML:"));

        let draft = render_summary(
            &project,
            &project.get_slide_root(Path::new("src/draft")).unwrap(),
        )
        .unwrap();
        assert!(draft.contains("Not published (Draft)"));
        assert!(draft.contains("v1 (Draft)"));
        assert!(!draft.contains("https://"));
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

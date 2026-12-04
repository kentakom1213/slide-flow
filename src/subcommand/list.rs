use crate::{config::SlideType, project::Project};

use super::table::format_rows;

pub fn list(project: &Project) -> anyhow::Result<()> {
    println!("{}", render(project));
    Ok(())
}

fn render(project: &Project) -> String {
    let rows = std::iter::once([
        "no".to_string(),
        "name".to_string(),
        "version".to_string(),
        "type".to_string(),
        "draft".to_string(),
    ])
    .chain(project.slides.iter().enumerate().map(|(idx, slide)| {
        [
            (idx + 1).to_string(),
            slide.conf.name.clone(),
            slide.conf.version.to_string(),
            slide_type_label(&slide.conf.type_).to_string(),
            slide.conf.draft.unwrap_or(false).to_string(),
        ]
    }))
    .collect::<Vec<_>>();

    format_rows(&rows).join("\n")
}

fn slide_type_label(type_: &SlideType) -> &'static str {
    match type_ {
        SlideType::Marp => "marp",
        SlideType::Ipe => "ipe",
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        config::SlideType,
        project::Project,
        subcommand::{add::add, init::init},
    };

    use super::render;

    #[test]
    fn test_render_lists_slides_as_aligned_table() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        init(root).unwrap();

        let project = Project::get(root.to_path_buf()).unwrap();
        add(&project, "alpha".to_string(), false, false, SlideType::Marp).unwrap();
        add(&project, "日本語".to_string(), false, true, SlideType::Ipe).unwrap();

        let project = Project::get(root.to_path_buf()).unwrap();
        let output = render(&project);

        assert_eq!(
            output,
            "no  name    version  type  draft\n1   alpha   1        marp  false\n2   日本語  1        ipe   true"
        );
    }
}

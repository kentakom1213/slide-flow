use std::{fs, process::Command};

use slide_flow::{
    config::SlideType,
    project::Project,
    subcommand::{add::add, dashboard::dashboard, init::init, version::bump},
};

#[test]
fn private_catalog_contains_all_statuses_and_real_versions() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init(root).unwrap();
    let project = Project::get(root.to_path_buf()).unwrap();
    add(&project, "public".into(), false, false, SlideType::Marp).unwrap();
    add(&project, "unlisted".into(), true, false, SlideType::Marp).unwrap();
    add(&project, "draft".into(), true, true, SlideType::Ipe).unwrap();
    bump(
        &Project::get(root.to_path_buf()).unwrap(),
        "src/unlisted".into(),
    )
    .unwrap();
    let project = Project::get(root.to_path_buf()).unwrap();
    dashboard(&project, None, false).unwrap();

    let path = root.join(".slide-flow/dashboard.html");
    let html = fs::read_to_string(&path).unwrap();
    for status in ["Public", "Unlisted", "Draft"] {
        assert!(html.contains(&format!("data-status=\"{status}\"")));
    }
    let unlisted = project
        .slides
        .iter()
        .find(|s| s.conf.name == "unlisted")
        .unwrap();
    let secret = unlisted.conf.secret.as_ref().unwrap();
    assert!(html.contains(&format!("/{secret}/pdf/v1/")));
    assert!(html.contains(&format!("/{secret}/pdf/v2/")));
    assert!(html.contains(&format!("/{secret}/ogp.png\"")));
    assert!(html.contains("/public/ogp.png\""));
    assert!(html.contains("referrerpolicy=\"no-referrer\""));
    assert!(!html.contains("Contains unlisted slide URLs."));
    let draft = project
        .slides
        .iter()
        .find(|s| s.conf.name == "draft")
        .unwrap();
    assert!(!html.contains(draft.conf.secret.as_ref().unwrap()));
    assert!(!html.contains(&format!("/{secret}/pdf/v3/")));
    assert!(!root.join("output/index.html").exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn refuses_public_and_symlinked_public_destinations() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init(root).unwrap();
    fs::create_dir_all(root.join("output")).unwrap();
    let project = Project::get(root.to_path_buf()).unwrap();
    assert!(dashboard(&project, Some(&root.join("output/private.html")), false).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("output"), root.join("alias")).unwrap();
        assert!(dashboard(&project, Some(&root.join("alias/private.html")), false).is_err());
    }
    assert!(!root.join("output/private.html").exists());
}

#[test]
fn cli_can_write_to_external_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init(root).unwrap();
    let external = tempfile::tempdir().unwrap();
    let output = external.path().join("index.html");
    let result = Command::new(env!("CARGO_BIN_EXE_slide-flow"))
        .current_dir(root)
        .args(["project", "dashboard", "--output"])
        .arg(&output)
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result);
    assert!(fs::read_to_string(output)
        .unwrap()
        .contains("Private dashboard"));
}

#[test]
fn dashboard_defaults_to_newest_git_update_date() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init(root).unwrap();

    let git = |args: &[&str], date: &str| {
        let output = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Dashboard Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
    };

    let old = "2024-01-01T00:00:00Z";
    let new = "2024-01-02T00:00:00Z";
    let edited = "2024-01-03T00:00:00Z";
    git(&["init", "-q"], old);
    let project = Project::get(root.to_path_buf()).unwrap();
    add(&project, "z-old".into(), false, false, SlideType::Marp).unwrap();
    git(&["add", "--", "src/z-old"], old);
    git(&["commit", "-qm", "Add old slide"], old);
    add(&project, "a-new".into(), false, false, SlideType::Marp).unwrap();
    git(&["add", "--", "src/a-new"], new);
    git(&["commit", "-qm", "Add new slide"], new);
    fs::write(root.join("src/z-old/slide.md"), "# edited").unwrap();
    git(&["add", "--", "src/z-old"], edited);
    git(&["commit", "-qm", "Edit old slide"], edited);
    add(
        &project,
        "zz-untracked".into(),
        false,
        false,
        SlideType::Marp,
    )
    .unwrap();

    let project = Project::get(root.to_path_buf()).unwrap();
    dashboard(&project, None, false).unwrap();
    let html = fs::read_to_string(root.join(".slide-flow/dashboard.html")).unwrap();
    assert!(html.contains("value=\"updated-desc\" selected"));
    assert!(html.contains("value=\"created-desc\""));
    assert!(html.contains("data-created=\"1704067200\" data-updated=\"1704240000\""));
    assert!(html.contains("data-created=\"1704153600\" data-updated=\"1704153600\""));
    assert!(html.contains("data-created=\"0\" data-updated=\"0\""));
    assert!(html.contains("data-created=\"1704067200\""));
    assert!(html.contains("data-created=\"1704153600\""));
    assert!(html.contains("data-created=\"0\""));
    let new = html.find("class=\"title\">a-new</strong>").unwrap();
    let old = html.find("class=\"title\">z-old</strong>").unwrap();
    let unknown = html.find("class=\"title\">zz-untracked</strong>").unwrap();
    assert!(old < new && new < unknown);
}

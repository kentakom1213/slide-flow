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
    bump(&Project::get(root.to_path_buf()).unwrap(), "src/unlisted".into()).unwrap();
    let project = Project::get(root.to_path_buf()).unwrap();
    dashboard(&project, None, false).unwrap();

    let path = root.join(".slide-flow/dashboard.html");
    let html = fs::read_to_string(&path).unwrap();
    for status in ["Public", "Unlisted", "Draft"] {
        assert!(html.contains(&format!("data-status=\"{status}\"")));
    }
    let unlisted = project.slides.iter().find(|s| s.conf.name == "unlisted").unwrap();
    let secret = unlisted.conf.secret.as_ref().unwrap();
    assert!(html.contains(&format!("/{secret}/pdf/v1/")));
    assert!(html.contains(&format!("/{secret}/pdf/v2/")));
    assert!(html.contains(&format!("/{secret}/ogp.png\"")));
    assert!(html.contains("/public/ogp.png\""));
    assert!(html.contains("referrerpolicy=\"no-referrer\""));
    assert!(!html.contains("Contains unlisted slide URLs."));
    let draft = project.slides.iter().find(|s| s.conf.name == "draft").unwrap();
    assert!(!html.contains(draft.conf.secret.as_ref().unwrap()));
    assert!(!html.contains(&format!("/{secret}/pdf/v3/")));
    assert!(!root.join("output/index.html").exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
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
    assert!(fs::read_to_string(output).unwrap().contains("Private dashboard"));
}

use std::process::Command;

use slide_flow::{
    config::SlideType,
    project::Project,
    subcommand::{add::add, init::init},
};

#[test]
fn show_requires_selector_without_a_terminal() {
    let tmp = tempfile::tempdir().unwrap();
    init(tmp.path()).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_slide-flow"))
        .current_dir(tmp.path())
        .args(["slide", "show"])
        .output()
        .unwrap();

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("non-interactive"));
}

#[test]
fn explicit_selectors_work_without_a_terminal() {
    let tmp = tempfile::tempdir().unwrap();
    init(tmp.path()).unwrap();
    let project = Project::get(tmp.path().to_path_buf()).unwrap();
    add(&project, "alpha".to_string(), false, false, SlideType::Marp).unwrap();

    for selector in ["1", "src/alpha"] {
        let output = Command::new(env!("CARGO_BIN_EXE_slide-flow"))
            .current_dir(tmp.path())
            .args(["slide", "show", selector])
            .output()
            .unwrap();

        assert!(output.status.success(), "{:?}", output);
        assert!(String::from_utf8_lossy(&output.stdout).starts_with("alpha\n"));
        assert!(String::from_utf8_lossy(&output.stdout).contains("Latest"));

        let verbose = Command::new(env!("CARGO_BIN_EXE_slide-flow"))
            .current_dir(tmp.path())
            .args(["slide", "show", selector, "--verbose"])
            .output()
            .unwrap();
        assert!(verbose.status.success(), "{:?}", verbose);
        assert!(String::from_utf8_lossy(&verbose.stdout).contains("name: alpha"));
    }
}

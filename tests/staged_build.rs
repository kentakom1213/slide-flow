#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output},
};

use slide_flow::{
    config::SlideType,
    project::Project,
    subcommand::{add::add, init::init},
};

fn setup(root: &Path) {
    init(root).unwrap();
    let mut project = Project::get(root.to_path_buf()).unwrap();
    add(&project, "first".to_string(), false, false, SlideType::Marp).unwrap();
    add(
        &project,
        "second".to_string(),
        false,
        false,
        SlideType::Marp,
    )
    .unwrap();
    project.conf.build.marp_binary = root.join("fake-marp").to_str().unwrap().to_string();
    fs::write(
        root.join("config.toml"),
        toml::to_string(&project.conf).unwrap(),
    )
    .unwrap();
}

fn renderer(root: &Path, body: &str) {
    let script = root.join("fake-marp");
    let prefix = r#"#!/bin/sh
set -eu
if [ "$1" = "--version" ]; then
    echo fake-marp-1
    exit 0
fi
printf 'render\n' >> render.log
while [ "$#" -gt 0 ]; do
    if [ "$1" = "-o" ]; then
        out="$2"
        shift 2
    else
        shift
    fi
done
mkdir -p "$(dirname "$out")"
"#;
    fs::write(&script, format!("{prefix}{body}\n")).unwrap();
    fs::set_permissions(script, fs::Permissions::from_mode(0o755)).unwrap();
}

fn build(root: &Path, target: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_slide-flow"))
        .current_dir(root)
        .args(["build", target, "--concurrent", "2", "--no-optimize-images"])
        .output()
        .unwrap()
}

fn assert_success(output: Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn render_failure_and_missing_output_preserve_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    setup(root);
    renderer(root, "printf old > \"$out\"");
    assert_success(build(root, "--all"));
    let first = root.join("output/first_v1.pdf");
    let second = root.join("output/second_v1.pdf");
    let index = root.join("output/index.html");
    let old_index = fs::read(&index).unwrap();

    renderer(root, "printf broken > \"$out\"; exit 7");
    assert!(!build(root, "--all").status.success());
    assert_eq!(fs::read(&first).unwrap(), b"old");
    assert_eq!(fs::read(&second).unwrap(), b"old");
    assert_eq!(fs::read(&index).unwrap(), old_index);

    // A renderer returning success without producing files must not be able
    // to pass validation using old copies of the selected slide's outputs.
    renderer(root, "exit 0");
    assert!(!build(root, "src/first").status.success());
    assert_eq!(fs::read(&first).unwrap(), b"old");

    renderer(root, "printf new > \"$out\"");
    assert_success(build(root, "src/first"));
    assert_eq!(fs::read(&first).unwrap(), b"new");
    assert_eq!(fs::read(&second).unwrap(), b"old");
}

#[test]
fn full_build_removes_stale_nested_outputs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    setup(root);
    renderer(root, "printf data > \"$out\"");
    assert_success(build(root, "--all"));
    let stale = root.join("output/first/v99/index.html");
    fs::create_dir_all(stale.parent().unwrap()).unwrap();
    fs::write(&stale, "stale").unwrap();
    assert_success(build(root, "--all"));
    assert!(!stale.exists());
}

#[test]
fn incremental_build_skips_unchanged_and_rebuilds_only_changed_slide() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    setup(root);
    renderer(root, "printf data > \"$out\"");
    assert_success(build(root, "--all"));
    let log = root.join("render.log");
    let first_count = fs::read_to_string(&log).unwrap().lines().count();
    assert!(first_count > 0);
    assert_success(build(root, "--all"));
    assert_eq!(
        fs::read_to_string(&log).unwrap().lines().count(),
        first_count
    );

    fs::write(root.join("src/first/slide.md"), "# changed").unwrap();
    assert_success(build(root, "--all"));
    let second_count = fs::read_to_string(&log).unwrap().lines().count();
    assert!(second_count > first_count && second_count - first_count < first_count);

    fs::remove_file(root.join("output/first_v1.pdf")).unwrap();
    assert_success(build(root, "--all"));
    assert_eq!(
        fs::read_to_string(&log).unwrap().lines().count() - second_count,
        second_count - first_count
    );

    let before = fs::read_to_string(&log).unwrap().lines().count();
    assert_success(
        Command::new(env!("CARGO_BIN_EXE_slide-flow"))
            .current_dir(root)
            .args(["build", "--all", "--force", "--no-optimize-images"])
            .output()
            .unwrap(),
    );
    assert_eq!(
        fs::read_to_string(&log).unwrap().lines().count() - before,
        first_count
    );
}

#[test]
fn corrupt_output_and_missing_state_trigger_rebuild() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    setup(root);
    renderer(root, "printf data > \"$out\"");
    assert_success(build(root, "--all"));
    let log = root.join("render.log");
    let count = || fs::read_to_string(&log).unwrap().lines().count();
    let initial = count();

    let pdf = root.join("output/second_v1.pdf");
    fs::write(&pdf, "oops").unwrap();
    assert_success(build(root, "--all"));
    assert_eq!(fs::read_to_string(&pdf).unwrap(), "data");
    assert!(count() > initial && count() < initial * 2);

    let before = count();
    fs::remove_file(root.join(".slide-flow/build-state.toml")).unwrap();
    assert_success(build(root, "--all"));
    assert_eq!(count() - before, initial);

    let before = count();
    fs::write(root.join(".slide-flow/build-state.toml"), "not valid toml").unwrap();
    assert_success(build(root, "--all"));
    assert_eq!(count() - before, initial);
}

#[test]
fn unrelated_support_and_parent_path_prose_do_not_invalidate_other_slides() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    setup(root);
    renderer(root, "printf data > \"$out\"");
    fs::write(root.join("src/first/slide.md"), "# first").unwrap();
    fs::write(
        root.join("src/second/slide.md"),
        "# second\nThe syntax is ../example.",
    )
    .unwrap();
    fs::create_dir(root.join("src/support")).unwrap();
    fs::write(root.join("src/support/note.txt"), "old").unwrap();
    assert_success(build(root, "--all"));
    let log = root.join("render.log");
    let count = || fs::read_to_string(&log).unwrap().lines().count();
    let initial = count();
    fs::write(root.join("src/support/note.txt"), "new").unwrap();
    assert_success(build(root, "--all"));
    assert_eq!(count(), initial);
    fs::write(root.join("src/first/slide.md"), "# changed").unwrap();
    assert_success(build(root, "--all"));
    assert_eq!(count() - initial, initial / 2);
}

#[test]
fn shared_relative_reference_invalidates_only_its_consumers() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    setup(root);
    renderer(root, "printf data > \"$out\"");
    fs::create_dir(root.join("src/support")).unwrap();
    fs::write(root.join("src/support/image.svg"), "<svg/>").unwrap();
    fs::write(
        root.join("src/first/slide.md"),
        "![shared](../support/image.svg)",
    )
    .unwrap();
    fs::write(root.join("src/second/slide.md"), "# unrelated").unwrap();
    assert_success(build(root, "--all"));
    let log = root.join("render.log");
    let count = || fs::read_to_string(&log).unwrap().lines().count();
    let initial = count();
    fs::write(root.join("src/support/image.svg"), "<svg><rect/></svg>").unwrap();
    assert_success(build(root, "--all"));
    assert_eq!(count() - initial, initial / 2);
}

#[test]
fn versioned_and_latest_pdf_share_one_render() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    setup(root);
    let conf_path = root.join("config.toml");
    let mut project = Project::get(root.to_path_buf()).unwrap();
    project.conf.build.path_strategy = slide_flow::config::PathStrategy::Legacy;
    fs::write(&conf_path, toml::to_string(&project.conf).unwrap()).unwrap();
    renderer(root, "printf '%s' \"$out\" > \"$out\"");
    assert_success(build(root, "--all"));
    let versioned = fs::read(root.join("output/first_v1.pdf")).unwrap();
    assert_eq!(versioned, fs::read(root.join("output/first.pdf")).unwrap());
    assert_eq!(fs::read_to_string(root.join("render.log")).unwrap().lines().count(), 4);
}

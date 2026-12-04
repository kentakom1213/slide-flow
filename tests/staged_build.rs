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
        input="$1"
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
    let project = Project::get(root.to_path_buf()).unwrap();
    for slide in project.slides {
        let mut conf = slide.conf;
        conf.path_strategy = Some(slide_flow::config::PathStrategy::Legacy);
        fs::write(
            slide.dir.join("slide.toml"),
            toml::to_string(&conf).unwrap(),
        )
        .unwrap();
    }
    renderer(root, "printf '%s' \"$out\" > \"$out\"");
    assert_success(build(root, "--all"));
    let versioned = fs::read(root.join("output/first_v1.pdf")).unwrap();
    assert_eq!(versioned, fs::read(root.join("output/first.pdf")).unwrap());
    assert_eq!(
        fs::read_to_string(root.join("render.log"))
            .unwrap()
            .lines()
            .count(),
        4
    );
}

#[test]
fn canonical_ogp_paths_share_one_render() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    setup(root);
    renderer(root, "printf '%s' \"$out\" > \"$out\"");
    assert_success(build(root, "--all"));
    let index = fs::read_to_string(root.join("output/index.html")).unwrap();
    assert!(index.contains("./first/ogp.png"));
    assert!(index.contains("./second/ogp.png"));
    assert_eq!(
        fs::read(root.join("output/first/ogp.png")).unwrap(),
        fs::read(root.join("output/first/v1/ogp.png")).unwrap()
    );
    assert_eq!(
        fs::read_to_string(root.join("render.log"))
            .unwrap()
            .lines()
            .count(),
        8
    );
}

#[test]
fn shared_assets_survive_until_last_slide_stops_referencing_them() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    setup(root);
    let mut project = Project::get(root.to_path_buf()).unwrap();
    project.conf.images.png.enabled = false;
    fs::write(
        root.join("config.toml"),
        toml::to_string(&project.conf).unwrap(),
    )
    .unwrap();
    renderer(
        root,
        "case \"$out\" in *.html) cat \"$input\" > \"$out\";; *) printf data > \"$out\";; esac",
    );
    fs::write(root.join("src/first/images/a.png"), b"same").unwrap();
    fs::write(root.join("src/second/images/b.png"), b"same").unwrap();
    fs::write(root.join("src/first/slide.md"), "![a](images/a.png)").unwrap();
    fs::write(root.join("src/second/slide.md"), "![b](images/b.png)").unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_slide-flow"))
            .current_dir(root)
            .args(["build", "--all"])
            .output()
            .unwrap()
    };
    assert_success(run());
    let name = format!("{}.png", blake3::hash(b"same").to_hex());
    let dir = root.join("output/images/optimized");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    assert!(dir.join(&name).is_file());
    for slide in ["first", "second"] {
        let html = fs::read_to_string(root.join("output").join(slide).join("index.html")).unwrap();
        assert!(html.contains(&name));
    }

    fs::write(root.join("src/first/slide.md"), "# no image").unwrap();
    assert_success(run());
    assert!(dir.join(&name).is_file());
    fs::write(root.join("src/second/slide.md"), "# no image").unwrap();
    assert_success(run());
    assert!(!dir.join(&name).exists());
}

fn cli(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_slide-flow"))
        .current_dir(root)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn default_build_and_read_only_preview() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    setup(root);
    renderer(root, "printf data > \"$out\"");
    let state = root.join(".slide-flow");
    let output = root.join("output");
    let source = root.join("src");
    let before_source = slide_flow::fingerprint::tree_digest(&source).unwrap();
    let before_state = slide_flow::fingerprint::tree_digest(&state).unwrap();
    let before_output = slide_flow::fingerprint::tree_digest(&output).unwrap();
    assert_success(cli(root, &["check"]));
    let preview = cli(root, &["build", "--dry-run", "--no-optimize-images"]);
    assert!(String::from_utf8_lossy(&preview.stdout).contains("2 slide(s) would rebuild"));
    assert_success(preview);
    assert_eq!(
        slide_flow::fingerprint::tree_digest(&state).unwrap(),
        before_state
    );
    assert_eq!(
        slide_flow::fingerprint::tree_digest(&output).unwrap(),
        before_output
    );
    assert_eq!(
        slide_flow::fingerprint::tree_digest(&source).unwrap(),
        before_source
    );
    assert!(!root.join("render.log").exists());

    assert_success(cli(root, &["build", "--no-optimize-images"]));
    let log = root.join("render.log");
    let before = fs::read(&log).unwrap();
    assert_success(cli(root, &["build", "--no-optimize-images"]));
    assert_eq!(fs::read(&log).unwrap(), before);

    fs::write(source.join("first/slide.md"), "# changed").unwrap();
    let preview = cli(root, &["build", "--dry-run", "--no-optimize-images"]);
    assert!(String::from_utf8_lossy(&preview.stdout).contains("1 slide(s) would rebuild"));
    assert_success(preview);
    assert_eq!(fs::read(&log).unwrap(), before);

    let force = cli(
        root,
        &["build", "--force", "--dry-run", "--no-optimize-images"],
    );
    assert!(String::from_utf8_lossy(&force.stdout).contains("2 slide(s) would rebuild"));
    assert_success(force);
    assert_eq!(fs::read(&log).unwrap(), before);
}

#[test]
fn clean_preserves_snapshot_unless_outputs_explicitly_requested() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    setup(root);
    renderer(root, "printf data > \"$out\"");
    assert_success(cli(root, &["build", "--no-optimize-images"]));
    let state = root.join(".slide-flow");
    let output = root.join("output");
    let before = slide_flow::fingerprint::tree_digest(&output).unwrap();
    let stale = root
        .join("src/first")
        .join(format!(".slide-flow-build-{}.md", uuid::Uuid::new_v4()));
    fs::write(&stale, "stale").unwrap();
    assert_success(cli(root, &["clean"]));
    assert!(!stale.exists());
    assert!(state.join("build-state.toml").is_file());
    assert_eq!(
        slide_flow::fingerprint::tree_digest(&output).unwrap(),
        before
    );
    assert_success(cli(root, &["clean", "--cache"]));
    assert!(!state.join("build-state.toml").exists());
    assert_eq!(
        slide_flow::fingerprint::tree_digest(&output).unwrap(),
        before
    );
    assert_success(cli(root, &["clean", "--outputs"]));
    assert!(!output.exists());
    assert!(state.join("build.lock").exists());
    assert!(root.join("src/first/slide.md").is_file());
}

#[test]
fn check_rejects_missing_publishable_input() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    setup(root);
    fs::remove_file(root.join("src/first/slide.md")).unwrap();
    assert!(!cli(root, &["check"]).status.success());
}

#[test]
fn prepare_and_refresh_preserve_user_readme() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    setup(root);
    let readme = root.join("README.md");
    fs::write(&readme, "# User-managed documentation\n").unwrap();

    for args in [
        &["prepare", "--no-build", "--no-toc", "--no-bib"][..],
        &["project", "refresh"][..],
    ] {
        assert_success(
            Command::new(env!("CARGO_BIN_EXE_slide-flow"))
                .current_dir(root)
                .args(args)
                .output()
                .unwrap(),
        );
        assert_eq!(
            fs::read_to_string(&readme).unwrap(),
            "# User-managed documentation\n"
        );
    }
    assert!(root.join("output/index.html").exists());
}

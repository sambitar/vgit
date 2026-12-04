use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use vgit_adapters::SvgAdapter;
use vgit_core::{NodeId, PropValue, SceneAdapter};

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_vgit")
}

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(binary())
        .current_dir(dir)
        .args(args)
        .env("VGIT_AUTHOR_NAME", "Tester")
        .output()
        .expect("failed to run vgit")
}

fn run_git(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("failed to run git")
}

fn success(output: &Output) -> String {
    assert!(
        output.status.success(),
        "command failed: status={:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn write_svg(path: &Path, box_fill: &str, dot_fill: &str) {
    fs::write(
        path,
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" id="canvas"><rect id="box" fill="{box_fill}"/><circle id="dot" fill="{dot_fill}"/></svg>"##
        ),
    )
    .unwrap();
}

fn replace(path: &Path, from: &str, to: &str) {
    let contents = fs::read_to_string(path).unwrap();
    fs::write(path, contents.replace(from, to)).unwrap();
}

fn parse_svg(path: &Path) -> vgit_core::SceneGraph {
    SvgAdapter::new().parse(&fs::read(path).unwrap()).unwrap()
}

fn prop<'a>(graph: &'a vgit_core::SceneGraph, id: &str, key: &str) -> &'a PropValue {
    &graph.node(&NodeId::from(id)).unwrap().props[key]
}

#[test]
fn full_cli_lifecycle_init_checkpoint_branch_merge_undo() {
    let directory = tempfile::tempdir().unwrap();
    let scene = directory.path().join("scene.svg");
    write_svg(&scene, "#000000", "#ffffff");

    success(&run(directory.path(), &["init"]));
    success(&run(
        directory.path(),
        &[
            "checkpoint",
            "scene.svg",
            "-m",
            "initial",
            "--author",
            "human",
        ],
    ));
    assert!(directory.path().join(".vgit/config.json").is_file());
    let status = success(&run(directory.path(), &["status"]));
    assert!(status.contains("On branch main"));
    assert!(status.contains("Working tree clean"));

    success(&run(directory.path(), &["branch", "feature"]));
    let branches = success(&run(directory.path(), &["branch"]));
    assert!(branches.contains("* main"));
    assert!(branches.contains("feature"));

    success(&run(directory.path(), &["switch", "feature"]));
    replace(&scene, "#ffffff", "#0000ff");
    let dirty = success(&run(directory.path(), &["status"]));
    assert!(dirty.contains("Changes not checkpointed: 1"));
    success(&run(
        directory.path(),
        &[
            "checkpoint",
            "scene.svg",
            "-m",
            "feature dot",
            "--author",
            "agent",
        ],
    ));

    success(&run(directory.path(), &["switch", "main"]));
    replace(&scene, "#000000", "#ff0000");
    success(&run(
        directory.path(),
        &["checkpoint", "scene.svg", "-m", "main box"],
    ));

    let merge = success(&run(directory.path(), &["merge", "feature"]));
    assert!(merge.contains("cleanly"));
    let graph = parse_svg(&scene);
    assert_eq!(prop(&graph, "box", "fill"), &PropValue::color("#ff0000"));
    assert_eq!(prop(&graph, "dot", "fill"), &PropValue::color("#0000ff"));
    assert!(success(&run(directory.path(), &["status"])).contains("Working tree clean"));

    let log = success(&run(directory.path(), &["log"]));
    assert!(log.contains("Merge branch 'feature' into 'main'"));
    assert!(log.contains("feature dot"));
    assert!(log.contains("agent"));

    success(&run(directory.path(), &["undo"]));
    let graph = parse_svg(&scene);
    assert_eq!(prop(&graph, "box", "fill"), &PropValue::color("#ff0000"));
    assert_eq!(prop(&graph, "dot", "fill"), &PropValue::color("#ffffff"));
    assert!(success(&run(directory.path(), &["status"])).contains("Working tree clean"));
}

#[test]
fn undo_and_redo_survive_separate_cli_processes() {
    let directory = tempfile::tempdir().unwrap();
    let scene = directory.path().join("scene.svg");
    write_svg(&scene, "#000000", "#ffffff");

    success(&run(directory.path(), &["init"]));
    success(&run(
        directory.path(),
        &["checkpoint", "scene.svg", "-m", "first"],
    ));
    replace(&scene, "#000000", "#ff0000");
    success(&run(
        directory.path(),
        &["checkpoint", "scene.svg", "-m", "second"],
    ));
    let second = success(&run(directory.path(), &["log"]))
        .lines()
        .next()
        .unwrap()
        .to_owned();
    assert!(second.contains("commit"));

    success(&run(directory.path(), &["undo"]));
    assert!(fs::read_to_string(&scene).unwrap().contains("#000000"));
    success(&run(directory.path(), &["redo"]));
    assert!(fs::read_to_string(&scene).unwrap().contains("#ff0000"));
    assert!(success(&run(directory.path(), &["status"])).contains("Working tree clean"));

    success(&run(directory.path(), &["undo"]));
    success(&run(directory.path(), &["redo"]));
    assert!(fs::read_to_string(&scene).unwrap().contains("#ff0000"));
}

#[test]
fn merge_conflict_reports_index_and_resolves_with_theirs() {
    let directory = tempfile::tempdir().unwrap();
    let scene = directory.path().join("scene.svg");
    write_svg(&scene, "#000000", "#ffffff");

    success(&run(directory.path(), &["init"]));
    success(&run(
        directory.path(),
        &["checkpoint", "scene.svg", "-m", "base"],
    ));
    success(&run(directory.path(), &["branch", "feature"]));
    success(&run(directory.path(), &["switch", "feature"]));
    replace(&scene, "#000000", "#111111");
    success(&run(
        directory.path(),
        &["checkpoint", "scene.svg", "-m", "theirs"],
    ));
    success(&run(directory.path(), &["switch", "main"]));
    replace(&scene, "#000000", "#222222");
    success(&run(
        directory.path(),
        &["checkpoint", "scene.svg", "-m", "ours"],
    ));

    let merge = run(directory.path(), &["merge", "feature"]);
    assert_eq!(merge.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&merge.stderr);
    assert!(stderr.contains("unresolved semantic conflict"));
    assert!(stderr.contains("prop:fill"));
    assert!(stderr.contains("#222222"));
    assert!(stderr.contains("#111111"));
    assert_eq!(
        prop(&parse_svg(&scene), "box", "fill"),
        &PropValue::color("#222222"),
        "working file contains the provisional ours merge"
    );

    let status = success(&run(directory.path(), &["status"]));
    assert!(status.contains("Merge in progress"));
    assert!(status.contains("Unresolved conflicts: 1"));
    assert!(directory.path().join(".vgit/merge-state.json").is_file());

    success(&run(directory.path(), &["resolve", "0", "--theirs"]));
    assert!(!directory.path().join(".vgit/merge-state.json").exists());
    assert_eq!(
        prop(&parse_svg(&scene), "box", "fill"),
        &PropValue::color("#111111")
    );
    let status = success(&run(directory.path(), &["status"]));
    assert!(status.contains("Working tree clean"));
    assert!(!status.contains("Merge in progress"));
    assert!(success(&run(directory.path(), &["log"])).contains("Merge:"));
}

#[test]
fn diff_json_and_html_outputs_are_generated_offline() {
    let directory = tempfile::tempdir().unwrap();
    let before = directory.path().join("before.svg");
    let after = directory.path().join("after.svg");
    write_svg(&before, "#000000", "#ffffff");
    write_svg(&after, "#ff0000", "#ffffff");

    let json = success(&run(
        directory.path(),
        &["diff", "before.svg", "after.svg", "--json"],
    ));
    let value: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["changes"].as_array().unwrap().len(), 1);

    let output = run(
        directory.path(),
        &["diff", "before.svg", "after.svg", "--html", "diff.html"],
    );
    success(&output);
    assert!(String::from_utf8_lossy(&output.stderr).contains("Wrote interactive HTML diff"));
    let html = fs::read_to_string(directory.path().join("diff.html")).unwrap();
    assert!(html.contains("Side by side"));
    assert!(html.contains("Swipe slider"));
    assert!(html.contains("Onion skin"));
    assert!(html.contains("class=\"swatch\""));
    assert!(!html.contains("<script src"));
    assert!(!html.contains("<link"));
}

#[test]
fn structured_token_html_diff_uses_the_fallback() {
    let directory = tempfile::tempdir().unwrap();
    let before = directory.path().join("before.tokens.json");
    let after = directory.path().join("after.tokens.json");
    fs::write(
        &before,
        r##"{"color":{"brand":{"$type":"color","$value":"#000000"}}}"##,
    )
    .unwrap();
    fs::write(
        &after,
        r##"{"color":{"brand":{"$type":"color","$value":"#ff0000"}}}"##,
    )
    .unwrap();

    success(&run(
        directory.path(),
        &[
            "diff",
            "before.tokens.json",
            "after.tokens.json",
            "--html",
            "tokens.html",
        ],
    ));
    let html = fs::read_to_string(directory.path().join("tokens.html")).unwrap();
    assert!(html.contains("Token / JSON comparison"));
    assert!(html.contains("$/color/brand/$value"));
    assert!(html.contains("class=\"swatch\""));
    assert!(!html.contains("Swipe slider"));
}

#[test]
fn git_merge_driver_writes_clean_merge_and_exits_one_on_conflict() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().join("base.svg");
    let ours = directory.path().join("ours.svg");
    let theirs = directory.path().join("theirs.svg");
    write_svg(&base, "#000000", "#ffffff");
    write_svg(&ours, "#ff0000", "#ffffff");
    write_svg(&theirs, "#000000", "#0000ff");

    let clean = run(
        directory.path(),
        &[
            "git-merge-driver",
            base.to_str().unwrap(),
            ours.to_str().unwrap(),
            theirs.to_str().unwrap(),
        ],
    );
    assert_eq!(clean.status.code(), Some(0));
    let graph = parse_svg(&ours);
    assert_eq!(prop(&graph, "box", "fill"), &PropValue::color("#ff0000"));
    assert_eq!(prop(&graph, "dot", "fill"), &PropValue::color("#0000ff"));

    write_svg(&ours, "#222222", "#ffffff");
    write_svg(&theirs, "#111111", "#ffffff");
    let conflict = run(
        directory.path(),
        &[
            "git-merge-driver",
            base.to_str().unwrap(),
            ours.to_str().unwrap(),
            theirs.to_str().unwrap(),
        ],
    );
    assert_eq!(conflict.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("unresolved semantic conflict"));
    let graph = parse_svg(&ours);
    assert_eq!(prop(&graph, "box", "fill"), &PropValue::color("#222222"));
}

#[test]
fn git_diff_reads_blobs_from_a_temporary_git_repository() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "vgit@example.com"],
        vec!["config", "user.name", "vgit test"],
    ] {
        success(&run_git(root, &args));
    }
    write_svg(&root.join("scene.svg"), "#000000", "#ffffff");
    fs::write(
        root.join("tokens.tokens.json"),
        r##"{"color":{"brand":{"$value":"#000000"}}}"##,
    )
    .unwrap();
    success(&run_git(root, &["add", "scene.svg", "tokens.tokens.json"]));
    success(&run_git(root, &["commit", "-qm", "initial"]));
    write_svg(&root.join("scene.svg"), "#ff0000", "#ffffff");
    fs::write(
        root.join("tokens.tokens.json"),
        r##"{"color":{"brand":{"$value":"#ff0000"}}}"##,
    )
    .unwrap();
    success(&run_git(root, &["add", "scene.svg", "tokens.tokens.json"]));
    success(&run_git(root, &["commit", "-qm", "update"]));

    let json = success(&run(
        root,
        &["git-diff", "HEAD~1", "HEAD", "scene.svg", "--json"],
    ));
    let value: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["changes"].as_array().unwrap().len(), 1);

    success(&run(
        root,
        &[
            "git-diff",
            "HEAD~1",
            "HEAD",
            "scene.svg",
            "--html",
            "git-diff.html",
        ],
    ));
    let html = fs::read_to_string(root.join("git-diff.html")).unwrap();
    assert!(html.contains("id=\"box\""));
    assert!(html.contains("class=\"swatch\""));

    success(&run(
        root,
        &[
            "git-diff",
            "HEAD~1",
            "HEAD",
            "tokens.tokens.json",
            "--html",
            "tokens-git-diff.html",
        ],
    ));
    let tokens_html = fs::read_to_string(root.join("tokens-git-diff.html")).unwrap();
    assert!(tokens_html.contains("Token / JSON comparison"));
    assert!(tokens_html.contains("$/color/brand/$value"));
}

#[test]
fn install_git_driver_updates_local_config_and_gitattributes() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    success(&run_git(root, &["init", "-q"]));
    success(&run(root, &["install-git-driver"]));

    let driver = run_git(root, &["config", "--local", "--get", "merge.vgit.driver"]);
    assert_eq!(
        String::from_utf8_lossy(&driver.stdout).trim(),
        "vgit git-merge-driver %O %A %B"
    );
    let attributes = fs::read_to_string(root.join(".gitattributes")).unwrap();
    assert!(attributes.contains("*.svg merge=vgit"));
    assert!(attributes.contains("*.tokens.json merge=vgit"));
}

#[test]
fn clone_installs_the_driver_in_the_cloned_repository() {
    let source = tempfile::tempdir().unwrap();
    success(&run_git(source.path(), &["init", "-q"]));
    success(&run_git(
        source.path(),
        &["config", "user.email", "vgit@example.com"],
    ));
    success(&run_git(
        source.path(),
        &["config", "user.name", "vgit test"],
    ));
    write_svg(&source.path().join("scene.svg"), "#000000", "#ffffff");
    success(&run_git(source.path(), &["add", "scene.svg"]));
    success(&run_git(source.path(), &["commit", "-qm", "initial"]));

    let destination_root = tempfile::tempdir().unwrap();
    let destination = destination_root.path().join("cloned");
    let output = run(
        destination_root.path(),
        &[
            "clone",
            source.path().to_str().unwrap(),
            destination.to_str().unwrap(),
        ],
    );
    success(&output);
    assert!(destination.join("scene.svg").is_file());
    let driver = run_git(
        &destination,
        &["config", "--local", "--get", "merge.vgit.driver"],
    );
    assert!(String::from_utf8_lossy(&driver.stdout).contains("vgit git-merge-driver"));
    let attributes = fs::read_to_string(destination.join(".gitattributes")).unwrap();
    assert!(attributes.contains("*.svg merge=vgit"));
}

#[test]
fn paths_with_the_wrong_format_and_missing_repositories_fail_cleanly() {
    let directory = tempfile::tempdir().unwrap();
    let output = run(directory.path(), &["status"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("run `vgit init`"));

    let svg = directory.path().join("a.svg");
    let json = directory.path().join("b.json");
    write_svg(&svg, "#000000", "#ffffff");
    fs::write(&json, "{}").unwrap();
    let output = run(directory.path(), &["diff", "a.svg", "b.json"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot diff"));
}

#[test]
fn multiple_conflicts_resolve_by_current_index() {
    let directory = tempfile::tempdir().unwrap();
    let scene = directory.path().join("scene.svg");
    write_svg(&scene, "#000000", "#ffffff");

    success(&run(directory.path(), &["init"]));
    success(&run(
        directory.path(),
        &["checkpoint", "scene.svg", "-m", "base"],
    ));
    success(&run(directory.path(), &["branch", "feature"]));
    success(&run(directory.path(), &["switch", "feature"]));
    replace(&scene, "#000000", "#111111");
    replace(&scene, "#ffffff", "#222222");
    success(&run(
        directory.path(),
        &["checkpoint", "scene.svg", "-m", "theirs"],
    ));
    success(&run(directory.path(), &["switch", "main"]));
    replace(&scene, "#000000", "#333333");
    replace(&scene, "#ffffff", "#444444");
    success(&run(
        directory.path(),
        &["checkpoint", "scene.svg", "-m", "ours"],
    ));

    let merge = run(directory.path(), &["merge", "feature"]);
    assert_eq!(merge.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&merge.stderr).contains("2 unresolved semantic conflicts"));

    let first = run(directory.path(), &["resolve", "0", "--theirs"]);
    assert_eq!(first.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&first.stdout).contains("1 conflict(s) remain"));
    let graph = parse_svg(&scene);
    assert_eq!(prop(&graph, "box", "fill"), &PropValue::color("#111111"));
    assert_eq!(prop(&graph, "dot", "fill"), &PropValue::color("#444444"));

    success(&run(directory.path(), &["resolve", "0", "--ours"]));
    assert!(!directory.path().join(".vgit/merge-state.json").exists());
    let graph = parse_svg(&scene);
    assert_eq!(prop(&graph, "box", "fill"), &PropValue::color("#111111"));
    assert_eq!(prop(&graph, "dot", "fill"), &PropValue::color("#444444"));
    assert!(success(&run(directory.path(), &["status"])).contains("Working tree clean"));
}

#[test]
fn token_merge_driver_merges_disjoint_design_token_edits() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().join("base.tokens.json");
    let ours = directory.path().join("ours.tokens.json");
    let theirs = directory.path().join("theirs.tokens.json");
    fs::write(
        &base,
        r##"{"color":{"brand":{"$value":"#000000"},"accent":{"$value":"#ffffff"}}}"##,
    )
    .unwrap();
    fs::write(
        &ours,
        r##"{"color":{"brand":{"$value":"#ff0000"},"accent":{"$value":"#ffffff"}}}"##,
    )
    .unwrap();
    fs::write(
        &theirs,
        r##"{"color":{"brand":{"$value":"#000000"},"accent":{"$value":"#0000ff"}}}"##,
    )
    .unwrap();

    let output = run(
        directory.path(),
        &[
            "git-merge-driver",
            base.to_str().unwrap(),
            ours.to_str().unwrap(),
            theirs.to_str().unwrap(),
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    let merged: Value = serde_json::from_slice(&fs::read(&ours).unwrap()).unwrap();
    assert_eq!(
        merged["color"]["brand"]["$value"],
        Value::String("#ff0000".to_owned())
    );
    assert_eq!(
        merged["color"]["accent"]["$value"],
        Value::String("#0000ff".to_owned())
    );
}

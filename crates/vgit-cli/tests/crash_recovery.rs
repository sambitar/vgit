#![cfg(feature = "test-failpoints")]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use vgit_core::Store;

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_vgit")
}

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(binary())
        .current_dir(dir)
        .args(args)
        .env("VGIT_AUTHOR_NAME", "Crash Tester")
        .output()
        .expect("failed to run vgit")
}

fn run_failpoint(dir: &Path, failpoint: &str, args: &[&str]) -> Output {
    Command::new(binary())
        .current_dir(dir)
        .args(args)
        .env("VGIT_AUTHOR_NAME", "Crash Tester")
        .env("VGIT_FAILPOINT", failpoint)
        .output()
        .expect("failed to run vgit")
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

fn assert_crashed(output: &Output, failpoint: &str) {
    assert!(
        !output.status.success(),
        "failpoint {failpoint} did not interrupt the process"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(failpoint),
        "missing failpoint marker in stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn write_svg(path: &Path, fill: &str) {
    fs::write(
        path,
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" id="canvas"><rect id="box" fill="{fill}"/></svg>"##
        ),
    )
    .unwrap();
}

fn replace(path: &Path, from: &str, to: &str) {
    let contents = fs::read_to_string(path).unwrap();
    fs::write(path, contents.replace(from, to)).unwrap();
}

fn working_files(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_type()
                .map(|kind| kind.is_file())
                .unwrap_or(false)
        })
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    names
}

fn branch_manifest(store: &Store, branch: &str) -> BTreeSet<PathBuf> {
    let commit = store.branch_commit(branch).unwrap().unwrap();
    let commit = store.read_commit(commit).unwrap();
    store
        .read_manifest(commit.tree.unwrap())
        .unwrap()
        .files
        .into_keys()
        .collect()
}

#[test]
fn checkpoint_crash_after_wal_write_is_replayed_on_open() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let scene = root.join("scene.svg");
    write_svg(&scene, "#000000");
    success(&run(root, &["init"]));
    success(&run(root, &["checkpoint", "scene.svg", "-m", "base"]));
    replace(&scene, "#000000", "#ff0000");

    let crashed = run_failpoint(
        root,
        "store:txn-written",
        &["checkpoint", "scene.svg", "-m", "wal crash"],
    );
    assert_crashed(&crashed, "store:txn-written");
    assert!(root.join(".vgit/txn.json").is_file());

    let status = success(&run(root, &["status"]));
    assert!(status.contains("Working tree clean"));
    assert!(!root.join(".vgit/txn.json").exists());
    let log = success(&run(root, &["log"]));
    assert!(log.contains("wal crash"));
    let store = Store::open(root).unwrap();
    assert_eq!(store.oplog().unwrap().len(), 2);
    assert_eq!(
        branch_manifest(&store, "main"),
        BTreeSet::from([PathBuf::from("scene.svg")])
    );
    assert!(fs::read_to_string(&scene).unwrap().contains("#ff0000"));
}

#[test]
fn checkpoint_crash_after_commit_recovers_and_undo_redo_survive_restart() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let scene = root.join("scene.svg");
    write_svg(&scene, "#000000");
    success(&run(root, &["init"]));
    success(&run(root, &["checkpoint", "scene.svg", "-m", "base"]));
    replace(&scene, "#000000", "#ff0000");

    let crashed = run_failpoint(
        root,
        "checkpoint:after-commit",
        &["checkpoint", "scene.svg", "-m", "crash"],
    );
    assert_crashed(&crashed, "checkpoint:after-commit");

    let store = Store::open(root).unwrap();
    assert!(
        store
            .oplog()
            .unwrap()
            .iter()
            .any(|entry| entry.branch == "main")
    );
    let manifest = branch_manifest(&store, "main");
    assert_eq!(manifest, BTreeSet::from([PathBuf::from("scene.svg")]));

    let status = success(&run(root, &["status"]));
    assert!(status.contains("Working tree clean"));
    let log = success(&run(root, &["log"]));
    assert!(log.contains("crash"));

    success(&run(root, &["undo"]));
    assert!(fs::read_to_string(&scene).unwrap().contains("#000000"));
    success(&run(root, &["redo"]));
    assert!(fs::read_to_string(&scene).unwrap().contains("#ff0000"));
    assert!(success(&run(root, &["status"])).contains("Working tree clean"));
}

fn setup_switch(root: &Path) {
    for name in ["a.svg", "b.svg", "c.svg"] {
        write_svg(&root.join(name), "#000000");
    }
    success(&run(root, &["init"]));
    success(&run(
        root,
        &["checkpoint", "a.svg", "b.svg", "c.svg", "-m", "base"],
    ));
    success(&run(root, &["branch", "feature"]));
    success(&run(root, &["rm", "b.svg", "-m", "remove b"]));
    success(&run(root, &["mv", "c.svg", "c2.svg", "-m", "rename c"]));
    assert_eq!(working_files(root), vec!["a.svg", "c2.svg"]);
}

#[test]
fn interrupted_switch_is_completed_on_next_command_at_each_phase() {
    for failpoint in [
        "switch:txn-written",
        "switch:files-written",
        "switch:config-saved",
    ] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        setup_switch(root);
        let crashed = run_failpoint(root, failpoint, &["switch", "feature"]);
        assert_crashed(&crashed, failpoint);
        assert!(root.join(".vgit/switch-txn.json").is_file());

        let status = success(&run(root, &["status"]));
        assert!(status.contains("On branch feature"));
        assert!(status.contains("Working tree clean (3 files)"));
        assert_eq!(working_files(root), vec!["a.svg", "b.svg", "c.svg"]);
        assert!(!root.join(".vgit/switch-txn.json").exists());
        let config: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join(".vgit/config.json")).unwrap()).unwrap();
        assert_eq!(config["head"], "feature");
        assert_eq!(config["tracked_files"].as_object().unwrap().len(), 3);

        let store = Store::open(root).unwrap();
        assert_eq!(
            branch_manifest(&store, "feature"),
            BTreeSet::from([
                PathBuf::from("a.svg"),
                PathBuf::from("b.svg"),
                PathBuf::from("c.svg")
            ])
        );
    }
}

#[test]
fn clean_merge_crash_after_commit_recovers_branch_and_oplog() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let scene = root.join("scene.svg");
    let other = root.join("other.svg");
    write_svg(&scene, "#000000");
    write_svg(&other, "#ffffff");
    success(&run(root, &["init"]));
    success(&run(
        root,
        &["checkpoint", "scene.svg", "other.svg", "-m", "base"],
    ));
    success(&run(root, &["branch", "feature"]));
    success(&run(root, &["switch", "feature"]));
    replace(&scene, "#000000", "#ff0000");
    success(&run(root, &["checkpoint", "scene.svg", "-m", "feature"]));
    success(&run(root, &["switch", "main"]));
    replace(&other, "#ffffff", "#0000ff");
    success(&run(root, &["checkpoint", "other.svg", "-m", "main"]));

    let crashed = run_failpoint(root, "merge:after-commit", &["merge", "feature"]);
    assert_crashed(&crashed, "merge:after-commit");

    let status = success(&run(root, &["status"]));
    assert!(status.contains("Working tree clean (2 files)"));
    assert!(fs::read_to_string(&scene).unwrap().contains("#ff0000"));
    assert!(fs::read_to_string(&other).unwrap().contains("#0000ff"));
    let log = success(&run(root, &["log"]));
    assert!(log.contains("Merge branch 'feature'"));
    success(&run(root, &["undo"]));
    assert!(fs::read_to_string(&scene).unwrap().contains("#000000"));
    success(&run(root, &["redo"]));
    assert!(fs::read_to_string(&scene).unwrap().contains("#ff0000"));
}

#[test]
fn conflict_merge_crash_after_state_write_recovers_and_resolves() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let scene = root.join("scene.svg");
    write_svg(&scene, "#000000");
    success(&run(root, &["init"]));
    success(&run(root, &["checkpoint", "scene.svg", "-m", "base"]));
    success(&run(root, &["branch", "feature"]));
    success(&run(root, &["switch", "feature"]));
    replace(&scene, "#000000", "#111111");
    success(&run(root, &["checkpoint", "scene.svg", "-m", "theirs"]));
    success(&run(root, &["switch", "main"]));
    replace(&scene, "#000000", "#222222");
    success(&run(root, &["checkpoint", "scene.svg", "-m", "ours"]));

    let crashed = run_failpoint(root, "merge:state-saved", &["merge", "feature"]);
    assert_crashed(&crashed, "merge:state-saved");

    let status = success(&run(root, &["status"]));
    assert!(status.contains("Merge in progress"));
    assert!(status.contains("Unresolved conflicts: 1"));
    success(&run(root, &["resolve", "0", "--theirs"]));
    assert!(fs::read_to_string(&scene).unwrap().contains("#111111"));
    assert!(success(&run(root, &["status"])).contains("Working tree clean"));
}

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};
use vgit_adapters::SvgAdapter;
use vgit_core::{Author, Manifest, NodeId, PropValue, SceneAdapter, Store};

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

fn write_svg(path: &Path, fill: &str) {
    fs::write(
        path,
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" id="canvas"><rect id="box" fill="{fill}"/></svg>"##
        ),
    )
    .unwrap();
}

fn write_token(path: &Path, brand: &str, accent: &str) {
    fs::write(
        path,
        format!(
            r##"{{"color":{{"brand":{{"$value":"{brand}"}},"accent":{{"$value":"{accent}"}}}}}}"##
        ),
    )
    .unwrap();
}

fn replace(path: &Path, from: &str, to: &str) {
    let contents = fs::read_to_string(path).unwrap();
    fs::write(path, contents.replace(from, to)).unwrap();
}

#[test]
fn multi_file_checkpoint_switch_merge_and_undo() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let svg = root.join("scene.svg");
    let tokens = root.join("tokens.tokens.json");
    write_svg(&svg, "#000000");
    write_token(&tokens, "#000000", "#ffffff");

    success(&run(root, &["init"]));
    success(&run(
        root,
        &[
            "checkpoint",
            "scene.svg",
            "tokens.tokens.json",
            "-m",
            "base",
        ],
    ));
    let status = success(&run(root, &["status"]));
    assert!(status.contains("scene.svg"));
    assert!(status.contains("tokens.tokens.json"));
    assert!(status.contains("Working tree clean (2 files)"));
    let config: Value =
        serde_json::from_slice(&fs::read(root.join(".vgit/config.json")).unwrap()).unwrap();
    assert_eq!(config["tracked_files"].as_object().unwrap().len(), 2);

    success(&run(root, &["branch", "feature"]));
    success(&run(root, &["switch", "feature"]));
    replace(&svg, "#000000", "#111111");
    replace(&tokens, "#000000", "#111111");
    success(&run(
        root,
        &[
            "checkpoint",
            "scene.svg",
            "tokens.tokens.json",
            "-m",
            "feature",
        ],
    ));

    success(&run(root, &["switch", "main"]));
    replace(&tokens, "#ffffff", "#222222");
    success(&run(
        root,
        &["checkpoint", "tokens.tokens.json", "-m", "main token"],
    ));
    let merge = success(&run(root, &["merge", "feature"]));
    assert!(merge.contains("cleanly"));
    let tokens_text = fs::read_to_string(&tokens).unwrap();
    assert!(tokens_text.contains("#111111"));
    assert!(tokens_text.contains("#222222"));
    assert!(fs::read_to_string(&svg).unwrap().contains("#111111"));
    assert!(success(&run(root, &["status"])).contains("Working tree clean (2 files)"));

    success(&run(root, &["undo"]));
    let svg_after = fs::read_to_string(&svg).unwrap();
    let tokens_after = fs::read_to_string(&tokens).unwrap();
    assert!(svg_after.contains("#000000"));
    assert!(tokens_after.contains("#222222"));
    assert!(success(&run(root, &["status"])).contains("Working tree clean (2 files)"));
}

#[test]
fn checkpoint_all_discovers_supported_visual_files() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::create_dir_all(root.join("art")).unwrap();
    write_svg(&root.join("art/icon.svg"), "#123456");
    write_token(&root.join("art/colors.tokens.json"), "#111111", "#222222");

    success(&run(root, &["init"]));
    success(&run(
        root,
        &["checkpoint", "--all", "-m", "all visual files"],
    ));
    let status = success(&run(root, &["status"]));
    assert!(status.contains("art/icon.svg"));
    assert!(status.contains("art/colors.tokens.json"));
    assert!(status.contains("Working tree clean (2 files)"));
}

#[test]
fn multi_file_conflicts_are_keyed_by_path_and_resolve_by_current_index() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let svg = root.join("one.svg");
    let tokens = root.join("two.tokens.json");
    write_svg(&svg, "#000000");
    write_token(&tokens, "#000000", "#ffffff");

    success(&run(root, &["init"]));
    success(&run(
        root,
        &["checkpoint", "one.svg", "two.tokens.json", "-m", "base"],
    ));
    success(&run(root, &["branch", "feature"]));
    success(&run(root, &["switch", "feature"]));
    replace(&svg, "#000000", "#111111");
    replace(&tokens, "#000000", "#111111");
    success(&run(
        root,
        &["checkpoint", "one.svg", "two.tokens.json", "-m", "theirs"],
    ));
    success(&run(root, &["switch", "main"]));
    replace(&svg, "#000000", "#222222");
    replace(&tokens, "#000000", "#222222");
    success(&run(
        root,
        &["checkpoint", "one.svg", "two.tokens.json", "-m", "ours"],
    ));

    let merge = run(root, &["merge", "feature"]);
    assert_eq!(merge.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&merge.stderr);
    assert!(stderr.contains("one.svg"));
    assert!(stderr.contains("two.tokens.json"));
    assert!(stderr.contains("[0]"));
    assert!(stderr.contains("[1]"));

    let status = success(&run(root, &["status"]));
    assert!(status.contains("Unresolved conflicts: 2"));
    assert!(status.contains("one.svg"));
    assert!(status.contains("two.tokens.json"));

    let first = run(root, &["resolve", "0", "--theirs"]);
    assert_eq!(first.status.code(), Some(1));
    assert!(fs::read_to_string(&svg).unwrap().contains("#111111"));
    assert!(fs::read_to_string(&tokens).unwrap().contains("#222222"));

    success(&run(root, &["resolve", "0", "--ours"]));
    assert!(!root.join(".vgit/merge-state.json").exists());
    assert!(fs::read_to_string(&tokens).unwrap().contains("#222222"));
    assert!(success(&run(root, &["status"])).contains("Working tree clean (2 files)"));
}

#[test]
fn directory_diff_produces_json_and_html_reports() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::create_dir_all(root.join("left/nested")).unwrap();
    fs::create_dir_all(root.join("right/nested")).unwrap();
    write_svg(&root.join("left/a.svg"), "#000000");
    write_svg(&root.join("right/a.svg"), "#ff0000");
    write_token(
        &root.join("left/nested/tokens.tokens.json"),
        "#000000",
        "#fff",
    );
    write_token(
        &root.join("right/nested/tokens.tokens.json"),
        "#00ff00",
        "#fff",
    );
    write_svg(&root.join("right/added.svg"), "#123456");

    let json = success(&run(root, &["diff", "left", "right", "--json"]));
    let value: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["mode"], "directory");
    assert_eq!(value["files"].as_array().unwrap().len(), 3);
    assert!(
        value["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == "a.svg" && entry["status"] == "modified")
    );
    assert!(
        value["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == "added.svg" && entry["status"] == "added")
    );

    let output = run(root, &["diff", "left", "right", "--html", "reports"]);
    success(&output);
    assert!(root.join("reports/index.html").is_file());
    assert!(root.join("reports/a.svg.html").is_file());
    assert!(
        root.join("reports/nested__tokens.tokens.json.html")
            .is_file()
    );
    let report = fs::read_to_string(root.join("reports/a.svg.html")).unwrap();
    assert!(report.contains("Swipe slider"));
}

#[test]
fn git_driver_records_multiple_files_and_status_resolve_use_the_same_state() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    success(&run_git(root, &["init", "-q"]));
    success(&run_git(
        root,
        &["config", "user.email", "vgit@example.com"],
    ));
    success(&run_git(root, &["config", "user.name", "vgit test"]));

    for (prefix, ours_fill, theirs_fill) in
        [("one", "#222222", "#111111"), ("two", "#444444", "#333333")]
    {
        write_svg(&root.join(format!("{prefix}_base.svg")), "#000000");
        write_svg(&root.join(format!("{prefix}_ours.svg")), ours_fill);
        write_svg(&root.join(format!("{prefix}_theirs.svg")), theirs_fill);
        let output = run(
            root,
            &[
                "git-merge-driver",
                &format!("{prefix}_base.svg"),
                &format!("{prefix}_ours.svg"),
                &format!("{prefix}_theirs.svg"),
            ],
        );
        assert_eq!(output.status.code(), Some(1));
    }
    assert!(root.join(".git/vgit/merge-state.json").is_file());

    let status = success(&run(root, &["status"]));
    assert!(status.contains("Git merge conflicts: 2 files, 2 conflicts"));
    assert!(status.contains("one_ours.svg"));
    assert!(status.contains("two_ours.svg"));

    let first = run(root, &["resolve", "0", "--theirs"]);
    assert_eq!(first.status.code(), Some(1));
    assert!(
        fs::read_to_string(root.join("one_ours.svg"))
            .unwrap()
            .contains("#111111")
    );
    let status = success(&run(root, &["status"]));
    assert!(status.contains("two_ours.svg"));
    assert!(!status.contains("one_ours.svg"));

    success(&run(root, &["resolve", "0", "--ours"]));
    assert!(
        fs::read_to_string(root.join("two_ours.svg"))
            .unwrap()
            .contains("#444444")
    );
    assert!(!root.join(".git/vgit/merge-state.json").exists());
    let status = success(&run(root, &["status"]));
    assert!(status.contains("No structured Git merge conflicts recorded."));
}

#[test]
fn legacy_single_file_repository_is_migrated_on_next_checkpoint() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let scene = root.join("scene.svg");
    write_svg(&scene, "#000000");
    success(&run(root, &["init"]));

    let graph = SvgAdapter::new().parse(&fs::read(&scene).unwrap()).unwrap();
    let store = Store::open(root).unwrap();
    store
        .commit_at("main", &graph, "legacy", Author::human("Tester"), 10)
        .unwrap();
    fs::write(
        root.join(".vgit/config.json"),
        r#"{"head":"main","tracked_file":"scene.svg","tracked_format":"svg"}"#,
    )
    .unwrap();

    let status = success(&run(root, &["status"]));
    assert!(status.contains("clean"));
    assert!(status.contains("scene.svg"));

    replace(&scene, "#000000", "#ff0000");
    success(&run(root, &["checkpoint", "scene.svg", "-m", "migrated"]));

    let store = Store::open(root).unwrap();
    let commit_hash = store.branch_commit("main").unwrap().unwrap();
    let commit = store.read_commit(commit_hash).unwrap();
    let tree = commit.tree.expect("new checkpoint uses a manifest tree");
    let manifest = store.read_manifest(tree).unwrap();
    assert!(manifest.files.contains_key(Path::new("scene.svg")));
    let config: Value =
        serde_json::from_slice(&fs::read(root.join(".vgit/config.json")).unwrap()).unwrap();
    assert_eq!(config["tracked_files"]["scene.svg"], "svg");
}

#[test]
fn multi_file_merge_reports_and_resolves_whole_file_delete_conflicts() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let a_path = root.join("a.svg");
    let b_path = root.join("b.svg");
    write_svg(&a_path, "#000000");
    write_svg(&b_path, "#ffffff");
    success(&run(root, &["init"]));

    let adapter = SvgAdapter::new();
    let base_a = adapter.parse(&fs::read(&a_path).unwrap()).unwrap();
    let base_b = adapter.parse(&fs::read(&b_path).unwrap()).unwrap();
    let store = Store::open(root).unwrap();
    let snap_a = store.write_snapshot(&base_a).unwrap();
    let snap_b = store.write_snapshot(&base_b).unwrap();
    let base_manifest = Manifest::new(BTreeMap::from([
        (PathBuf::from("a.svg"), snap_a),
        (PathBuf::from("b.svg"), snap_b),
    ]));
    let base_commit = store
        .commit_manifest_at("main", &base_manifest, "base", Author::human("Tester"), 10)
        .unwrap();
    store.create_branch("feature", base_commit).unwrap();

    let mut ours_a = base_a.clone();
    ours_a
        .set_prop(&NodeId::from("box"), "fill", PropValue::color("#ff0000"))
        .unwrap();
    let ours_a_snapshot = store.write_snapshot(&ours_a).unwrap();
    let ours_manifest = Manifest::new(BTreeMap::from([
        (PathBuf::from("a.svg"), ours_a_snapshot),
        (PathBuf::from("b.svg"), snap_b),
    ]));
    store
        .commit_manifest_at(
            "main",
            &ours_manifest,
            "modify a",
            Author::human("Tester"),
            20,
        )
        .unwrap();
    let theirs_manifest = Manifest::new(BTreeMap::from([(PathBuf::from("b.svg"), snap_b)]));
    store
        .commit_manifest_at(
            "feature",
            &theirs_manifest,
            "delete a",
            Author::human("Tester"),
            30,
        )
        .unwrap();

    fs::write(&a_path, adapter.serialize(&ours_a).unwrap()).unwrap();
    fs::write(
        root.join(".vgit/config.json"),
        serde_json::to_vec_pretty(&json!({
            "head": "main",
            "tracked_file": "a.svg",
            "tracked_format": "svg",
            "tracked_files": {"a.svg": "svg", "b.svg": "svg"}
        }))
        .unwrap(),
    )
    .unwrap();

    let merge = run(root, &["merge", "feature"]);
    assert_eq!(merge.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&merge.stderr);
    assert!(stderr.contains("a.svg"));
    assert!(stderr.contains("file"));
    let status = success(&run(root, &["status"]));
    assert!(status.contains("a.svg"));

    success(&run(root, &["resolve", "0", "--theirs"]));
    assert!(!root.join(".vgit/merge-state.json").exists());
    let store = Store::open(root).unwrap();
    let merge_commit = store.branch_commit("main").unwrap().unwrap();
    let commit = store.read_commit(merge_commit).unwrap();
    let manifest = store.read_manifest(commit.tree.unwrap()).unwrap();
    assert!(!manifest.files.contains_key(Path::new("a.svg")));
    assert!(manifest.files.contains_key(Path::new("b.svg")));
}

#[test]
fn simultaneous_cli_checkpoints_do_not_lose_history_or_tracked_files() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    write_svg(&root.join("a.svg"), "#111111");
    write_token(&root.join("b.tokens.json"), "#111111", "#ffffff");
    success(&run(root, &["init"]));

    let mut first = Command::new(binary())
        .current_dir(root)
        .args(["checkpoint", "a.svg", "-m", "first"])
        .spawn()
        .unwrap();
    let mut second = Command::new(binary())
        .current_dir(root)
        .args(["checkpoint", "b.tokens.json", "-m", "second"])
        .spawn()
        .unwrap();
    assert!(first.wait().unwrap().success());
    assert!(second.wait().unwrap().success());

    let store = Store::open(root).unwrap();
    let head = store.branch_commit("main").unwrap().unwrap();
    let manifest_hash = store.read_commit(head).unwrap().tree.unwrap();
    let manifest = store.read_manifest(manifest_hash).unwrap();
    assert!(manifest.files.contains_key(Path::new("a.svg")));
    assert!(manifest.files.contains_key(Path::new("b.tokens.json")));

    let mut commits = 0usize;
    let mut queue = vec![head];
    let mut seen = std::collections::BTreeSet::new();
    while let Some(hash) = queue.pop() {
        if !seen.insert(hash) {
            continue;
        }
        commits += 1;
        queue.extend(store.read_commit(hash).unwrap().parents);
    }
    assert_eq!(commits, 2);

    let config: Value =
        serde_json::from_slice(&fs::read(root.join(".vgit/config.json")).unwrap()).unwrap();
    let tracked = config["tracked_files"].as_object().unwrap();
    assert!(tracked.contains_key("a.svg"));
    assert!(tracked.contains_key("b.tokens.json"));
}

#[test]
fn file_lifecycle_rm_mv_untrack_and_switch_match_exact_file_sets() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    for name in ["a.svg", "b.svg", "c.svg"] {
        write_svg(&root.join(name), "#000000");
    }
    success(&run(root, &["init"]));
    success(&run(
        root,
        &["checkpoint", "a.svg", "b.svg", "c.svg", "-m", "base"],
    ));
    success(&run(root, &["branch", "feature"]));

    success(&run(root, &["rm", "b.svg", "-m", "delete b"]));
    assert!(!root.join("b.svg").exists());
    success(&run(
        root,
        &["mv", "c.svg", "c-renamed.svg", "-m", "rename c"],
    ));
    assert!(!root.join("c.svg").exists());
    assert!(root.join("c-renamed.svg").is_file());
    success(&run(root, &["untrack", "a.svg", "-m", "untrack a"]));
    assert!(
        root.join("a.svg").is_file(),
        "untrack must leave the file on disk"
    );
    assert_eq!(working_files(root), vec!["a.svg", "c-renamed.svg"]);
    let status = success(&run(root, &["status"]));
    assert!(status.contains("c-renamed.svg"));
    assert!(!status.contains("clean     a.svg"));
    assert!(!status.contains("clean     b.svg"));
    assert!(!status.contains("clean     c.svg"));

    success(&run(root, &["switch", "feature"]));
    assert_eq!(working_files(root), vec!["a.svg", "b.svg", "c.svg"]);
    assert!(success(&run(root, &["status"])).contains("Working tree clean (3 files)"));

    success(&run(root, &["switch", "main"]));
    assert_eq!(working_files(root), vec!["c-renamed.svg"]);
    assert!(success(&run(root, &["status"])).contains("Working tree clean (1 file)"));

    success(&run(root, &["switch", "feature"]));
    assert_eq!(working_files(root), vec!["a.svg", "b.svg", "c.svg"]);

    let store = Store::open(root).unwrap();
    let main = store.branch_commit("main").unwrap().unwrap();
    let main_manifest = store
        .read_manifest(store.read_commit(main).unwrap().tree.unwrap())
        .unwrap();
    assert_eq!(
        main_manifest.files.keys().cloned().collect::<Vec<_>>(),
        vec![PathBuf::from("c-renamed.svg")]
    );
    let feature = store.branch_commit("feature").unwrap().unwrap();
    let feature_manifest = store
        .read_manifest(store.read_commit(feature).unwrap().tree.unwrap())
        .unwrap();
    assert_eq!(
        feature_manifest.files.keys().cloned().collect::<Vec<_>>(),
        vec![
            PathBuf::from("a.svg"),
            PathBuf::from("b.svg"),
            PathBuf::from("c.svg")
        ]
    );
}

#[test]
fn switch_guards_unsaved_changes_and_rm_guards_modified_files() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    write_svg(&root.join("a.svg"), "#000000");
    write_svg(&root.join("b.svg"), "#000000");
    success(&run(root, &["init"]));
    success(&run(root, &["checkpoint", "a.svg", "b.svg", "-m", "base"]));
    success(&run(root, &["branch", "feature"]));

    replace(&root.join("a.svg"), "#000000", "#ff0000");
    let switch = run(root, &["switch", "feature"]);
    assert_eq!(switch.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&switch.stderr).contains("unsaved working changes"));
    assert!(
        fs::read_to_string(root.join("a.svg"))
            .unwrap()
            .contains("#ff0000")
    );

    let rm = run(root, &["rm", "a.svg"]);
    assert_eq!(rm.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&rm.stderr).contains("uncheckpointed changes"));
    assert!(root.join("a.svg").exists());

    success(&run(root, &["switch", "feature", "--force"]));
    assert!(
        fs::read_to_string(root.join("a.svg"))
            .unwrap()
            .contains("#000000")
    );
    assert!(success(&run(root, &["status"])).contains("clean"));
}

#[test]
fn rm_all_and_untrack_all_can_commit_empty_manifests() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    write_svg(&root.join("a.svg"), "#000000");
    write_svg(&root.join("b.svg"), "#000000");
    success(&run(root, &["init"]));
    success(&run(root, &["checkpoint", "a.svg", "b.svg", "-m", "base"]));

    success(&run(root, &["untrack", "a.svg", "-m", "untrack a"]));
    assert!(root.join("a.svg").exists());
    success(&run(root, &["rm", "b.svg", "-m", "remove b"]));
    assert!(!root.join("b.svg").exists());
    let status = success(&run(root, &["status"]));
    assert!(status.contains("No tracked files"));

    let store = Store::open(root).unwrap();
    let head = store.branch_commit("main").unwrap().unwrap();
    let manifest = store
        .read_manifest(store.read_commit(head).unwrap().tree.unwrap())
        .unwrap();
    assert!(manifest.files.is_empty());
}

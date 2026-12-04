use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Barrier};

use vgit_core::{Author, AuthorKind, Manifest, OperationKind, SceneGraph, SceneNode, Store};

fn scene(fill: &str) -> SceneGraph {
    let mut graph = SceneGraph::new("root", "group");
    graph
        .add_child(
            &vgit_core::NodeId::from("root"),
            SceneNode::new("shape", "rect"),
        )
        .unwrap();
    graph
        .set_prop(&"shape".into(), "fill", vgit_core::PropValue::color(fill))
        .unwrap();
    graph
}

fn human() -> Author {
    Author::human("Sam")
}

#[test]
fn blobs_are_content_addressed_and_deduplicated() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::init(directory.path()).unwrap();

    let first = store.put_blob(b"same asset bytes").unwrap();
    let second = store.put_blob(b"same asset bytes").unwrap();
    let different = store.put_blob(b"different bytes").unwrap();

    assert_eq!(first, second);
    assert_ne!(first, different);
    assert_eq!(store.blob_count().unwrap(), 2);
    assert_eq!(store.get_blob(first).unwrap(), b"same asset bytes");
    assert_eq!(first, vgit_core::BlobHash::of(b"same asset bytes"));
}

#[test]
fn snapshots_are_deduplicated_and_round_trip() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::init(directory.path()).unwrap();
    let graph = scene("#ff0000");

    let first = store.write_snapshot(&graph).unwrap();
    let second = store.write_snapshot(&graph).unwrap();
    assert_eq!(first, second);
    assert_eq!(store.read_snapshot(first).unwrap(), graph);

    let other = store.write_snapshot(&scene("#00ff00")).unwrap();
    assert_ne!(first, other);
}

#[test]
fn commits_record_author_timestamp_message_and_parents() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::init(directory.path()).unwrap();
    let graph = scene("#ff0000");

    let first = store
        .commit_at("main", &graph, "initial", human(), 1_700_000_000)
        .unwrap();
    let commit = store.read_commit(first).unwrap();
    assert!(commit.parents.is_empty());
    assert_eq!(commit.author.kind, AuthorKind::Human);
    assert_eq!(commit.author.name, "Sam");
    assert_eq!(commit.timestamp, 1_700_000_000);
    assert_eq!(commit.message, "initial");
    assert_eq!(store.read_snapshot(commit.snapshot).unwrap(), graph);

    let agent = Author::agent("scene-bot");
    let second = store
        .commit_at(
            "main",
            &scene("#00ff00"),
            "agent edit",
            agent,
            1_700_000_100,
        )
        .unwrap();
    let commit = store.read_commit(second).unwrap();
    assert_eq!(commit.parents, vec![first]);
    assert_eq!(commit.author.kind, AuthorKind::Agent);
    assert_eq!(store.branch_commit("main").unwrap(), Some(second));
}

#[test]
fn undo_commit_restores_the_previous_branch_tip_and_can_remove_an_initial_commit() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::init(directory.path()).unwrap();

    let first = store
        .commit_at("main", &scene("#ff0000"), "one", human(), 10)
        .unwrap();
    let second = store
        .commit_at("main", &scene("#00ff00"), "two", human(), 20)
        .unwrap();
    assert_eq!(store.branch_commit("main").unwrap(), Some(second));

    let undone = store.undo_last().unwrap().unwrap();
    assert_eq!(undone.operation, OperationKind::Commit);
    assert_eq!(store.branch_commit("main").unwrap(), Some(first));
    assert_eq!(store.oplog().unwrap().len(), 1);

    let undone = store.undo_last().unwrap().unwrap();
    assert_eq!(undone.before, None);
    assert_eq!(store.branch_commit("main").unwrap(), None);
    assert!(store.oplog().unwrap().is_empty());
    assert!(store.undo_last().unwrap().is_none());
}

#[test]
fn undo_branch_create_and_delete() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::init(directory.path()).unwrap();
    let commit = store
        .commit_at("main", &scene("#ff0000"), "base", human(), 10)
        .unwrap();

    store.create_branch("feature/one", commit).unwrap();
    assert_eq!(store.branch_commit("feature/one").unwrap(), Some(commit));
    assert_eq!(store.branches().unwrap().len(), 2);

    store.undo_last().unwrap();
    assert_eq!(store.branch_commit("feature/one").unwrap(), None);
    assert_eq!(store.branch_commit("main").unwrap(), Some(commit));

    store.create_branch("feature/one", commit).unwrap();
    store.delete_branch("feature/one").unwrap();
    assert_eq!(store.branch_commit("feature/one").unwrap(), None);

    store.undo_last().unwrap();
    assert_eq!(store.branch_commit("feature/one").unwrap(), Some(commit));
    store.undo_last().unwrap();
    assert_eq!(store.branch_commit("feature/one").unwrap(), None);
}

#[test]
fn undo_merge_restores_the_target_branch() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::init(directory.path()).unwrap();

    let base = store
        .commit_at("main", &scene("#000000"), "base", human(), 10)
        .unwrap();
    let ours = store
        .commit_at("main", &scene("#ff0000"), "ours", human(), 20)
        .unwrap();
    store.create_branch("feature", base).unwrap();
    let theirs = store
        .commit_at("feature", &scene("#0000ff"), "theirs", human(), 30)
        .unwrap();

    let merge = store
        .merge_at(
            "main",
            "feature",
            &scene("#00ff00"),
            "merge feature",
            Author::agent("merger"),
            40,
        )
        .unwrap();
    let commit = store.read_commit(merge).unwrap();
    assert_eq!(commit.parents, vec![ours, theirs]);
    assert_eq!(commit.author.kind, AuthorKind::Agent);
    assert_eq!(store.branch_commit("main").unwrap(), Some(merge));

    let undone = store.undo_last().unwrap().unwrap();
    assert_eq!(undone.operation, OperationKind::Merge);
    assert_eq!(store.branch_commit("main").unwrap(), Some(ours));
    assert_eq!(store.branch_commit("feature").unwrap(), Some(theirs));
    assert_eq!(
        store.read_commit(merge).unwrap(),
        commit,
        "objects are immutable"
    );
}

#[test]
fn invalid_branch_names_and_missing_objects_are_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::init(directory.path()).unwrap();
    let commit = store
        .commit_at("main", &scene("#000000"), "base", human(), 10)
        .unwrap();

    assert!(store.create_branch("../escape", commit).is_err());
    assert!(store.create_branch("bad name", commit).is_err());
    assert!(store.create_branch("main", commit).is_err());
    assert!(
        store
            .create_branch("missing", vgit_core::BlobHash::of(b"no"))
            .is_err()
    );
    assert!(store.read_commit(vgit_core::BlobHash::of(b"no")).is_err());
}

#[test]
fn oplog_survives_reopen_and_undoes_last_operation() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::init(directory.path()).unwrap();
    let first = store
        .commit_at("main", &scene("#000000"), "one", human(), 10)
        .unwrap();
    let second = store
        .commit_at("main", &scene("#ffffff"), "two", human(), 20)
        .unwrap();
    assert_eq!(store.branch_commit("main").unwrap(), Some(second));
    drop(store);

    let store = Store::open(directory.path()).unwrap();
    assert_eq!(store.oplog().unwrap().len(), 2);
    store.undo_last().unwrap();
    assert_eq!(store.branch_commit("main").unwrap(), Some(first));
    assert_eq!(store.oplog().unwrap().len(), 1);
}

#[test]
fn manifests_round_trip_in_multi_file_commits() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::init(directory.path()).unwrap();
    let first = store.write_snapshot(&scene("#ff0000")).unwrap();
    let second = store.write_snapshot(&scene("#00ff00")).unwrap();
    let manifest = Manifest::new(BTreeMap::from([
        (PathBuf::from("a.svg"), first),
        (PathBuf::from("nested/b.svg"), second),
    ]));

    let commit = store
        .commit_manifest_at("main", &manifest, "multi", human(), 10)
        .unwrap();
    let stored = store.read_commit(commit).unwrap();
    let tree = stored.tree.expect("manifest commit has a tree");
    assert_eq!(store.read_manifest(tree).unwrap(), manifest);
    assert_eq!(stored.snapshot, first);
}

#[test]
fn concurrent_checkpoints_do_not_lose_updates() {
    let directory = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::init(directory.path()).unwrap());
    let barrier = Arc::new(Barrier::new(3));
    let mut handles = Vec::new();
    for (index, fill) in ["#ff0000", "#0000ff"].into_iter().enumerate() {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            store
                .commit_at(
                    "main",
                    &scene(fill),
                    format!("concurrent {index}"),
                    human(),
                    100 + index as i64,
                )
                .unwrap()
        }));
    }
    barrier.wait();
    let commits: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();

    let tip = store.branch_commit("main").unwrap().unwrap();
    let mut reachable = Vec::new();
    let mut queue = vec![tip];
    while let Some(hash) = queue.pop() {
        if reachable.contains(&hash) {
            continue;
        }
        reachable.push(hash);
        queue.extend(store.read_commit(hash).unwrap().parents);
    }
    for commit in &commits {
        assert!(
            reachable.contains(commit),
            "concurrent commit {commit} was lost from branch history"
        );
    }
    assert_eq!(store.oplog().unwrap().len(), 2);
    assert!(store.vgit_path().join("lock").is_file());
}

#[test]
fn undo_and_redo_survive_reopen_without_duplicating_history() {
    let directory = tempfile::tempdir().unwrap();
    let first;
    let second;
    {
        let store = Store::init(directory.path()).unwrap();
        first = store
            .commit_at("main", &scene("#ff0000"), "first", human(), 10)
            .unwrap();
        second = store
            .commit_at("main", &scene("#00ff00"), "second", human(), 20)
            .unwrap();
    }

    let store = Store::open(directory.path()).unwrap();
    let undone = store.undo_last().unwrap().unwrap();
    assert_eq!(undone.after, Some(second));
    assert_eq!(store.branch_commit("main").unwrap(), Some(first));
    assert_eq!(store.oplog().unwrap().len(), 1);
    drop(store);

    let store = Store::open(directory.path()).unwrap();
    let redone = store.redo_last().unwrap().unwrap();
    assert_eq!(redone.after, Some(second));
    assert_eq!(store.branch_commit("main").unwrap(), Some(second));
    assert_eq!(store.oplog().unwrap().len(), 2);
    assert!(store.redo_last().unwrap().is_none());
    drop(store);

    let store = Store::open(directory.path()).unwrap();
    assert_eq!(store.branch_commit("main").unwrap(), Some(second));
    assert_eq!(store.oplog().unwrap().len(), 2);
}

#[test]
fn a_new_mutation_clears_the_redo_stack() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::init(directory.path()).unwrap();
    store
        .commit_at("main", &scene("#ff0000"), "first", human(), 10)
        .unwrap();
    let second = store
        .commit_at("main", &scene("#00ff00"), "second", human(), 20)
        .unwrap();
    store.undo_last().unwrap().unwrap();
    store
        .commit_at("main", &scene("#0000ff"), "third", human(), 30)
        .unwrap();
    assert!(store.redo_last().unwrap().is_none());
    assert_ne!(store.branch_commit("main").unwrap(), Some(second));
}

#[test]
fn repository_layout_is_created_and_reopenable() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::init(directory.path()).unwrap();
    assert!(store.vgit_path().join("blobs").is_dir());
    assert!(store.vgit_path().join("refs/heads").is_dir());
    assert!(store.vgit_path().join("oplog.jsonl").is_file());
    drop(store);

    let reopened = Store::open(directory.path()).unwrap();
    assert!(reopened.oplog().unwrap().is_empty());
}

#[test]
fn concurrent_multi_branch_commits_and_merges_preserve_all_history() {
    let directory = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::init(directory.path()).unwrap());
    let base = store
        .commit_at("main", &scene("#111111"), "base", human(), 1)
        .unwrap();

    let branches = ["main", "ai/alpha", "ai/beta"];
    for branch in &branches[1..] {
        store.create_branch(branch, base).unwrap();
    }

    let barrier = Arc::new(Barrier::new(6));
    let mut handles = Vec::new();
    for worker in 0..6 {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        let branch = branches[worker % branches.len()].to_string();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            let mut commits = Vec::new();
            for step in 0..3 {
                let color = format!("#{:02x}{:02x}{:02x}", worker * 35, step * 70, 180);
                let hash = store
                    .commit_at(
                        &branch,
                        &scene(&color),
                        format!("worker {worker} step {step}"),
                        human(),
                        10 + (worker * 10 + step) as i64,
                    )
                    .unwrap();
                commits.push((branch.clone(), hash));
            }
            commits
        }));
    }

    let produced: Vec<(String, _)> = handles
        .into_iter()
        .flat_map(|handle| handle.join().unwrap())
        .collect();
    assert_eq!(produced.len(), 18);

    // Every branch must reach every commit produced on it.
    for branch in branches {
        let tip = store.branch_commit(branch).unwrap().unwrap();
        let mut reachable = Vec::new();
        let mut queue = vec![tip];
        while let Some(hash) = queue.pop() {
            if reachable.contains(&hash) {
                continue;
            }
            reachable.push(hash);
            queue.extend(store.read_commit(hash).unwrap().parents);
        }
        for (b, hash) in &produced {
            if b == branch {
                assert!(
                    reachable.contains(hash),
                    "commit {hash} lost on branch {branch}"
                );
            }
        }
    }

    // Merge both feature branches into main sequentially and confirm oplog integrity.
    for (idx, branch) in branches[1..].iter().enumerate() {
        let merged_scene = scene(if idx == 0 { "#22aa88" } else { "#8844ff" });
        store
            .merge_at(
                "main",
                branch,
                &merged_scene,
                format!("merge {branch}"),
                human(),
                200 + idx as i64,
            )
            .unwrap();
    }

    // 1 base + 2 branch creates + 18 commits + 2 merges = 23 oplog entries
    assert_eq!(store.oplog().unwrap().len(), 23);
    let reopened = Store::open(directory.path()).unwrap();
    assert_eq!(reopened.oplog().unwrap().len(), 23);
}

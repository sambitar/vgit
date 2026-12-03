use serde_json::{Value, json};
use vgit_adapters::{JsonTokensAdapter, SvgAdapter};
use vgit_core::{Author, SceneAdapter, Store, merge};

fn svg(box_fill: &str, dot_fill: &str) -> String {
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" id="canvas"><g id="layer"><rect id="box" fill="{box_fill}"/><circle id="dot" fill="{dot_fill}"/></g></svg>"##
    )
}

#[test]
fn svg_merge_is_persisted_and_undoable() {
    let directory = tempfile::tempdir().unwrap();
    let adapter = SvgAdapter::new();
    let store = Store::init(directory.path()).unwrap();

    let base = adapter.parse(svg("#000000", "#000000").as_bytes()).unwrap();
    let base_commit = store
        .commit_at("main", &base, "base SVG", Author::human("Sam"), 10)
        .unwrap();
    store.create_branch("illustration", base_commit).unwrap();

    let ours = adapter.parse(svg("#ff0000", "#000000").as_bytes()).unwrap();
    let ours_commit = store
        .commit_at(
            "main",
            &ours,
            "recolor box",
            Author::agent("design-bot"),
            20,
        )
        .unwrap();
    let theirs = adapter.parse(svg("#000000", "#0000ff").as_bytes()).unwrap();
    let theirs_commit = store
        .commit_at(
            "illustration",
            &theirs,
            "recolor dot",
            Author::human("Sam"),
            30,
        )
        .unwrap();

    let merged = merge(&base, &ours, &theirs).unwrap();
    assert!(!merged.has_conflicts());
    let merge_commit = store
        .merge_at(
            "main",
            "illustration",
            &merged.graph,
            "merge SVG edits",
            Author::agent("merger"),
            40,
        )
        .unwrap();
    drop(store);

    let store = Store::open(directory.path()).unwrap();
    let commit = store.read_commit(merge_commit).unwrap();
    assert_eq!(commit.parents, vec![ours_commit, theirs_commit]);
    let persisted = store.branch_graph("main").unwrap().unwrap();
    assert_eq!(persisted, merged.graph);

    let serialized = adapter.serialize(&persisted).unwrap();
    let reparsed = adapter.parse(&serialized).unwrap();
    assert_eq!(reparsed, merged.graph);

    store.undo_last().unwrap();
    assert_eq!(store.branch_commit("main").unwrap(), Some(ours_commit));
}

#[test]
fn json_token_merge_is_persisted_and_round_trips() {
    let directory = tempfile::tempdir().unwrap();
    let adapter = JsonTokensAdapter::new();
    let store = Store::init(directory.path()).unwrap();

    let base_value = json!({
        "color": {
            "brand": {"$type": "color", "$value": "#000000"},
            "accent": {"$type": "color", "$value": "#ffffff"}
        }
    });
    let ours_value = json!({
        "color": {
            "brand": {"$type": "color", "$value": "#ff0000"},
            "accent": {"$type": "color", "$value": "#ffffff"}
        }
    });
    let theirs_value = json!({
        "color": {
            "brand": {"$type": "color", "$value": "#000000"},
            "accent": {"$type": "color", "$value": "#0000ff"}
        }
    });

    let base = adapter
        .parse(serde_json::to_vec(&base_value).unwrap().as_slice())
        .unwrap();
    store
        .commit_at("main", &base, "base tokens", Author::human("Sam"), 10)
        .unwrap();
    let ours = adapter
        .parse(serde_json::to_vec(&ours_value).unwrap().as_slice())
        .unwrap();
    let theirs = adapter
        .parse(serde_json::to_vec(&theirs_value).unwrap().as_slice())
        .unwrap();

    let merged = merge(&base, &ours, &theirs).unwrap();
    assert!(!merged.has_conflicts());
    store
        .commit_at(
            "main",
            &merged.graph,
            "merged tokens",
            Author::human("Sam"),
            20,
        )
        .unwrap();
    drop(store);

    let store = Store::open(directory.path()).unwrap();
    let persisted = store.branch_graph("main").unwrap().unwrap();
    assert_eq!(persisted, merged.graph);
    let bytes = adapter.serialize(&persisted).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["color"]["brand"]["$value"], json!("#ff0000"));
    assert_eq!(value["color"]["accent"]["$value"], json!("#0000ff"));
    assert_eq!(adapter.parse(&bytes).unwrap(), merged.graph);
}

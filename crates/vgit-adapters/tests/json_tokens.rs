use serde_json::{Value, json};
use vgit_adapters::{JsonTokensAdapter, VALUE_PROP};
use vgit_core::{NodeId, PropValue, ResolutionChoice, SceneAdapter, merge};

fn adapter() -> JsonTokensAdapter {
    JsonTokensAdapter::new()
}

fn parse(value: &Value) -> vgit_core::SceneGraph {
    adapter()
        .parse(serde_json::to_vec(value).unwrap().as_slice())
        .unwrap()
}

fn token_tree(brand: &str, accent: &str) -> Value {
    json!({
        "color": {
            "brand": {
                "$type": "color",
                "$value": brand,
                "$description": "Primary brand color"
            },
            "accent": {
                "$type": "color",
                "$value": accent
            }
        },
        "space": {
            "sm": { "$value": "4px" }
        },
        "font": {
            "stack": { "$value": ["Inter", "system-ui", "sans-serif"] }
        }
    })
}

#[test]
fn maps_stable_key_paths_to_node_ids() {
    let graph = parse(&token_tree("#ff0000", "#00ff00"));
    assert!(graph.node(&NodeId::from("$")).is_some());
    assert!(graph.node(&NodeId::from("$/color")).is_some());
    assert!(graph.node(&NodeId::from("$/color/brand")).is_some());
    assert!(graph.node(&NodeId::from("$/color/brand/$value")).is_some());
    assert!(graph.node(&NodeId::from("$/font/stack/$value/0")).is_some());

    let brand = graph.node(&NodeId::from("$/color/brand/$value")).unwrap();
    assert_eq!(brand.kind, "string");
    assert_eq!(brand.props[VALUE_PROP], PropValue::string("#ff0000"));
}

#[test]
fn escapes_json_pointer_characters_in_node_ids() {
    let value = json!({
        "a/b": {
            "~key": 1
        }
    });
    let graph = parse(&value);
    assert!(graph.node(&NodeId::from("$/a~1b")).is_some());
    assert!(graph.node(&NodeId::from("$/a~1b/~0key")).is_some());
    assert_eq!(
        graph.node(&NodeId::from("$/a~1b/~0key")).unwrap().props[VALUE_PROP],
        PropValue::Number(1.0)
    );

    let serialized = adapter().serialize(&graph).unwrap();
    let reparsed: Value = serde_json::from_slice(&serialized).unwrap();
    assert_eq!(reparsed, value);
}

#[test]
fn round_trips_w3c_design_tokens_and_arrays() {
    let value = token_tree("#ff0000", "#00ff00");
    let graph = parse(&value);
    let bytes = adapter().serialize(&graph).unwrap();
    let reparsed_value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(reparsed_value, value);
    let reparsed_graph = adapter().parse(&bytes).unwrap();
    assert_eq!(reparsed_graph, graph);
}

#[test]
fn independent_token_edits_merge_without_conflicts() {
    let base = parse(&token_tree("#ff0000", "#00ff00"));
    let ours = parse(&token_tree("#123456", "#00ff00"));
    let theirs = parse(&token_tree("#ff0000", "#abcdef"));

    let result = merge(&base, &ours, &theirs).unwrap();
    assert!(!result.has_conflicts());
    assert_eq!(
        result
            .graph
            .node(&NodeId::from("$/color/brand/$value"))
            .unwrap()
            .props[VALUE_PROP],
        PropValue::string("#123456")
    );
    assert_eq!(
        result
            .graph
            .node(&NodeId::from("$/color/accent/$value"))
            .unwrap()
            .props[VALUE_PROP],
        PropValue::string("#abcdef")
    );

    let bytes = adapter().serialize(&result.graph).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["color"]["brand"]["$value"], json!("#123456"));
    assert_eq!(value["color"]["accent"]["$value"], json!("#abcdef"));
}

#[test]
fn edits_to_different_fields_of_same_token_merge() {
    let base_value = token_tree("#ff0000", "#00ff00");
    let mut ours_value = base_value.clone();
    ours_value["color"]["brand"]["$description"] = json!("Updated description");
    let mut theirs_value = base_value.clone();
    theirs_value["color"]["brand"]["$value"] = json!("#123456");

    let base = parse(&base_value);
    let ours = parse(&ours_value);
    let theirs = parse(&theirs_value);
    let result = merge(&base, &ours, &theirs).unwrap();
    assert!(!result.has_conflicts());

    let bytes = adapter().serialize(&result.graph).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["color"]["brand"]["$value"], json!("#123456"));
    assert_eq!(
        value["color"]["brand"]["$description"],
        json!("Updated description")
    );
}

#[test]
fn same_token_value_conflict_is_non_blocking_and_resolvable() {
    let base = parse(&token_tree("#000000", "#00ff00"));
    let ours = parse(&token_tree("#ff0000", "#00ff00"));
    let theirs = parse(&token_tree("#0000ff", "#00ff00"));

    let mut result = merge(&base, &ours, &theirs).unwrap();
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(
        result.conflicts[0].node_id,
        NodeId::from("$/color/brand/$value")
    );
    assert_eq!(result.conflicts[0].field, "prop:$value");

    let bytes = adapter().serialize(&result.graph).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["color"]["brand"]["$value"], json!("#ff0000"));

    result
        .resolve_conflict(0, ResolutionChoice::Theirs)
        .unwrap();
    let bytes = adapter().serialize(&result.graph).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["color"]["brand"]["$value"], json!("#0000ff"));
}

#[test]
fn arrays_and_scalars_merge_by_stable_path() {
    let base_value = json!({"list": [1, 2, 3], "flag": true, "nothing": null});
    let mut ours_value = base_value.clone();
    ours_value["list"][0] = json!(10);
    let mut theirs_value = base_value.clone();
    theirs_value["flag"] = json!(false);

    let base = parse(&base_value);
    let ours = parse(&ours_value);
    let theirs = parse(&theirs_value);
    let result = merge(&base, &ours, &theirs).unwrap();
    assert!(!result.has_conflicts());

    let bytes = adapter().serialize(&result.graph).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        value,
        json!({"list": [10, 2, 3], "flag": false, "nothing": null})
    );
}

#[test]
fn preview_is_not_available_and_invalid_json_is_rejected() {
    let graph = parse(&json!({"x": 1}));
    assert!(adapter().preview_svg(&graph).is_none());
    assert!(adapter().parse(b"{not json").is_err());
}

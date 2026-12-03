use vgit_core::{
    Conflict, MergeResult, NodeId, PropValue, ResolutionChoice, SceneChange, SceneGraph, SceneNode,
    diff, merge,
};

fn root() -> NodeId {
    NodeId::from("root")
}

fn base_scene() -> SceneGraph {
    let mut graph = SceneGraph::new("root", "group");
    graph
        .add_child(&root(), SceneNode::new("a", "rect"))
        .unwrap();
    graph
        .add_child(&root(), SceneNode::new("b", "rect"))
        .unwrap();
    graph
        .set_prop(&NodeId::from("a"), "fill", PropValue::color("#000000"))
        .unwrap();
    graph
        .set_prop(&NodeId::from("b"), "fill", PropValue::color("#000000"))
        .unwrap();
    graph
}

fn set_prop(graph: &mut SceneGraph, node: &str, key: &str, value: PropValue) {
    graph.set_prop(&NodeId::from(node), key, value).unwrap();
}

fn add_child(graph: &mut SceneGraph, parent: &str, node: &str) {
    graph
        .add_child(&NodeId::from(parent), SceneNode::new(node, "rect"))
        .unwrap();
}

fn conflict_fields(result: &MergeResult) -> Vec<(String, String)> {
    result
        .conflicts
        .iter()
        .map(|conflict| (conflict.node_id.as_str().to_owned(), conflict.field.clone()))
        .collect()
}

#[test]
fn disjoint_node_edits_auto_merge() {
    let base = base_scene();
    let mut ours = base.clone();
    let mut theirs = base.clone();
    set_prop(&mut ours, "a", "fill", PropValue::color("#ff0000"));
    set_prop(&mut theirs, "b", "fill", PropValue::color("#0000ff"));

    let result = merge(&base, &ours, &theirs).unwrap();
    assert!(!result.has_conflicts());
    assert_eq!(
        result.graph.node(&NodeId::from("a")).unwrap().props["fill"],
        PropValue::color("#ff0000")
    );
    assert_eq!(
        result.graph.node(&NodeId::from("b")).unwrap().props["fill"],
        PropValue::color("#0000ff")
    );
    result.graph.validate().unwrap();
}

#[test]
fn same_node_different_properties_auto_merge() {
    let base = base_scene();
    let mut ours = base.clone();
    let mut theirs = base.clone();
    set_prop(&mut ours, "a", "fill", PropValue::color("#ff0000"));
    set_prop(&mut theirs, "a", "stroke", PropValue::color("#00ff00"));
    set_prop(&mut theirs, "a", "opacity", PropValue::Number(0.5));

    let result = merge(&base, &ours, &theirs).unwrap();
    assert!(!result.has_conflicts());
    let node = result.graph.node(&NodeId::from("a")).unwrap();
    assert_eq!(node.props["fill"], PropValue::color("#ff0000"));
    assert_eq!(node.props["stroke"], PropValue::color("#00ff00"));
    assert_eq!(node.props["opacity"], PropValue::Number(0.5));
}

#[test]
fn same_property_conflict_is_non_blocking_and_resolvable() {
    let base = base_scene();
    let mut ours = base.clone();
    let mut theirs = base.clone();
    set_prop(&mut ours, "a", "fill", PropValue::color("#ff0000"));
    set_prop(&mut theirs, "a", "fill", PropValue::color("#0000ff"));

    let mut result = merge(&base, &ours, &theirs).unwrap();
    assert_eq!(
        conflict_fields(&result),
        vec![("a".to_owned(), "prop:fill".to_owned())]
    );
    assert_eq!(
        result.graph.node(&NodeId::from("a")).unwrap().props["fill"],
        PropValue::color("#ff0000"),
        "ours is the provisional value"
    );
    result.graph.validate().unwrap();

    let resolved = result
        .resolve_conflict(0, ResolutionChoice::Theirs)
        .unwrap();
    assert_eq!(resolved.field, "prop:fill");
    assert!(result.conflicts.is_empty());
    assert_eq!(
        result.graph.node(&NodeId::from("a")).unwrap().props["fill"],
        PropValue::color("#0000ff")
    );
}

#[test]
fn custom_value_resolves_property_conflict() {
    let base = base_scene();
    let mut ours = base.clone();
    let mut theirs = base.clone();
    set_prop(&mut ours, "a", "fill", PropValue::color("#ff0000"));
    set_prop(&mut theirs, "a", "fill", PropValue::color("#0000ff"));

    let mut result = merge(&base, &ours, &theirs).unwrap();
    result
        .resolve_conflict(0, ResolutionChoice::Value(PropValue::color("#123456")))
        .unwrap();
    assert_eq!(
        result.graph.node(&NodeId::from("a")).unwrap().props["fill"],
        PropValue::color("#123456")
    );
}

#[test]
fn edit_on_one_side_and_deletion_cleanly_delete() {
    let base = base_scene();
    let mut ours = base.clone();
    ours.remove_subtree(&NodeId::from("b")).unwrap();
    // The other side did not touch b, so this is not a delete/modify conflict.
    let result = merge(&base, &ours, &base).unwrap();
    assert!(!result.has_conflicts());
    assert!(result.graph.node(&NodeId::from("b")).is_none());
    assert_eq!(result.graph.root_node().children, vec![NodeId::from("a")]);
}

#[test]
fn delete_modify_conflict_keeps_graph_valid_and_can_be_resolved_either_way() {
    let base = base_scene();
    let mut ours = base.clone();
    let mut theirs = base.clone();
    set_prop(&mut ours, "a", "fill", PropValue::color("#ff0000"));
    theirs.remove_subtree(&NodeId::from("a")).unwrap();

    let mut result = merge(&base, &ours, &theirs).unwrap();
    assert!(result.has_conflicts());
    assert_eq!(
        conflict_fields(&result),
        vec![("a".to_owned(), "presence".to_owned())]
    );
    assert!(result.graph.node(&NodeId::from("a")).is_some());
    assert_eq!(
        result.graph.node(&NodeId::from("a")).unwrap().props["fill"],
        PropValue::color("#ff0000")
    );

    result
        .resolve_conflict(0, ResolutionChoice::Theirs)
        .unwrap();
    assert!(result.graph.node(&NodeId::from("a")).is_none());
    assert_eq!(result.graph.root_node().children, vec![NodeId::from("b")]);
    result.graph.validate().unwrap();
}

#[test]
fn deleting_a_subtree_while_the_other_side_modifies_it_restores_on_resolution() {
    let mut base = SceneGraph::new("root", "group");
    add_child(&mut base, "root", "group-node");
    base.nodes
        .get_mut(&NodeId::from("group-node"))
        .unwrap()
        .kind = "group".to_owned();
    add_child(&mut base, "group-node", "deep");
    set_prop(&mut base, "deep", "fill", PropValue::color("#000000"));

    let mut ours = base.clone();
    ours.remove_subtree(&NodeId::from("group-node")).unwrap();
    let mut theirs = base.clone();
    set_prop(&mut theirs, "deep", "fill", PropValue::color("#ffffff"));

    let mut result = merge(&base, &ours, &theirs).unwrap();
    assert_eq!(
        conflict_fields(&result),
        vec![("group-node".to_owned(), "presence".to_owned())]
    );
    assert!(result.graph.node(&NodeId::from("group-node")).is_none());
    assert!(result.graph.node(&NodeId::from("deep")).is_none());

    result
        .resolve_conflict(0, ResolutionChoice::Theirs)
        .unwrap();
    assert!(result.graph.node(&NodeId::from("group-node")).is_some());
    assert_eq!(
        result.graph.node(&NodeId::from("deep")).unwrap().props["fill"],
        PropValue::color("#ffffff")
    );
    result.graph.validate().unwrap();
}

#[test]
fn conflicting_moves_are_reported_while_keeping_a_valid_tree() {
    let mut base = SceneGraph::new("root", "group");
    add_child(&mut base, "root", "left");
    add_child(&mut base, "root", "right");
    add_child(&mut base, "root", "other");
    base.nodes.get_mut(&NodeId::from("left")).unwrap().kind = "group".to_owned();
    base.nodes.get_mut(&NodeId::from("right")).unwrap().kind = "group".to_owned();
    base.nodes.get_mut(&NodeId::from("other")).unwrap().kind = "group".to_owned();
    add_child(&mut base, "left", "mover");

    let mut ours = base.clone();
    ours.move_node(&NodeId::from("mover"), &NodeId::from("right"), 0)
        .unwrap();
    let mut theirs = base.clone();
    theirs
        .move_node(&NodeId::from("mover"), &NodeId::from("other"), 0)
        .unwrap();

    let mut result = merge(&base, &ours, &theirs).unwrap();
    assert_eq!(
        conflict_fields(&result),
        vec![("mover".to_owned(), "parent".to_owned())]
    );
    assert_eq!(
        result.graph.node(&NodeId::from("mover")).unwrap().parent,
        Some(NodeId::from("right"))
    );
    result.graph.validate().unwrap();

    result
        .resolve_conflict(0, ResolutionChoice::Theirs)
        .unwrap();
    assert_eq!(
        result.graph.node(&NodeId::from("mover")).unwrap().parent,
        Some(NodeId::from("other"))
    );
    assert_eq!(
        result.graph.node(&NodeId::from("right")).unwrap().children,
        Vec::<NodeId>::new()
    );
    result.graph.validate().unwrap();
}

#[test]
fn cross_side_moves_that_form_a_cycle_are_broken_with_a_conflict() {
    let mut base = SceneGraph::new("root", "group");
    add_child(&mut base, "root", "a");
    add_child(&mut base, "root", "b");

    let mut ours = base.clone();
    ours.move_node(&NodeId::from("a"), &NodeId::from("b"), 0)
        .unwrap();
    let mut theirs = base.clone();
    theirs
        .move_node(&NodeId::from("b"), &NodeId::from("a"), 0)
        .unwrap();

    let result = merge(&base, &ours, &theirs).unwrap();
    assert!(result.graph.node(&NodeId::from("a")).is_some());
    assert!(result.graph.node(&NodeId::from("b")).is_some());
    assert_eq!(
        conflict_fields(&result),
        vec![("a".to_owned(), "parent".to_owned())]
    );
    result.graph.validate().unwrap();
}

#[test]
fn both_sides_add_different_children_to_same_parent() {
    let base = base_scene();
    let mut ours = base.clone();
    let mut theirs = base.clone();
    add_child(&mut ours, "root", "ours-node");
    add_child(&mut theirs, "root", "theirs-node");

    let result = merge(&base, &ours, &theirs).unwrap();
    assert!(!result.has_conflicts());
    assert_eq!(
        result.graph.root_node().children,
        vec![
            NodeId::from("a"),
            NodeId::from("b"),
            NodeId::from("ours-node"),
            NodeId::from("theirs-node"),
        ]
    );
}

#[test]
fn both_sides_add_same_node_with_different_props_conflicts_per_property() {
    let base = base_scene();
    let mut ours = base.clone();
    let mut theirs = base.clone();
    add_child(&mut ours, "root", "new");
    add_child(&mut theirs, "root", "new");
    set_prop(&mut ours, "new", "fill", PropValue::color("#ff0000"));
    set_prop(&mut ours, "new", "stroke", PropValue::color("#111111"));
    set_prop(&mut theirs, "new", "fill", PropValue::color("#0000ff"));
    set_prop(&mut theirs, "new", "stroke", PropValue::color("#111111"));

    let result = merge(&base, &ours, &theirs).unwrap();
    assert_eq!(
        conflict_fields(&result),
        vec![("new".to_owned(), "prop:fill".to_owned())]
    );
    assert_eq!(
        result.graph.node(&NodeId::from("new")).unwrap().props["stroke"],
        PropValue::color("#111111")
    );
}

#[test]
fn conflicting_reorders_are_first_class_conflicts() {
    let mut base = SceneGraph::new("root", "group");
    for id in ["a", "b", "c"] {
        add_child(&mut base, "root", id);
    }
    let mut ours = base.clone();
    ours.reorder_children(
        &root(),
        vec![NodeId::from("b"), NodeId::from("a"), NodeId::from("c")],
    )
    .unwrap();
    let mut theirs = base.clone();
    theirs
        .reorder_children(
            &root(),
            vec![NodeId::from("a"), NodeId::from("c"), NodeId::from("b")],
        )
        .unwrap();

    let mut result = merge(&base, &ours, &theirs).unwrap();
    assert_eq!(
        conflict_fields(&result),
        vec![("root".to_owned(), "children".to_owned())]
    );
    assert_eq!(
        result.graph.root_node().children,
        vec![NodeId::from("b"), NodeId::from("a"), NodeId::from("c"),]
    );

    result
        .resolve_conflict(0, ResolutionChoice::Theirs)
        .unwrap();
    assert_eq!(
        result.graph.root_node().children,
        vec![NodeId::from("a"), NodeId::from("c"), NodeId::from("b"),]
    );
}

#[test]
fn asset_changes_merge_and_conflict() {
    let base = base_scene();
    let mut ours = base.clone();
    let mut theirs = base.clone();
    let asset_a = vgit_core::BlobHash::of(b"asset-a");
    let asset_b = vgit_core::BlobHash::of(b"asset-b");
    ours.nodes.get_mut(&NodeId::from("a")).unwrap().assets = vec![asset_a];
    theirs.nodes.get_mut(&NodeId::from("b")).unwrap().assets = vec![asset_b];

    let result = merge(&base, &ours, &theirs).unwrap();
    assert!(!result.has_conflicts());
    assert_eq!(
        result.graph.node(&NodeId::from("a")).unwrap().assets,
        vec![asset_a]
    );
    assert_eq!(
        result.graph.node(&NodeId::from("b")).unwrap().assets,
        vec![asset_b]
    );

    let mut ours2 = base.clone();
    let mut theirs2 = base.clone();
    ours2.nodes.get_mut(&NodeId::from("a")).unwrap().assets = vec![asset_a];
    theirs2.nodes.get_mut(&NodeId::from("a")).unwrap().assets = vec![asset_b];
    let mut result = merge(&base, &ours2, &theirs2).unwrap();
    assert_eq!(
        conflict_fields(&result),
        vec![("a".to_owned(), "assets".to_owned())]
    );
    assert_eq!(
        result.graph.node(&NodeId::from("a")).unwrap().assets,
        vec![asset_a]
    );
    result
        .resolve_conflict(0, ResolutionChoice::Theirs)
        .unwrap();
    assert_eq!(
        result.graph.node(&NodeId::from("a")).unwrap().assets,
        vec![asset_b]
    );
}

#[test]
fn kind_conflicts_are_reported_and_resolvable() {
    let base = base_scene();
    let mut ours = base.clone();
    let mut theirs = base.clone();
    ours.nodes.get_mut(&NodeId::from("a")).unwrap().kind = "circle".to_owned();
    theirs.nodes.get_mut(&NodeId::from("a")).unwrap().kind = "ellipse".to_owned();

    let mut result = merge(&base, &ours, &theirs).unwrap();
    assert_eq!(
        conflict_fields(&result),
        vec![("a".to_owned(), "kind".to_owned())]
    );
    assert_eq!(
        result.graph.node(&NodeId::from("a")).unwrap().kind,
        "circle"
    );

    result
        .resolve_conflict(0, ResolutionChoice::Theirs)
        .unwrap();
    assert_eq!(
        result.graph.node(&NodeId::from("a")).unwrap().kind,
        "ellipse"
    );
    result.graph.validate().unwrap();
}

#[test]
fn adding_a_node_under_an_added_parent_works_from_both_sides() {
    let base = base_scene();
    let mut ours = base.clone();
    add_child(&mut ours, "root", "ours-group");
    ours.nodes
        .get_mut(&NodeId::from("ours-group"))
        .unwrap()
        .kind = "group".to_owned();
    add_child(&mut ours, "ours-group", "ours-child");
    let mut theirs = base.clone();
    add_child(&mut theirs, "root", "theirs-group");
    theirs
        .nodes
        .get_mut(&NodeId::from("theirs-group"))
        .unwrap()
        .kind = "group".to_owned();
    add_child(&mut theirs, "theirs-group", "theirs-child");

    let result = merge(&base, &ours, &theirs).unwrap();
    assert!(!result.has_conflicts());
    assert_eq!(
        result
            .graph
            .node(&NodeId::from("ours-child"))
            .unwrap()
            .parent,
        Some(NodeId::from("ours-group"))
    );
    assert_eq!(
        result
            .graph
            .node(&NodeId::from("theirs-child"))
            .unwrap()
            .parent,
        Some(NodeId::from("theirs-group"))
    );
    result.graph.validate().unwrap();
}

#[test]
fn diff_reports_typed_changes() {
    let base = base_scene();
    let mut target = base.clone();
    set_prop(&mut target, "a", "fill", PropValue::color("#ff0000"));
    target.nodes.get_mut(&NodeId::from("b")).unwrap().assets =
        vec![vgit_core::BlobHash::of(b"image")];
    target.nodes.get_mut(&NodeId::from("b")).unwrap().kind = "circle".to_owned();
    add_child(&mut target, "a", "child");
    target
        .reorder_children(&root(), vec![NodeId::from("b"), NodeId::from("a")])
        .unwrap();

    let scene_diff = diff(&base, &target);
    assert!(scene_diff.iter().any(|change| matches!(
        change,
        SceneChange::NodeAdded { node } if node.id == NodeId::from("child")
    )));
    assert!(scene_diff.iter().any(|change| matches!(
        change,
        SceneChange::PropChanged { node_id, field, .. }
            if node_id == &NodeId::from("a") && field == "fill"
    )));
    assert!(scene_diff.iter().any(|change| matches!(
        change,
        SceneChange::AssetChanged { node_id, .. } if node_id == &NodeId::from("b")
    )));
    assert!(scene_diff.iter().any(|change| matches!(
        change,
        SceneChange::NodeKindChanged { node_id, .. } if node_id == &NodeId::from("b")
    )));
    assert!(scene_diff.iter().any(|change| matches!(
        change,
        SceneChange::NodeReordered { parent, .. } if parent == &root()
    )));
}

#[test]
fn diff_reports_removal_and_moves() {
    let base = base_scene();
    let mut target = base.clone();
    target.remove_subtree(&NodeId::from("b")).unwrap();
    target.nodes.get_mut(&NodeId::from("a")).unwrap().kind = "group".to_owned();
    target.nodes.get_mut(&NodeId::from("a")).unwrap().children = Vec::new();

    let scene_diff = diff(&base, &target);
    assert!(scene_diff.iter().any(|change| matches!(
        change,
        SceneChange::NodeRemoved { node } if node.id == NodeId::from("b")
    )));

    let mut base = SceneGraph::new("root", "group");
    add_child(&mut base, "root", "a");
    add_child(&mut base, "root", "b");
    add_child(&mut base, "a", "mover");
    let mut target = base.clone();
    target
        .move_node(&NodeId::from("mover"), &NodeId::from("b"), 0)
        .unwrap();
    let scene_diff = diff(&base, &target);
    assert!(scene_diff.iter().any(|change| matches!(
        change,
        SceneChange::NodeMoved { node_id, from_parent, to_parent, .. }
            if node_id == &NodeId::from("mover")
                && from_parent == &Some(NodeId::from("a"))
                && to_parent == &Some(NodeId::from("b"))
    )));
}

#[test]
fn conflicts_serialize_as_first_class_records() {
    let conflict = Conflict {
        node_id: NodeId::from("a"),
        field: "prop:fill".to_owned(),
        base: Some(PropValue::color("#000000")),
        ours: Some(PropValue::color("#ff0000")),
        theirs: Some(PropValue::color("#0000ff")),
    };
    let json = serde_json::to_string(&conflict).unwrap();
    let round_trip: Conflict = serde_json::from_str(&json).unwrap();
    assert_eq!(conflict, round_trip);
}

struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    fn pick<'a, T>(&mut self, values: &'a [T]) -> &'a T {
        &values[(self.next() as usize) % values.len()]
    }
}

fn exercise_random_edits(graph: &mut SceneGraph, rng: &mut Lcg, label: &str, edits: usize) {
    for edit in 0..edits {
        let ids: Vec<NodeId> = graph.nodes.keys().cloned().collect();
        let non_root: Vec<NodeId> = ids
            .iter()
            .filter(|id| **id != graph.root)
            .cloned()
            .collect();
        match rng.next() % 5 {
            0 => {
                let node = rng.pick(&ids).clone();
                let value = match rng.next() % 4 {
                    0 => PropValue::color("#ff0000"),
                    1 => PropValue::color("#00ff00"),
                    2 => PropValue::Number((rng.next() % 100) as f64),
                    _ => PropValue::string(format!("{label}-{edit}")),
                };
                graph.set_prop(&node, "fill", value).unwrap();
            }
            1 => {
                let parent = rng.pick(&ids).clone();
                let id = NodeId::from(format!("{label}-added-{edit}"));
                if !graph.nodes.contains_key(&id) {
                    let _ = graph.add_child(&parent, SceneNode::new(id, "rect"));
                }
            }
            2 if !non_root.is_empty() => {
                let node = rng.pick(&non_root).clone();
                let _ = graph.remove_subtree(&node);
            }
            3 if !non_root.is_empty() => {
                let node = rng.pick(&non_root).clone();
                let parent = rng.pick(&ids).clone();
                let _ = graph.move_node(&node, &parent, 0);
            }
            _ => {
                let node = rng.pick(&ids).clone();
                if let Some(parent) = graph.nodes.get_mut(&node) {
                    if parent.children.len() > 1 {
                        parent.children.reverse();
                    }
                }
            }
        }
    }
    graph.validate().unwrap();
}

#[test]
fn randomized_mixed_edits_always_merge_to_a_valid_graph() {
    for seed in 0..80 {
        let mut base = SceneGraph::new("root", "group");
        for group in 0..3 {
            let group_id = NodeId::from(format!("g{group}"));
            base.add_child(
                &NodeId::from("root"),
                SceneNode::new(group_id.clone(), "group"),
            )
            .unwrap();
            for leaf in 0..2 {
                base.add_child(
                    &group_id,
                    SceneNode::new(format!("g{group}-leaf{leaf}"), "rect"),
                )
                .unwrap();
            }
        }

        let mut ours = base.clone();
        let mut theirs = base.clone();
        let mut ours_rng = Lcg::new(seed * 2 + 1);
        let mut theirs_rng = Lcg::new(seed * 2 + 2);
        exercise_random_edits(&mut ours, &mut ours_rng, "ours", 6);
        exercise_random_edits(&mut theirs, &mut theirs_rng, "theirs", 6);

        let result = merge(&base, &ours, &theirs)
            .unwrap_or_else(|error| panic!("seed {seed}: merge failed: {error}"));
        result
            .graph
            .validate()
            .unwrap_or_else(|error| panic!("seed {seed}: invalid merged graph: {error}"));
        assert_eq!(
            SceneGraph::from_canonical_bytes(&result.graph.to_canonical_bytes().unwrap()).unwrap(),
            result.graph,
            "seed {seed}: merged graph must round-trip canonically"
        );
    }
}

#[test]
fn both_sides_adding_the_same_parent_with_different_child_order_conflicts() {
    let base = SceneGraph::new("root", "group");

    let mut ours = base.clone();
    ours.add_child(&root(), SceneNode::new("g", "group"))
        .unwrap();
    ours.add_child(&NodeId::from("g"), SceneNode::new("x", "rect"))
        .unwrap();
    ours.add_child(&NodeId::from("g"), SceneNode::new("y", "rect"))
        .unwrap();

    let mut theirs = base.clone();
    theirs
        .add_child(&root(), SceneNode::new("g", "group"))
        .unwrap();
    theirs
        .add_child(&NodeId::from("g"), SceneNode::new("y", "rect"))
        .unwrap();
    theirs
        .add_child(&NodeId::from("g"), SceneNode::new("x", "rect"))
        .unwrap();

    let mut result = merge(&base, &ours, &theirs).unwrap();
    assert_eq!(
        conflict_fields(&result),
        vec![("g".to_owned(), "children".to_owned())]
    );
    assert_eq!(
        result.graph.node(&NodeId::from("g")).unwrap().children,
        vec![NodeId::from("x"), NodeId::from("y")]
    );

    result
        .resolve_conflict(0, ResolutionChoice::Theirs)
        .unwrap();
    assert_eq!(
        result.graph.node(&NodeId::from("g")).unwrap().children,
        vec![NodeId::from("y"), NodeId::from("x")]
    );
    result.graph.validate().unwrap();
}

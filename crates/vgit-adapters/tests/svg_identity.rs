use vgit_adapters::SvgAdapter;
use vgit_core::{SceneAdapter, SceneChange, diff, merge};

const BASE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><g><rect x="10" y="10" width="20" height="20" fill="#000000"/><circle cx="50" cy="50" r="5" fill="#ffffff"/></g></svg>"##;

const OURS: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><g><rect x="0" y="0" width="5" height="5" fill="#00ff00"/><rect x="10" y="10" width="20" height="20" fill="#000000"/><circle cx="50" cy="50" r="5" fill="#ffffff"/></g></svg>"##;

const THEIRS: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><g><rect x="10" y="10" width="20" height="20" fill="#ff0000"/><circle cx="50" cy="50" r="5" fill="#ffffff"/></g></svg>"##;

fn parse(source: &str) -> vgit_core::SceneGraph {
    SvgAdapter::new().parse(source.as_bytes()).unwrap()
}

#[test]
fn inserted_idless_sibling_is_an_addition_not_mass_replacement() {
    let base = parse(BASE);
    let ours = parse(OURS);
    let scene_diff = diff(&base, &ours);
    assert_eq!(
        scene_diff.len(),
        1,
        "expected one addition, got {:#?}",
        scene_diff
    );
    assert!(matches!(
        &scene_diff.changes[0],
        SceneChange::NodeAdded { node } if node.kind == "rect"
    ));
}

#[test]
fn inserting_idless_sibling_and_recoloring_existing_rect_merges_cleanly() {
    let base = parse(BASE);
    let ours = parse(OURS);
    let theirs = parse(THEIRS);

    let result = merge(&base, &ours, &theirs).unwrap();
    assert!(
        result.conflicts.is_empty(),
        "unexpected conflicts: {:#?}",
        result.conflicts
    );

    let graph = &result.graph;
    let g = graph.nodes.values().find(|node| node.kind == "g").unwrap();
    assert_eq!(g.children.len(), 3);

    let rects: Vec<_> = graph
        .nodes
        .values()
        .filter(|node| node.kind == "rect")
        .collect();
    assert_eq!(rects.len(), 2);
    assert!(rects.iter().any(|node| {
        node.props.get("x") == Some(&vgit_core::PropValue::Number(10.0))
            && node.props.get("fill") == Some(&vgit_core::PropValue::color("#ff0000"))
    }));
    assert!(rects.iter().any(|node| {
        node.props.get("x") == Some(&vgit_core::PropValue::Number(0.0))
            && node.props.get("fill") == Some(&vgit_core::PropValue::color("#00ff00"))
    }));
}

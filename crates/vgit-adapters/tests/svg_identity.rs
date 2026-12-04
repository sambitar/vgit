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

const TWO_IDENTICAL: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><g><rect x="10" y="10" width="20" height="20" fill="#000000"/><rect x="10" y="10" width="20" height="20" fill="#000000"/></g></svg>"##;

const TWO_FIRST_RED: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><g><rect x="10" y="10" width="20" height="20" fill="#ff0000"/><rect x="10" y="10" width="20" height="20" fill="#000000"/></g></svg>"##;

const TWO_SECOND_BLUE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><g><rect x="10" y="10" width="20" height="20" fill="#000000"/><rect x="10" y="10" width="20" height="20" fill="#0000ff"/></g></svg>"##;

const THREE_IDENTICAL_INSERTED: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><g><rect x="10" y="10" width="20" height="20" fill="#000000"/><rect x="10" y="10" width="20" height="20" fill="#000000"/><rect x="10" y="10" width="20" height="20" fill="#000000"/></g></svg>"##;

const ONE_IDENTICAL: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><g><rect x="10" y="10" width="20" height="20" fill="#000000"/></g></svg>"##;

fn rect_fills(graph: &vgit_core::SceneGraph) -> Vec<String> {
    graph
        .nodes
        .values()
        .filter(|node| node.kind == "rect")
        .map(|node| {
            node.props
                .get("fill")
                .and_then(vgit_core::PropValue::as_str)
                .unwrap_or("")
                .to_owned()
        })
        .collect()
}

#[test]
fn identical_repeated_elements_keep_disjoint_edits_on_distinct_nodes() {
    let base = parse(TWO_IDENTICAL);
    let ours = parse(TWO_FIRST_RED);
    let theirs = parse(TWO_SECOND_BLUE);
    let result = merge(&base, &ours, &theirs).unwrap();
    assert!(result.conflicts.is_empty(), "{:#?}", result.conflicts);
    let mut fills = rect_fills(&result.graph);
    fills.sort();
    assert_eq!(fills, vec!["#0000ff", "#ff0000"]);
}

#[test]
fn ambiguous_identical_insertion_and_deletion_are_deterministic() {
    let base = parse(ONE_IDENTICAL);
    let ours = parse(TWO_IDENTICAL);
    let diff_one = diff(&base, &ours);
    let diff_two = diff(&base, &ours);
    assert_eq!(
        diff_one, diff_two,
        "ambiguous identity must be deterministic"
    );
    ours.validate().unwrap();

    let base = parse(TWO_IDENTICAL);
    let deletion = parse(ONE_IDENTICAL);
    let diff_one = diff(&base, &deletion);
    let diff_two = diff(&base, &deletion);
    assert_eq!(diff_one, diff_two);
    deletion.validate().unwrap();

    let insertion = parse(THREE_IDENTICAL_INSERTED);
    let recolor = parse(TWO_FIRST_RED);
    let result = merge(&base, &insertion, &recolor).unwrap();
    result.graph.validate().unwrap();
    assert!(
        !rect_fills(&result.graph).is_empty(),
        "recolored element must not disappear"
    );
}

#[test]
fn ambiguous_identical_reordering_is_deterministic_and_valid() {
    let base = parse(&two_reordered_with_fills("#ff0000", "#0000ff"));
    let reordered = parse(&two_reordered_with_fills("#0000ff", "#ff0000"));
    let diff_one = diff(&base, &reordered);
    let diff_two = diff(&base, &reordered);
    assert_eq!(diff_one, diff_two);
    reordered.validate().unwrap();
    assert_eq!(rect_fills(&reordered), vec!["#0000ff", "#ff0000"]);
}

fn two_reordered_with_fills(first: &str, second: &str) -> String {
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><g><rect x="10" y="10" width="20" height="20" fill="{first}"/><rect x="10" y="10" width="20" height="20" fill="{second}"/></g></svg>"##
    )
}

#[test]
fn idless_deletion_and_reordering_use_typed_changes() {
    let base = parse(
        r##"<svg xmlns="http://www.w3.org/2000/svg"><g><rect x="10" y="10" width="20" height="20"/><rect x="40" y="10" width="20" height="20"/><circle cx="50" cy="50" r="5"/></g></svg>"##,
    );
    let deleted = parse(
        r##"<svg xmlns="http://www.w3.org/2000/svg"><g><rect x="10" y="10" width="20" height="20"/><rect x="40" y="10" width="20" height="20"/></g></svg>"##,
    );
    let deletion = diff(&base, &deleted);
    assert!(deletion.changes.iter().any(|change| matches!(
        change,
        SceneChange::NodeRemoved { node } if node.kind == "circle"
    )));

    let reordered = parse(
        r##"<svg xmlns="http://www.w3.org/2000/svg"><g><rect x="40" y="10" width="20" height="20"/><rect x="10" y="10" width="20" height="20"/><circle cx="50" cy="50" r="5"/></g></svg>"##,
    );
    let reorder = diff(&base, &reordered);
    assert!(
        reorder
            .changes
            .iter()
            .any(|change| matches!(change, SceneChange::NodeReordered { .. }))
    );
}

#[test]
fn malformed_svg_is_rejected() {
    let adapter = SvgAdapter::new();
    assert!(adapter.parse(b"<svg><g><rect></svg>").is_err());
    assert!(adapter.parse(b"<svg><text>unterminated").is_err());
}

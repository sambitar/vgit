use vgit_adapters::{SvgAdapter, TEXT_NODE_KIND, TEXT_PROP};
use vgit_core::{NodeId, PropValue, ResolutionChoice, SceneAdapter, merge};

const BASE_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" id="canvas" width="100" height="80">
  <g id="layer">
    <rect id="box" x="10" y="20" width="30" height="40" fill="#000000"/>
    <circle id="dot" cx="50" cy="50" r="5" fill="#000000"/>
  </g>
</svg>"##;

fn svg_with_fills(box_fill: &str, dot_fill: &str) -> String {
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" id="canvas" width="100" height="80"><g id="layer"><rect id="box" x="10" y="20" width="30" height="40" fill="{box_fill}"/><circle id="dot" cx="50" cy="50" r="5" fill="{dot_fill}"/></g></svg>"##
    )
}

fn parse(source: &str) -> vgit_core::SceneGraph {
    SvgAdapter::new().parse(source.as_bytes()).unwrap()
}

#[test]
fn parses_ids_attributes_numbers_colors_and_text() {
    let source = r##"<svg xmlns="http://www.w3.org/2000/svg" id="canvas" width="100">
      <rect id="box" x="10.5" opacity="0.5" fill="#ff0000" data-name="hero"/>
      <text id="label">Hello &amp; goodbye</text>
    </svg>"##;
    let graph = parse(source);
    assert_eq!(graph.root, NodeId::from("canvas"));
    assert_eq!(graph.root_node().props["width"], PropValue::Number(100.0));
    assert_eq!(graph.root_node().props["id"], PropValue::string("canvas"));

    let box_node = graph.node(&NodeId::from("box")).unwrap();
    assert_eq!(box_node.kind, "rect");
    assert_eq!(box_node.props["x"], PropValue::Number(10.5));
    assert_eq!(box_node.props["opacity"], PropValue::Number(0.5));
    assert_eq!(box_node.props["fill"], PropValue::color("#ff0000"));
    assert_eq!(box_node.props["data-name"], PropValue::string("hero"));

    let label = graph.node(&NodeId::from("label")).unwrap();
    assert_eq!(label.props[TEXT_PROP], PropValue::string("Hello & goodbye"));
}

#[test]
fn assigns_deterministic_structural_ids_when_ids_are_omitted() {
    let source =
        r##"<svg xmlns="http://www.w3.org/2000/svg"><g><rect x="1"/></g><circle cx="2"/></svg>"##;
    let first = parse(source);
    let second = parse(source);
    assert_eq!(first, second);
    assert!(first.node(&NodeId::from("svg")).is_some());
    assert!(first.node(&NodeId::from("svg/g:0")).is_some());
    assert!(first.node(&NodeId::from("svg/g:0/rect:0")).is_some());
    assert!(first.node(&NodeId::from("svg/circle:1")).is_some());
    assert!(!first.root_node().props.contains_key("id"));
}

#[test]
fn round_trips_svg_and_produces_preview() {
    let adapter = SvgAdapter::new();
    let graph = adapter.parse(BASE_SVG.as_bytes()).unwrap();
    let serialized = adapter.serialize(&graph).unwrap();
    let reparsed = adapter.parse(&serialized).unwrap();
    assert_eq!(graph, reparsed);
    assert!(adapter.preview_svg(&graph).unwrap().starts_with("<svg"));
    assert!(adapter.preview_svg(&graph).unwrap().contains("id=\"box\""));
}

#[test]
fn round_trips_generated_ids_text_and_escaping() {
    let source = r##"<svg xmlns="http://www.w3.org/2000/svg"><text fill="red">A &lt; B &amp; C</text></svg>"##;
    let adapter = SvgAdapter::new();
    let graph = adapter.parse(source.as_bytes()).unwrap();
    let serialized = String::from_utf8(adapter.serialize(&graph).unwrap()).unwrap();
    assert!(serialized.contains("A &lt; B &amp; C"));
    assert!(serialized.contains("fill=\"red\""));
    let reparsed = adapter.parse(serialized.as_bytes()).unwrap();
    assert_eq!(graph, reparsed);
}

#[test]
fn preserves_xlink_prefix_and_declares_namespace() {
    let source = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"><use id="u" xlink:href="#shape"/></svg>"##;
    let adapter = SvgAdapter::new();
    let graph = adapter.parse(source.as_bytes()).unwrap();
    assert_eq!(
        graph.node(&NodeId::from("u")).unwrap().props["xlink:href"],
        PropValue::string("#shape")
    );
    let serialized = String::from_utf8(adapter.serialize(&graph).unwrap()).unwrap();
    assert!(serialized.contains("xmlns:xlink=\"http://www.w3.org/1999/xlink\""));
    assert!(serialized.contains("xlink:href=\"#shape\""));
    assert_eq!(adapter.parse(serialized.as_bytes()).unwrap(), graph);
}

#[test]
fn preserves_custom_namespace_declarations_on_any_element() {
    let source = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:meta="urn:root-meta"><g id="layer" xmlns:svgx="urn:svgx"><rect id="r" meta:name="root" svgx:tag="child"/></g></svg>"##;
    let adapter = SvgAdapter::new();
    let graph = adapter.parse(source.as_bytes()).unwrap();
    assert_eq!(
        graph.root_node().props["xmlns:meta"],
        PropValue::string("urn:root-meta")
    );
    assert_eq!(
        graph.node(&NodeId::from("layer")).unwrap().props["xmlns:svgx"],
        PropValue::string("urn:svgx")
    );

    let serialized = String::from_utf8(adapter.serialize(&graph).unwrap()).unwrap();
    assert!(serialized.contains("xmlns:meta=\"urn:root-meta\""));
    assert!(serialized.contains("xmlns:svgx=\"urn:svgx\""));
    assert!(serialized.contains("meta:name=\"root\""));
    assert!(serialized.contains("svgx:tag=\"child\""));
    assert_eq!(adapter.parse(serialized.as_bytes()).unwrap(), graph);
}

#[test]
fn semantic_svg_merge_combines_disjoint_shape_edits() {
    let adapter = SvgAdapter::new();
    let base = adapter
        .parse(svg_with_fills("#000000", "#000000").as_bytes())
        .unwrap();
    let ours = adapter
        .parse(svg_with_fills("#ff0000", "#000000").as_bytes())
        .unwrap();
    let theirs = adapter
        .parse(svg_with_fills("#000000", "#0000ff").as_bytes())
        .unwrap();

    let result = merge(&base, &ours, &theirs).unwrap();
    assert!(!result.has_conflicts());
    assert_eq!(
        result.graph.node(&NodeId::from("box")).unwrap().props["fill"],
        PropValue::color("#ff0000")
    );
    assert_eq!(
        result.graph.node(&NodeId::from("dot")).unwrap().props["fill"],
        PropValue::color("#0000ff")
    );

    let bytes = adapter.serialize(&result.graph).unwrap();
    let reparsed = adapter.parse(&bytes).unwrap();
    assert_eq!(result.graph, reparsed);
}

#[test]
fn svg_conflict_keeps_valid_document_and_resolves() {
    let adapter = SvgAdapter::new();
    let base = adapter
        .parse(svg_with_fills("#000000", "#000000").as_bytes())
        .unwrap();
    let ours = adapter
        .parse(svg_with_fills("#ff0000", "#000000").as_bytes())
        .unwrap();
    let theirs = adapter
        .parse(svg_with_fills("#0000ff", "#000000").as_bytes())
        .unwrap();

    let mut result = merge(&base, &ours, &theirs).unwrap();
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(result.conflicts[0].field, "prop:fill");
    assert!(result.conflicts[0].node_id == NodeId::from("box"));

    adapter.serialize(&result.graph).unwrap();
    result
        .resolve_conflict(0, ResolutionChoice::Theirs)
        .unwrap();
    assert_eq!(
        result.graph.node(&NodeId::from("box")).unwrap().props["fill"],
        PropValue::color("#0000ff")
    );
    adapter.serialize(&result.graph).unwrap();
}

#[test]
fn svg_child_added_by_one_side_merges_with_other_side_edit() {
    let adapter = SvgAdapter::new();
    let base = parse(
        r##"<svg xmlns="http://www.w3.org/2000/svg" id="canvas"><g id="layer"><rect id="box" fill="#000000"/></g></svg>"##,
    );
    let ours = parse(
        r##"<svg xmlns="http://www.w3.org/2000/svg" id="canvas"><g id="layer"><rect id="box" fill="#ff0000"/></g></svg>"##,
    );
    let theirs = parse(
        r##"<svg xmlns="http://www.w3.org/2000/svg" id="canvas"><g id="layer"><rect id="box" fill="#000000"/><circle id="dot" r="2"/></g></svg>"##,
    );

    let result = merge(&base, &ours, &theirs).unwrap();
    assert!(!result.has_conflicts());
    let layer = result.graph.node(&NodeId::from("layer")).unwrap();
    assert_eq!(
        layer.children,
        vec![NodeId::from("box"), NodeId::from("dot")]
    );
    let serialized = adapter.serialize(&result.graph).unwrap();
    assert_eq!(adapter.parse(&serialized).unwrap(), result.graph);
}

#[test]
fn rejects_non_svg_roots_and_duplicate_ids() {
    let adapter = SvgAdapter::new();
    assert!(adapter.parse(b"<html/>").is_err());
    assert!(adapter
        .parse(
            br##"<svg xmlns="http://www.w3.org/2000/svg"><rect id="same"/><circle id="same"/></svg>"##
        )
        .is_err());
}

#[test]
fn mixed_text_and_tspan_round_trip_preserves_order() {
    let source = r##"<svg xmlns="http://www.w3.org/2000/svg" id="canvas"><text id="label">Hello <tspan fill="red">world</tspan>!</text></svg>"##;
    let adapter = SvgAdapter::new();
    let graph = adapter.parse(source.as_bytes()).unwrap();
    let label = graph.node(&NodeId::from("label")).unwrap();
    assert!(!label.props.contains_key(TEXT_PROP));
    let kinds: Vec<&str> = label
        .children
        .iter()
        .map(|id| graph.node(id).unwrap().kind.as_str())
        .collect();
    assert_eq!(kinds, vec![TEXT_NODE_KIND, "tspan", TEXT_NODE_KIND]);
    let runs: Vec<&str> = label
        .children
        .iter()
        .filter_map(|id| graph.node(id))
        .filter(|node| node.kind == TEXT_NODE_KIND)
        .filter_map(|node| node.props.get(TEXT_PROP).and_then(PropValue::as_str))
        .collect();
    assert_eq!(runs, vec!["Hello ", "!"]);

    let serialized = String::from_utf8(adapter.serialize(&graph).unwrap()).unwrap();
    assert!(
        serialized.contains("<text id=\"label\">Hello <tspan fill=\"red\">world</tspan>!</text>")
    );
    let reparsed = adapter.parse(serialized.as_bytes()).unwrap();
    assert_eq!(graph, reparsed);
}

#[test]
fn mixed_content_with_multiple_children_never_reorders_text_runs() {
    let source = r##"<svg xmlns="http://www.w3.org/2000/svg"><text id="t"><tspan>A</tspan> + <tspan>B</tspan> = C</text></svg>"##;
    let adapter = SvgAdapter::new();
    let graph = adapter.parse(source.as_bytes()).unwrap();
    let serialized = String::from_utf8(adapter.serialize(&graph).unwrap()).unwrap();
    assert!(serialized.contains("<text id=\"t\"><tspan>A</tspan> + <tspan>B</tspan> = C</text>"));
    assert_eq!(adapter.parse(serialized.as_bytes()).unwrap(), graph);
}

#[test]
fn default_mixed_content_preserves_inter_element_spaces() {
    let source = r##"<svg xmlns="http://www.w3.org/2000/svg"><text id="t"><tspan>Hello</tspan> <tspan>world</tspan></text></svg>"##;
    let adapter = SvgAdapter::new();
    let graph = adapter.parse(source.as_bytes()).unwrap();
    let text = graph.node(&NodeId::from("t")).unwrap();
    let kinds: Vec<&str> = text
        .children
        .iter()
        .map(|id| graph.node(id).unwrap().kind.as_str())
        .collect();
    assert_eq!(kinds, vec!["tspan", TEXT_NODE_KIND, "tspan"]);
    assert_eq!(
        graph
            .node(&text.children[1])
            .unwrap()
            .props
            .get(TEXT_PROP)
            .and_then(PropValue::as_str),
        Some(" ")
    );

    let serialized = String::from_utf8(adapter.serialize(&graph).unwrap()).unwrap();
    assert!(serialized.contains("<text id=\"t\"><tspan>Hello</tspan> <tspan>world</tspan></text>"));
    assert_eq!(adapter.parse(serialized.as_bytes()).unwrap(), graph);
}

#[test]
fn xml_space_preserve_keeps_leading_trailing_and_inter_element_whitespace() {
    let source = r##"<svg xmlns="http://www.w3.org/2000/svg"><text id="t" xml:space="preserve">  <tspan>Hello</tspan>   <tspan>world</tspan>  </text></svg>"##;
    let adapter = SvgAdapter::new();
    let graph = adapter.parse(source.as_bytes()).unwrap();
    let text = graph.node(&NodeId::from("t")).unwrap();
    assert_eq!(text.children.len(), 5);
    let runs: Vec<&str> = text
        .children
        .iter()
        .filter_map(|id| graph.node(id))
        .filter(|node| node.kind == TEXT_NODE_KIND)
        .filter_map(|node| node.props.get(TEXT_PROP).and_then(PropValue::as_str))
        .collect();
    assert_eq!(runs, vec!["  ", "   ", "  "]);

    let serialized = String::from_utf8(adapter.serialize(&graph).unwrap()).unwrap();
    assert!(serialized.contains(
        "<text id=\"t\" xml:space=\"preserve\">  <tspan>Hello</tspan>   <tspan>world</tspan>  </text>"
    ));
    assert_eq!(adapter.parse(serialized.as_bytes()).unwrap(), graph);
}

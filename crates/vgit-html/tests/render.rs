use vgit_adapters::{JsonTokensAdapter, SvgAdapter};
use vgit_core::{SceneAdapter, diff, merge};
use vgit_html::{render, render_with_title};

fn svg(fill: &str) -> String {
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" id="canvas"><rect id="box" x="10" y="20" width="30" height="40" fill="{fill}"/><circle id="dot" cx="50" cy="50" r="8" fill="#ffffff"/></svg>"##
    )
}

fn json_tokens(brand: &str) -> String {
    format!(
        r##"{{"color":{{"brand":{{"$type":"color","$value":"{brand}"}},"accent":{{"$value":"#ffffff"}}}}}}"##
    )
}

#[test]
fn renders_all_three_visual_modes_with_filterable_semantic_panel() {
    let base = svg("#000000");
    let target = svg("#ff0000");
    let adapter = SvgAdapter::new();
    let base_graph = adapter.parse(base.as_bytes()).unwrap();
    let target_graph = adapter.parse(target.as_bytes()).unwrap();
    let scene_diff = diff(&base_graph, &target_graph);

    let html = render(&base, &target, &scene_diff, &[]);
    assert!(html.starts_with("<!doctype html>"));
    assert!(html.contains("Side by side"));
    assert!(html.contains("Swipe slider"));
    assert!(html.contains("Onion skin"));
    assert!(html.contains("data-mode=\"side\""));
    assert!(html.contains("data-mode=\"swipe\""));
    assert!(html.contains("data-mode=\"onion\""));
    assert!(html.contains("id=\"split-range\""));
    assert!(html.contains("id=\"opacity-range\""));
    assert!(html.contains("Semantic changes"));
    assert!(html.contains("data-filter=\"prop\""));
    assert!(html.contains("data-category=\"prop\""));
    assert!(html.contains("id=\"box\""));
    assert!(html.contains("class=\"swatch\""));
    assert!(html.contains("highlightNode"));
    assert!(html.contains("data-has-preview=\"true\""));
}

#[test]
fn renders_conflicts_with_three_way_values_and_swatches() {
    let base = svg("#000000");
    let ours = svg("#ff0000");
    let theirs = svg("#0000ff");
    let adapter = SvgAdapter::new();
    let base_graph = adapter.parse(base.as_bytes()).unwrap();
    let ours_graph = adapter.parse(ours.as_bytes()).unwrap();
    let theirs_graph = adapter.parse(theirs.as_bytes()).unwrap();
    let scene_diff = diff(&base_graph, &theirs_graph);
    let merged = merge(&base_graph, &ours_graph, &theirs_graph).unwrap();
    assert_eq!(merged.conflicts.len(), 1);

    let html = render(&base, &theirs, &scene_diff, &merged.conflicts);
    assert!(html.contains("conflict 0"));
    assert!(html.contains("prop:fill"));
    assert!(html.contains("unresolved conflict"));
    assert!(html.contains("base</span>"));
    assert!(html.contains("ours</span>"));
    assert!(html.contains("theirs</span>"));
    assert!(html.contains("#ff0000"));
    assert!(html.contains("#0000ff"));
    assert!(html.contains("data-category=\"conflict\""));
}

#[test]
fn sanitizes_active_svg_content_and_external_references() {
    let malicious = r##"<svg xmlns="http://www.w3.org/2000/svg" id="canvas" onload="alert(1)">
        <script>alert(1)</script>
        <rect id="box" fill="url(https://example.com/paint.svg#x)"/>
        <image id="remote" href="https://example.com/a.png"/>
    </svg>"##;
    let target = svg("#ff0000");
    let adapter = SvgAdapter::new();
    let base_graph = adapter.parse(malicious.as_bytes()).unwrap();
    let target_graph = adapter.parse(target.as_bytes()).unwrap();
    let scene_diff = diff(&base_graph, &target_graph);

    let html = render(malicious, &target, &scene_diff, &[]);
    assert!(!html.contains("<script>alert(1)</script>"));
    assert!(!html.contains("onload=\""));
    assert!(!html.contains("src=\"https://example.com"));
    assert!(!html.contains("href=\"https://example.com"));
    assert!(!html.contains("fill=\"url(https://example.com"));
    assert!(html.contains("id=\"box\""));
}

#[test]
fn falls_back_to_structured_token_diff_for_json() {
    let base = json_tokens("#000000");
    let target = json_tokens("#ff0000");
    let adapter = JsonTokensAdapter::new();
    let base_graph = adapter.parse(base.as_bytes()).unwrap();
    let target_graph = adapter.parse(target.as_bytes()).unwrap();
    let scene_diff = diff(&base_graph, &target_graph);

    let html = render(&base, &target, &scene_diff, &[]);
    assert!(html.contains("data-has-preview=\"false\""));
    assert!(html.contains("Token / JSON comparison"));
    assert!(html.contains("Token path"));
    assert!(html.contains("no visual preview"));
    assert!(html.contains("$/color/brand/$value"));
    assert!(html.contains("class=\"swatch\""));
    assert!(!html.contains("data-mode=\"side\""));
    assert!(!html.contains("Swipe slider"));
}

#[test]
fn escapes_titles_and_never_uses_external_assets() {
    let base = svg("#000000");
    let target = svg("#ff0000");
    let adapter = SvgAdapter::new();
    let base_graph = adapter.parse(base.as_bytes()).unwrap();
    let target_graph = adapter.parse(target.as_bytes()).unwrap();
    let scene_diff = diff(&base_graph, &target_graph);
    let html = render_with_title(
        &base,
        &target,
        &scene_diff,
        &[],
        "<script>alert('title')</script>",
    );
    assert!(html.contains("&lt;script&gt;alert(&#39;title&#39;)&lt;/script&gt;"));
    assert!(!html.contains("<script>alert('title')</script>"));
    assert!(!html.contains("<link"));
    assert!(!html.contains("<script src"));
    assert!(!html.contains("cdn."));
    assert!(!html.contains("@import"));
}

#[test]
fn includes_every_change_category_in_the_filter_bar() {
    let base = svg("#000000");
    let target = svg("#ff0000");
    let adapter = SvgAdapter::new();
    let base_graph = adapter.parse(base.as_bytes()).unwrap();
    let target_graph = adapter.parse(target.as_bytes()).unwrap();
    let scene_diff = diff(&base_graph, &target_graph);
    let html = render(&base, &target, &scene_diff, &[]);

    for filter in [
        "all",
        "added",
        "removed",
        "moved",
        "reordered",
        "prop",
        "other",
        "conflict",
    ] {
        assert!(
            html.contains(&format!("data-filter=\"{filter}\"")),
            "missing filter {filter}"
        );
    }
    assert!(html.contains("id=\"change-search\""));
}

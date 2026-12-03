use vgit_adapters::{SvgAdapter, TEXT_PROP};
use vgit_core::{NodeId, PropValue, SceneAdapter};

const DANGEROUS_ELEMENTS: &[&str] = &[
    "script",
    "foreignobject",
    "iframe",
    "object",
    "embed",
    "audio",
    "video",
];

/// Parses SVG through the vgit adapter, removes active content and external
/// resource references, and returns a canonical inline-safe document.
pub(crate) fn sanitize_svg(source: &str) -> Option<String> {
    let adapter = SvgAdapter::new();
    let mut graph = adapter.parse(source.as_bytes()).ok()?;

    let mut dangerous: Vec<NodeId> = graph
        .nodes
        .values()
        .filter(|node| {
            let kind = node.kind.to_ascii_lowercase();
            DANGEROUS_ELEMENTS.contains(&kind.as_str()) || graph_style_is_external(node)
        })
        .map(|node| node.id.clone())
        .collect();
    dangerous.sort();

    for id in dangerous.drain(..) {
        if id != graph.root && graph.nodes.contains_key(&id) {
            let _ = graph.remove_subtree(&id);
        }
    }

    for node in graph.nodes.values_mut() {
        node.props.retain(|key, value| {
            let lower = key.to_ascii_lowercase();
            if lower.starts_with("on") {
                return false;
            }
            if lower.starts_with("xmlns") {
                return true;
            }
            if lower == "style" {
                let Some(text) = value.as_str() else {
                    return false;
                };
                return !css_has_external_reference(text);
            }
            if is_url_attribute(&lower) {
                let Some(text) = value.as_str() else {
                    return false;
                };
                return is_safe_url(text);
            }
            !value_has_active_url(value)
        });
    }

    String::from_utf8(adapter.serialize(&graph).ok()?).ok()
}

fn graph_style_is_external(node: &vgit_core::SceneNode) -> bool {
    node.kind.eq_ignore_ascii_case("style")
        && node
            .props
            .get(TEXT_PROP)
            .and_then(PropValue::as_str)
            .is_some_and(css_has_external_reference)
}

fn is_url_attribute(key: &str) -> bool {
    let local = key.rsplit(':').next().unwrap_or(key);
    matches!(
        local,
        "href" | "src" | "action" | "formaction" | "poster" | "base"
    )
}

fn is_safe_url(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return true;
    }
    trimmed.to_ascii_lowercase().starts_with("data:image/")
}

fn value_has_active_url(value: &PropValue) -> bool {
    match value {
        PropValue::String(text) | PropValue::Color(text) => {
            let lower = text.to_ascii_lowercase();
            lower.contains("javascript:") || has_external_url_call(&lower)
        }
        PropValue::List(values) => values.iter().any(value_has_active_url),
        PropValue::Map(values) => values.values().any(value_has_active_url),
        _ => false,
    }
}

fn css_has_external_reference(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("@import")
        || lower.contains("javascript:")
        || lower.contains("expression(")
        || lower.contains("http:")
        || lower.contains("https:")
        || lower.contains("file:")
        || has_external_url_call(&lower)
}

/// True when a `url(...)` reference does not point at an in-document fragment
/// or a data URI, and therefore would require an external resource.
fn has_external_url_call(value: &str) -> bool {
    let mut rest = value;
    while let Some(index) = rest.find("url(") {
        let after = rest[index + 4..].trim_start();
        let after = after
            .strip_prefix('"')
            .or_else(|| after.strip_prefix('\''))
            .unwrap_or(after)
            .trim_start();
        if !after.starts_with('#') && !after.starts_with("data:") {
            return true;
        }
        rest = after;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_scripts_events_and_external_resources() {
        let source = r##"<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)">
            <script>alert('x')</script>
            <rect id="safe" width="10" height="10" fill="url(https://example.com/x.svg#p)"/>
            <image id="remote" href="https://example.com/a.png"/>
            <use id="local" href="#safe"/>
        </svg>"##;
        let sanitized = sanitize_svg(source).unwrap();
        assert!(!sanitized.contains("script"));
        assert!(!sanitized.contains("onload"));
        assert!(!sanitized.contains("example.com"));
        assert!(sanitized.contains("id=\"safe\""));
        assert!(sanitized.contains("href=\"#safe\""));
    }

    #[test]
    fn rejects_non_svg() {
        assert!(sanitize_svg("<html/>").is_none());
    }
}

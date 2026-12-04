use std::collections::{BTreeMap, BTreeSet};

use roxmltree::{Document, NodeType};
use vgit_core::{Error, NodeId, PropValue, Result, SceneAdapter, SceneGraph, SceneNode};

/// Reserved property key used for direct text content / synthetic text runs.
pub const TEXT_PROP: &str = "#text";
/// Synthetic node kind used to preserve ordered SVG mixed content.
pub const TEXT_NODE_KIND: &str = "#text";

/// SVG adapter: attributes become properties, elements become nodes.
///
/// Explicit `id` attributes are used verbatim as node IDs and are also retained
/// as the `id` property. Elements without an `id` receive a deterministic
/// structural ID derived from their ancestor IDs, tag, and sibling position.
#[derive(Clone, Copy, Debug, Default)]
pub struct SvgAdapter;

impl SvgAdapter {
    pub fn new() -> Self {
        Self
    }
}

impl SceneAdapter for SvgAdapter {
    fn format_id(&self) -> &'static str {
        "svg"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["svg"]
    }

    fn parse(&self, bytes: &[u8]) -> Result<SceneGraph> {
        let text = std::str::from_utf8(bytes)
            .map_err(|error| Error::Parse(format!("SVG is not valid UTF-8: {error}")))?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let document =
            Document::parse(text).map_err(|error| Error::Parse(format!("invalid XML: {error}")))?;
        let root = document.root_element();
        if root.tag_name().name() != "svg" {
            return Err(Error::Parse(format!(
                "expected an <svg> root element, found <{}>",
                root.tag_name().name()
            )));
        }

        let mut explicit_ids = BTreeSet::new();
        collect_explicit_ids(root, &mut explicit_ids)?;

        let mut used = BTreeSet::new();
        let mut nodes = BTreeMap::new();
        let root_id = parse_element(
            root,
            None,
            0,
            &explicit_ids,
            &mut used,
            &mut nodes,
            &BTreeMap::new(),
            false,
        )?;

        SceneGraph::from_nodes(root_id, nodes.values().cloned()).map_err(|error| match error {
            Error::InvalidGraph(message) => Error::Parse(message),
            other => other,
        })
    }

    fn serialize(&self, graph: &SceneGraph) -> Result<Vec<u8>> {
        graph.validate()?;
        if graph.root_node().kind != "svg" {
            return Err(Error::Serialize(format!(
                "SVG adapter requires an <svg> root, found <{}>",
                graph.root_node().kind
            )));
        }
        let has_xlink_attribute = graph.nodes.values().any(|node| {
            node.props
                .keys()
                .any(|key| key.starts_with("xlink:") && !key.starts_with("xmlns:"))
        });
        let declared_xlink = graph
            .nodes
            .values()
            .any(|node| node.props.contains_key("xmlns:xlink"));
        let needs_xlink = has_xlink_attribute && !declared_xlink;
        let mut output = String::new();
        write_element(graph, graph.root_node(), true, needs_xlink, &mut output)?;
        Ok(output.into_bytes())
    }

    fn preview_svg(&self, graph: &SceneGraph) -> Option<String> {
        self.serialize(graph)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
    }
}

fn collect_explicit_ids(node: roxmltree::Node<'_, '_>, ids: &mut BTreeSet<String>) -> Result<()> {
    if let Some(id) = node.attribute("id").filter(|id| !id.is_empty()) {
        if !ids.insert(id.to_owned()) {
            return Err(Error::Parse(format!("duplicate SVG id {id:?}")));
        }
    }
    for child in node.children().filter(|child| child.is_element()) {
        collect_explicit_ids(child, ids)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn parse_element(
    xml: roxmltree::Node<'_, '_>,
    parent: Option<&NodeId>,
    element_index: usize,
    explicit_ids: &BTreeSet<String>,
    used_ids: &mut BTreeSet<String>,
    nodes: &mut BTreeMap<NodeId, SceneNode>,
    inherited_namespaces: &BTreeMap<String, String>,
    inherited_preserve_space: bool,
) -> Result<NodeId> {
    let tag = xml.tag_name().name();
    let explicit_id = xml.attribute("id").filter(|id| !id.is_empty());
    let base = match (explicit_id, parent) {
        (Some(id), _) => id.to_owned(),
        (None, None) => "svg".to_owned(),
        (None, Some(parent)) => format!("{parent}/{tag}:{element_index}"),
    };
    let node_id = allocate_node_id(explicit_id, base, explicit_ids, used_ids)?;

    let mut props = BTreeMap::new();
    let mut namespace_scope = inherited_namespaces.clone();
    for namespace in xml.namespaces() {
        let prefix = namespace.name().unwrap_or_default().to_owned();
        let uri = namespace.uri().to_owned();
        if inherited_namespaces.get(&prefix) != Some(&uri) {
            // The root's default SVG namespace is emitted by the serializer.
            if !(prefix.is_empty() && parent.is_none()) {
                let key = if prefix.is_empty() {
                    "xmlns".to_owned()
                } else {
                    format!("xmlns:{prefix}")
                };
                props.insert(key, PropValue::String(uri.clone()));
            }
            namespace_scope.insert(prefix, uri);
        }
    }

    for attribute in xml.attributes() {
        const XMLNS_URI: &str = "http://www.w3.org/2000/xmlns/";
        if attribute.name() == "xmlns" || attribute.namespace() == Some(XMLNS_URI) {
            continue;
        }
        let key = match attribute.namespace() {
            Some(namespace) => match xml.lookup_prefix(namespace) {
                Some(prefix) => format!("{prefix}:{}", attribute.name()),
                None => attribute.name().to_owned(),
            },
            None => attribute.name().to_owned(),
        };
        let value = if key == "id" {
            PropValue::String(attribute.value().to_owned())
        } else {
            parse_attribute_value(&key, attribute.value())
        };
        props.insert(key, value);
    }

    let direct_text: String = xml
        .children()
        .filter(|child| child.node_type() == NodeType::Text)
        .filter_map(|child| child.text())
        .collect();
    let has_significant_text = !direct_text.trim().is_empty();
    let has_element_children = xml.children().any(|child| child.is_element());

    let mut preserve_space = inherited_preserve_space;
    if let Some(value) = props.get("xml:space").and_then(PropValue::as_str) {
        match value {
            "preserve" => preserve_space = true,
            "default" => preserve_space = false,
            _ => {}
        }
    }
    let preserve_children = preserve_space || is_text_content_tag(tag);
    let emit_text = has_significant_text || (preserve_children && !direct_text.is_empty());
    if emit_text && !has_element_children {
        props.insert(TEXT_PROP.to_owned(), PropValue::String(direct_text));
    }

    let mut children = Vec::new();
    let mut element_index = 0usize;
    for (content_index, child) in xml.children().enumerate() {
        if child.is_element() {
            let child_id = parse_element(
                child,
                Some(&node_id),
                element_index,
                explicit_ids,
                used_ids,
                nodes,
                &namespace_scope,
                preserve_children,
            )?;
            children.push(child_id);
            element_index += 1;
        } else if emit_text && has_element_children && child.node_type() == NodeType::Text {
            let Some(run) = child.text() else {
                continue;
            };
            if run.is_empty() {
                continue;
            }
            let base = format!("{node_id}/#text:{content_index}");
            let text_id = allocate_node_id(None, base, explicit_ids, used_ids)?;
            nodes.insert(
                text_id.clone(),
                SceneNode {
                    id: text_id.clone(),
                    kind: TEXT_NODE_KIND.to_owned(),
                    parent: Some(node_id.clone()),
                    children: Vec::new(),
                    props: BTreeMap::from([(
                        TEXT_PROP.to_owned(),
                        PropValue::String(run.to_owned()),
                    )]),
                    assets: Vec::new(),
                },
            );
            children.push(text_id);
        }
    }

    nodes.insert(
        node_id.clone(),
        SceneNode {
            id: node_id.clone(),
            kind: tag.to_owned(),
            parent: parent.cloned(),
            children,
            props,
            assets: Vec::new(),
        },
    );
    Ok(node_id)
}

fn is_text_content_tag(tag: &str) -> bool {
    matches!(tag, "text" | "tspan" | "textPath" | "title" | "desc")
}

fn allocate_node_id(
    explicit_id: Option<&str>,
    base: String,
    explicit_ids: &BTreeSet<String>,
    used_ids: &mut BTreeSet<String>,
) -> Result<NodeId> {
    let candidate = if explicit_id.is_some() {
        base
    } else {
        let mut candidate = base.clone();
        let mut suffix = 1;
        while used_ids.contains(&candidate) || explicit_ids.contains(&candidate) {
            candidate = format!("{base}~{suffix}");
            suffix += 1;
        }
        candidate
    };
    if !used_ids.insert(candidate.clone()) {
        return Err(Error::Parse(format!("duplicate SVG node ID {candidate:?}")));
    }
    Ok(NodeId::from(candidate))
}

fn parse_attribute_value(key: &str, value: &str) -> PropValue {
    if is_color_attribute(key) && is_color(value) {
        return PropValue::Color(value.to_owned());
    }
    if let Ok(number) = value.parse::<f64>() {
        if number.is_finite() {
            return PropValue::Number(number);
        }
    }
    PropValue::String(value.to_owned())
}

fn is_color_attribute(key: &str) -> bool {
    matches!(
        key.rsplit(':').next().unwrap_or(key),
        "fill"
            | "stroke"
            | "stop-color"
            | "flood-color"
            | "lighting-color"
            | "color"
            | "solid-color"
            | "text-decoration-color"
    )
}

fn is_color(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    if lower.starts_with('#')
        || lower.starts_with("rgb(")
        || lower.starts_with("rgba(")
        || lower.starts_with("hsl(")
        || lower.starts_with("hsla(")
        || lower.starts_with("hwb(")
        || lower.starts_with("lab(")
        || lower.starts_with("lch(")
        || lower.starts_with("oklab(")
        || lower.starts_with("oklch(")
        || lower.starts_with("color(")
        || lower == "transparent"
    {
        return true;
    }
    if lower.is_empty()
        || !lower
            .chars()
            .all(|character| character.is_ascii_alphabetic())
    {
        return false;
    }
    !matches!(
        lower.as_str(),
        "none"
            | "currentcolor"
            | "inherit"
            | "initial"
            | "unset"
            | "context-fill"
            | "context-stroke"
    )
}

fn write_element(
    graph: &SceneGraph,
    node: &SceneNode,
    is_root: bool,
    needs_xlink: bool,
    output: &mut String,
) -> Result<()> {
    if node.kind == TEXT_NODE_KIND {
        if let Some(text) = node.props.get(TEXT_PROP).and_then(PropValue::as_str) {
            escape_text(text, output);
        }
        return Ok(());
    }
    if !is_xml_name(&node.kind) {
        return Err(Error::Serialize(format!(
            "invalid SVG element name {:?}",
            node.kind
        )));
    }

    output.push('<');
    output.push_str(&node.kind);

    let mut attributes = BTreeMap::new();
    for (key, value) in &node.props {
        if key == TEXT_PROP || (is_root && key == "xmlns") {
            continue;
        }
        if !is_xml_name(key) {
            return Err(Error::Serialize(format!(
                "invalid SVG attribute name {key:?}"
            )));
        }
        attributes.insert(key.as_str(), prop_to_attribute(value)?);
    }

    if is_root {
        output.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
        if needs_xlink {
            output.push_str(" xmlns:xlink=\"http://www.w3.org/1999/xlink\"");
        }
    }

    for (key, value) in attributes {
        output.push(' ');
        output.push_str(key);
        output.push_str("=\"");
        escape_attribute(&value, output);
        output.push('"');
    }

    let text = node.props.get(TEXT_PROP).and_then(PropValue::as_str);
    if node.children.is_empty() && text.is_none() {
        output.push_str("/>");
        return Ok(());
    }
    output.push('>');

    if let Some(text) = text {
        escape_text(text, output);
    }
    for child_id in &node.children {
        let child = graph.nodes.get(child_id).ok_or_else(|| {
            Error::Serialize(format!(
                "node {:?} references missing child {child_id:?}",
                node.id
            ))
        })?;
        write_element(graph, child, false, false, output)?;
    }

    output.push_str("</");
    output.push_str(&node.kind);
    output.push('>');
    Ok(())
}

fn prop_to_attribute(value: &PropValue) -> Result<String> {
    match value {
        PropValue::Null => Ok(String::new()),
        PropValue::Bool(value) => Ok(value.to_string()),
        PropValue::Number(value) if value.is_finite() => Ok(format_number(*value)),
        PropValue::Number(_) => Err(Error::Serialize(
            "SVG attributes cannot contain non-finite numbers".to_owned(),
        )),
        PropValue::String(value) | PropValue::Color(value) => Ok(value.clone()),
        PropValue::List(_) | PropValue::Map(_) => Err(Error::Serialize(
            "SVG attributes must be scalar property values".to_owned(),
        )),
    }
}

fn format_number(value: f64) -> String {
    if value == 0.0 {
        "0".to_owned()
    } else if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

fn is_xml_name(value: &str) -> bool {
    let mut characters = value.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == ':') {
        return false;
    }
    characters.all(|character| {
        character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.' | ':')
    })
}

fn escape_attribute(value: &str, output: &mut String) {
    for character in value.chars() {
        match character {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&apos;"),
            _ => output.push(character),
        }
    }
}

fn escape_text(value: &str, output: &mut String) {
    for character in value.chars() {
        match character {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            _ => output.push(character),
        }
    }
}

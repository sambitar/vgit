use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};
use vgit_core::{Error, NodeId, PropValue, Result, SceneAdapter, SceneGraph, SceneNode};

/// Reserved property containing a scalar JSON value.
pub const VALUE_PROP: &str = "$value";

/// Stable node ID of the JSON document root.
pub const JSON_ROOT_ID: &str = "$";

/// JSON / W3C Design Tokens adapter.
///
/// Every object key path becomes a stable [`NodeId`] using JSON Pointer escaping
/// (`~0` for `~`, `~1` for `/`). Objects and arrays become structural nodes;
/// scalar leaves become nodes carrying a `$value` property. Independent token
/// edits therefore merge by node identity rather than by file line.
#[derive(Clone, Copy, Debug, Default)]
pub struct JsonTokensAdapter;

impl JsonTokensAdapter {
    pub fn new() -> Self {
        Self
    }
}

impl SceneAdapter for JsonTokensAdapter {
    fn format_id(&self) -> &'static str {
        "json-tokens"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["json", "tokens"]
    }

    fn parse(&self, bytes: &[u8]) -> Result<SceneGraph> {
        let value: Value = serde_json::from_slice(bytes)
            .map_err(|error| Error::Parse(format!("invalid JSON: {error}")))?;
        let root_id = NodeId::from(JSON_ROOT_ID);
        let mut nodes = BTreeMap::new();
        build_node(&value, root_id.clone(), None, &mut nodes)?;
        SceneGraph::from_nodes(root_id, nodes.values().cloned()).map_err(|error| match error {
            Error::InvalidGraph(message) => Error::Parse(message),
            other => other,
        })
    }

    fn serialize(&self, graph: &SceneGraph) -> Result<Vec<u8>> {
        graph.validate()?;
        let value = node_to_json(graph, graph.root_node())?;
        serde_json::to_vec_pretty(&value)
            .map_err(|error| Error::Serialize(format!("could not serialize JSON: {error}")))
    }

    fn preview_svg(&self, _graph: &SceneGraph) -> Option<String> {
        None
    }
}

fn build_node(
    value: &Value,
    id: NodeId,
    parent: Option<&NodeId>,
    nodes: &mut BTreeMap<NodeId, SceneNode>,
) -> Result<NodeId> {
    let mut props = BTreeMap::new();
    let kind = match value {
        Value::Null => {
            props.insert(VALUE_PROP.to_owned(), PropValue::Null);
            "null"
        }
        Value::Bool(value) => {
            props.insert(VALUE_PROP.to_owned(), PropValue::Bool(*value));
            "boolean"
        }
        Value::Number(value) => {
            let number = value.as_f64().ok_or_else(|| {
                Error::Parse(format!("JSON number {value} cannot be represented"))
            })?;
            if !number.is_finite() {
                return Err(Error::Parse(format!(
                    "JSON number {value} is not a finite f64"
                )));
            }
            props.insert(VALUE_PROP.to_owned(), PropValue::Number(number));
            "number"
        }
        Value::String(value) => {
            props.insert(VALUE_PROP.to_owned(), PropValue::String(value.clone()));
            "string"
        }
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };

    let mut children = Vec::new();
    match value {
        Value::Array(values) => {
            for (index, child) in values.iter().enumerate() {
                let child_id = NodeId::from(format!("{id}/{index}"));
                let child_id = build_node(child, child_id, Some(&id), nodes)?;
                children.push(child_id);
            }
        }
        Value::Object(object) => {
            let mut entries: Vec<_> = object.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            for (key, child) in entries {
                let child_id = NodeId::from(format!("{id}/{}", escape_pointer_token(key)));
                let child_id = build_node(child, child_id, Some(&id), nodes)?;
                children.push(child_id);
            }
        }
        _ => {}
    }

    nodes.insert(
        id.clone(),
        SceneNode {
            id: id.clone(),
            kind: kind.to_owned(),
            parent: parent.cloned(),
            children,
            props,
            assets: Vec::new(),
        },
    );
    Ok(id)
}

fn node_to_json(graph: &SceneGraph, node: &SceneNode) -> Result<Value> {
    match node.kind.as_str() {
        "null" => {
            expect_scalar_prop(node, |value| matches!(value, PropValue::Null), "null")?;
            Ok(Value::Null)
        }
        "boolean" => {
            let value =
                expect_scalar_prop(node, |value| matches!(value, PropValue::Bool(_)), "boolean")?;
            Ok(Value::Bool(value.as_bool().expect("checked above")))
        }
        "number" => {
            let value = expect_scalar_prop(
                node,
                |value| matches!(value, PropValue::Number(_)),
                "number",
            )?;
            let Some(raw) = value.as_f64() else {
                return Err(Error::Serialize(format!(
                    "node {:?} contains a non-numeric value",
                    node.id
                )));
            };
            // Keep integral values as JSON integers so the common token case
            // (`1`, not `1.0`) survives a semantic round trip.
            let number = if raw.fract() == 0.0 && raw.abs() <= 9_007_199_254_740_992.0 {
                serde_json::Number::from(raw as i64)
            } else {
                serde_json::Number::from_f64(raw).ok_or_else(|| {
                    Error::Serialize(format!(
                        "node {:?} contains a number that JSON cannot represent",
                        node.id
                    ))
                })?
            };
            Ok(Value::Number(number))
        }
        "string" => {
            let value = match node.props.get(VALUE_PROP) {
                Some(PropValue::String(value)) | Some(PropValue::Color(value)) => value,
                _ => {
                    return Err(Error::Serialize(format!(
                        "string node {:?} requires a string `{VALUE_PROP}` property",
                        node.id
                    )));
                }
            };
            Ok(Value::String(value.clone()))
        }
        "array" => {
            ensure_container_props_empty(node)?;
            let mut values = Vec::with_capacity(node.children.len());
            for child_id in &node.children {
                let child = graph.nodes.get(child_id).ok_or_else(|| {
                    Error::Serialize(format!(
                        "node {:?} references missing child {child_id:?}",
                        node.id
                    ))
                })?;
                values.push(node_to_json(graph, child)?);
            }
            Ok(Value::Array(values))
        }
        "object" => {
            ensure_container_props_empty(node)?;
            let mut object = Map::new();
            let mut seen = BTreeSet::new();
            for child_id in &node.children {
                let child = graph.nodes.get(child_id).ok_or_else(|| {
                    Error::Serialize(format!(
                        "node {:?} references missing child {child_id:?}",
                        node.id
                    ))
                })?;
                let key = object_child_key(&node.id, child_id)?;
                if !seen.insert(key.clone()) {
                    return Err(Error::Serialize(format!(
                        "object node {:?} has duplicate key {key:?}",
                        node.id
                    )));
                }
                object.insert(key, node_to_json(graph, child)?);
            }
            Ok(Value::Object(object))
        }
        other => Err(Error::Serialize(format!(
            "unsupported JSON node kind {other:?} on node {:?}",
            node.id
        ))),
    }
}

fn expect_scalar_prop<'a>(
    node: &'a SceneNode,
    predicate: impl Fn(&PropValue) -> bool,
    kind: &str,
) -> Result<&'a PropValue> {
    let value = node.props.get(VALUE_PROP).ok_or_else(|| {
        Error::Serialize(format!(
            "{kind} node {:?} is missing its `{VALUE_PROP}` property",
            node.id
        ))
    })?;
    if !predicate(value) {
        return Err(Error::Serialize(format!(
            "{kind} node {:?} has a `{VALUE_PROP}` property of the wrong type",
            node.id
        )));
    }
    Ok(value)
}

fn ensure_container_props_empty(node: &SceneNode) -> Result<()> {
    if !node.props.is_empty() {
        return Err(Error::Serialize(format!(
            "container node {:?} cannot have direct properties",
            node.id
        )));
    }
    Ok(())
}

fn object_child_key(parent: &NodeId, child: &NodeId) -> Result<String> {
    let prefix = format!("{}/", parent.as_str());
    let rest = child.as_str().strip_prefix(&prefix).ok_or_else(|| {
        Error::Serialize(format!(
            "object child {child:?} is not a key path below {parent:?}"
        ))
    })?;
    if rest.is_empty() || rest.contains('/') {
        return Err(Error::Serialize(format!(
            "object child {child:?} is not a direct key path below {parent:?}"
        )));
    }
    decode_pointer_token(rest)
}

fn escape_pointer_token(value: &str) -> String {
    value.replace('~', "~0").replace('/', "~1")
}

fn decode_pointer_token(value: &str) -> Result<String> {
    let mut output = String::with_capacity(value.len());
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        if character != '~' {
            output.push(character);
            continue;
        }
        match characters.next() {
            Some('0') => output.push('~'),
            Some('1') => output.push('/'),
            _ => {
                return Err(Error::Serialize(format!(
                    "invalid JSON Pointer escape in node ID component {value:?}"
                )));
            }
        }
    }
    Ok(output)
}

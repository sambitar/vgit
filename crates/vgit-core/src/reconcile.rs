use std::collections::{BTreeMap, BTreeSet};

use crate::error::{Error, Result};
use crate::graph::{SceneGraph, SceneNode};
use crate::ids::NodeId;
use crate::value::PropValue;

/// Properties that describe geometry/structure rather than appearance.
///
/// Fingerprints intentionally ignore colors, opacity, classes, style, text, and
/// other presentation data so a recolor does not change identity.
const STABLE_KEYS: &[&str] = &[
    "d",
    "points",
    "x",
    "y",
    "x1",
    "y1",
    "x2",
    "y2",
    "cx",
    "cy",
    "r",
    "rx",
    "ry",
    "width",
    "height",
    "viewBox",
    "transform",
    "gradientTransform",
    "patternTransform",
    "pathLength",
    "offset",
    "key",
    "href",
    "xlink:href",
    "preserveAspectRatio",
    "gradientUnits",
    "patternUnits",
    "spreadMethod",
    "refX",
    "refY",
    "markerWidth",
    "markerHeight",
    "orient",
];

/// Reconciles target node IDs against base IDs for SVG elements that have no
/// explicit `id` attribute.
///
/// SVG adapters assign deterministic structural IDs such as
/// `svg/g:0/rect:0`. Those IDs shift when a sibling is inserted. This function
/// matches unmatched, ID-less nodes using tag, stable geometry/path attributes,
/// and ancestor context, with sibling context as a tie-breaker, then rewrites
/// the target graph so existing nodes keep their base IDs.
///
/// Newly inserted nodes get collision-free derived IDs.
pub fn reconcile_ids(base: &SceneGraph, target: &mut SceneGraph) -> Result<()> {
    if base.root_node().kind != "svg" || target.root_node().kind != "svg" {
        return Ok(());
    }
    if base.root != target.root {
        return Err(Error::InvalidGraph(
            "cannot reconcile graphs with different roots".to_owned(),
        ));
    }
    target.validate()?;

    let target_explicit: BTreeSet<NodeId> = target
        .nodes
        .values()
        .filter(|node| is_explicit(node))
        .map(|node| node.id.clone())
        .collect();
    let base_explicit: BTreeSet<NodeId> = base
        .nodes
        .values()
        .filter(|node| is_explicit(node))
        .map(|node| node.id.clone())
        .collect();

    let mut matches: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    // Explicit ids are stable identities.
    for id in &target_explicit {
        if base.nodes.contains_key(id) {
            matches.insert(id.clone(), id.clone());
        }
    }
    // The SVG root is a stable identity even when it has no id attribute.
    matches
        .entry(target.root.clone())
        .or_insert_with(|| base.root.clone());

    let assigned_base: BTreeSet<NodeId> = matches.values().cloned().collect();
    let mut base_candidates: BTreeMap<String, Vec<NodeId>> = BTreeMap::new();
    for node in base.nodes.values() {
        if base_explicit.contains(&node.id) || assigned_base.contains(&node.id) {
            continue;
        }
        base_candidates
            .entry(fingerprint(base, node))
            .or_default()
            .push(node.id.clone());
    }
    let mut target_candidates: BTreeMap<String, Vec<NodeId>> = BTreeMap::new();
    for node in target.nodes.values() {
        if target_explicit.contains(&node.id) || matches.contains_key(&node.id) {
            continue;
        }
        target_candidates
            .entry(fingerprint(target, node))
            .or_default()
            .push(node.id.clone());
    }

    for (fp, target_ids) in target_candidates {
        let Some(mut base_ids) = base_candidates.remove(&fp) else {
            continue;
        };
        base_ids.sort();
        let mut targets = target_ids;
        targets.sort();

        if targets.len() == 1 && base_ids.len() == 1 {
            matches.insert(targets[0].clone(), base_ids[0].clone());
            continue;
        }

        // A differing cardinality means an identical-looking sibling was
        // inserted or deleted. Context alone cannot prove which positional node
        // is which, so keep these nodes unmatched and let them surface as
        // additions/removals instead of silently swapping identity.
        if targets.len() != base_ids.len() {
            continue;
        }

        for target_id in targets {
            if base_ids.is_empty() {
                break;
            }
            let target_neighbours = neighbour_context(target, &target_id);
            let scores: Vec<usize> = base_ids
                .iter()
                .map(|base_id| neighbour_score(&target_neighbours, base, base_id))
                .collect();
            let best_score = *scores.iter().max().unwrap_or(&0);
            if best_score == 0 {
                // No distinguishing neighbour context: ambiguous.
                continue;
            }
            let best_count = scores.iter().filter(|score| **score == best_score).count();
            if best_count != 1 {
                // Ambiguous tie: require unique context.
                continue;
            }
            let best_index = scores
                .iter()
                .position(|score| *score == best_score)
                .expect("best score exists");
            let base_id = base_ids.remove(best_index);
            matches.insert(target_id, base_id);
        }
    }

    let mut fresh_fingerprints: BTreeMap<NodeId, String> = BTreeMap::new();
    for node in target.nodes.values() {
        if !target_explicit.contains(&node.id) {
            fresh_fingerprints.insert(node.id.clone(), fingerprint(target, node));
        }
    }

    let mut used: BTreeSet<NodeId> = BTreeSet::new();
    let mut final_ids: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    final_ids.insert(target.root.clone(), base.root.clone());
    used.insert(base.root.clone());
    for id in &target_explicit {
        if id == &target.root {
            continue;
        }
        final_ids.insert(id.clone(), id.clone());
        used.insert(id.clone());
    }

    let mut generated_targets: Vec<NodeId> = target
        .nodes
        .keys()
        .filter(|id| !target_explicit.contains(*id) && **id != target.root)
        .cloned()
        .collect();
    generated_targets.sort();
    for target_id in generated_targets {
        if let Some(base_id) = matches.get(&target_id) {
            if !used.contains(base_id) {
                used.insert(base_id.clone());
                final_ids.insert(target_id, base_id.clone());
                continue;
            }
        }

        let mut candidate = target_id.clone();
        if base.nodes.contains_key(&candidate) || used.contains(&candidate) {
            let suffix = fresh_fingerprints
                .get(&target_id)
                .map(|fingerprint| short_fingerprint(fingerprint))
                .unwrap_or_else(|| "new".to_owned());
            candidate = NodeId::from(format!("{}~{}", target_id, suffix));
            let mut counter = 2;
            while base.nodes.contains_key(&candidate) || used.contains(&candidate) {
                candidate = NodeId::from(format!("{}~{}~{}", target_id, suffix, counter));
                counter += 1;
            }
        }
        used.insert(candidate.clone());
        final_ids.insert(target_id, candidate);
    }

    if final_ids
        .iter()
        .all(|(old, new)| old == new || !target.nodes.contains_key(new))
    {
        // No renames are necessary. Avoid rebuilding and potentially reordering
        // unrelated data while still validating the graph above.
        let changed = final_ids.iter().any(|(old, new)| old != new);
        if !changed {
            return Ok(());
        }
    }

    let mut rebuilt = BTreeMap::new();
    for (old_id, node) in &target.nodes {
        let new_id = final_ids.get(old_id).cloned().ok_or_else(|| {
            Error::InvalidGraph(format!("missing reconciliation id for {old_id:?}"))
        })?;
        let mut node = node.clone();
        node.id = new_id.clone();
        node.parent = node.parent.as_ref().map(|parent| {
            final_ids
                .get(parent)
                .cloned()
                .unwrap_or_else(|| parent.clone())
        });
        node.children = node
            .children
            .iter()
            .map(|child| {
                final_ids
                    .get(child)
                    .cloned()
                    .unwrap_or_else(|| child.clone())
            })
            .collect();
        if rebuilt.insert(new_id.clone(), node).is_some() {
            return Err(Error::InvalidGraph(format!(
                "reconciliation produced duplicate node id {new_id:?}"
            )));
        }
    }
    target.root = final_ids
        .get(&target.root)
        .cloned()
        .unwrap_or_else(|| base.root.clone());
    target.nodes = rebuilt;
    target.validate()
}

fn is_explicit(node: &SceneNode) -> bool {
    node.props
        .get("id")
        .and_then(PropValue::as_str)
        .is_some_and(|id| id == node.id.as_str())
}

fn fingerprint(graph: &SceneGraph, node: &SceneNode) -> String {
    let mut output = String::new();
    output.push_str(&node.kind);
    output.push('|');
    output.push_str(&format!("{:?}", stable_props(node)));
    output.push('|');
    let mut parent = node.parent.as_ref();
    while let Some(parent_id) = parent {
        let Some(parent_node) = graph.nodes.get(parent_id) else {
            break;
        };
        output.push_str(&parent_node.kind);
        output.push(':');
        output.push_str(&format!("{:?}", stable_props(parent_node)));
        output.push('/');
        parent = parent_node.parent.as_ref();
    }
    output
}

fn stable_props(node: &SceneNode) -> Vec<(&str, String)> {
    let mut values = Vec::new();
    for key in STABLE_KEYS {
        if let Some(value) = node.props.get(*key) {
            values.push((*key, format!("{value:?}")));
        }
    }
    values
}

fn neighbour_context(graph: &SceneGraph, id: &NodeId) -> (Option<String>, Option<String>) {
    let Some(node) = graph.nodes.get(id) else {
        return (None, None);
    };
    let Some(parent) = node
        .parent
        .as_ref()
        .and_then(|parent| graph.nodes.get(parent))
    else {
        return (None, None);
    };
    let Some(index) = parent.children.iter().position(|child| child == id) else {
        return (None, None);
    };
    let previous = index
        .checked_sub(1)
        .and_then(|index| parent.children.get(index))
        .and_then(|id| graph.nodes.get(id))
        .map(neighbour_signature);
    let next = parent
        .children
        .get(index + 1)
        .and_then(|id| graph.nodes.get(id))
        .map(neighbour_signature);
    (previous, next)
}

fn neighbour_signature(node: &SceneNode) -> String {
    format!("{}:{:?}", node.kind, stable_props(node))
}

fn neighbour_score(
    target_neighbours: &(Option<String>, Option<String>),
    base_graph: &SceneGraph,
    base_id: &NodeId,
) -> usize {
    let base_neighbours = neighbour_context(base_graph, base_id);
    let mut score = 0;
    if target_neighbours.0.is_some() && target_neighbours.0 == base_neighbours.0 {
        score += 4;
    }
    if target_neighbours.1.is_some() && target_neighbours.1 == base_neighbours.1 {
        score += 2;
    }
    score
}

fn short_fingerprint(fingerprint: &str) -> String {
    let hash = blake3::hash(fingerprint.as_bytes());
    hash.to_hex()[..8].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::SceneNode;

    fn graph(rect_x: &str, include_extra: bool, existing_fill: &str) -> SceneGraph {
        let mut graph = SceneGraph::new("svg", "svg");
        graph.root_node();
        graph
            .add_child(&NodeId::from("svg"), SceneNode::new("layer", "g"))
            .unwrap();
        if include_extra {
            graph
                .add_child(&NodeId::from("layer"), SceneNode::new("extra", "rect"))
                .unwrap();
            graph
                .set_prop(&NodeId::from("extra"), "x", PropValue::string("0"))
                .unwrap();
        }
        graph
            .add_child(&NodeId::from("layer"), SceneNode::new("existing", "rect"))
            .unwrap();
        graph
            .set_prop(&NodeId::from("existing"), "x", PropValue::string(rect_x))
            .unwrap();
        graph
            .set_prop(
                &NodeId::from("existing"),
                "fill",
                PropValue::color(existing_fill),
            )
            .unwrap();
        graph
    }

    #[test]
    fn matches_shifted_structural_ids_by_geometry() {
        let mut base = graph("10", false, "#000000");
        base.nodes.get_mut(&NodeId::from("existing")).unwrap().id =
            NodeId::from("svg/layer:0/rect:0");
        // Rebuild consistency after the manual structural-id simulation.
        base.nodes.get_mut(&NodeId::from("layer")).unwrap().children =
            vec![NodeId::from("svg/layer:0/rect:0")];
        let old_id = NodeId::from("svg/layer:0/rect:0");
        let mut old = base.nodes.remove(&NodeId::from("existing")).unwrap();
        old.id = old_id.clone();
        base.nodes.insert(old_id.clone(), old);

        let mut target = graph("10", true, "#000000");
        target.nodes.get_mut(&NodeId::from("existing")).unwrap().id =
            NodeId::from("svg/layer:0/rect:1");
        let target_old = NodeId::from("svg/layer:0/rect:1");
        let mut moved = target.nodes.remove(&NodeId::from("existing")).unwrap();
        moved.id = target_old.clone();
        target.nodes.insert(target_old, moved);
        target.nodes.get_mut(&NodeId::from("extra")).unwrap().id =
            NodeId::from("svg/layer:0/rect:0");
        let extra_old = NodeId::from("svg/layer:0/rect:0");
        let mut extra = target.nodes.remove(&NodeId::from("extra")).unwrap();
        extra.id = extra_old.clone();
        target.nodes.insert(extra_old, extra);
        target
            .nodes
            .get_mut(&NodeId::from("layer"))
            .unwrap()
            .children = vec![
            NodeId::from("svg/layer:0/rect:0"),
            NodeId::from("svg/layer:0/rect:1"),
        ];

        reconcile_ids(&base, &mut target).unwrap();
        assert!(
            target
                .nodes
                .get(&old_id)
                .is_some_and(|node| node.props["x"] == PropValue::string("10"))
        );
    }
}

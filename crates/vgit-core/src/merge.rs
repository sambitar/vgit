use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::graph::{SceneGraph, SceneNode};
use crate::ids::{BlobHash, NodeId};
use crate::value::PropValue;

/// A first-class, non-blocking merge conflict.
///
/// The merged graph is always valid and, for every conflict, contains the
/// "ours" value as its provisional choice. `field` is one of:
///
/// - `"prop:<key>"` for a node property
/// - `"presence"` when one side deleted a subtree that the other changed
/// - `"kind"`, `"parent"`, `"children"`, or `"assets"` for structural fields
///
/// Values are encoded as [`PropValue`] so conflict records serialize cleanly:
/// node IDs and kinds as strings, child lists and asset hashes as lists, and
/// presence as a boolean.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Conflict {
    pub node_id: NodeId,
    pub field: String,
    pub base: Option<PropValue>,
    pub ours: Option<PropValue>,
    pub theirs: Option<PropValue>,
}

impl Conflict {
    pub fn is_for(&self, node_id: &NodeId, field: &str) -> bool {
        &self.node_id == node_id && self.field == field
    }
}

/// How a caller chooses to settle a conflict.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionChoice {
    Ours,
    Theirs,
    Value(PropValue),
}

/// Result of a three-way semantic merge.
///
/// The graph is valid even when `conflicts` is non-empty. Conflicts never leak
/// textual markers into the graph.
#[derive(Clone, Debug)]
pub struct MergeResult {
    pub graph: SceneGraph,
    pub conflicts: Vec<Conflict>,
    ours: SceneGraph,
    theirs: SceneGraph,
}

impl MergeResult {
    pub fn has_conflicts(&self) -> bool {
        !self.conflicts.is_empty()
    }

    pub fn into_graph(self) -> SceneGraph {
        self.graph
    }

    /// Applies a resolution, removes the conflict from the list, and revalidates
    /// the graph. On error the graph and conflict list are left unchanged.
    pub fn resolve_conflict(&mut self, index: usize, choice: ResolutionChoice) -> Result<Conflict> {
        let conflict = self.conflicts.get(index).cloned().ok_or_else(|| {
            Error::InvalidResolution(format!("conflict index {index} is out of range"))
        })?;
        let chosen = match &choice {
            ResolutionChoice::Ours => conflict.ours.clone(),
            ResolutionChoice::Theirs => conflict.theirs.clone(),
            ResolutionChoice::Value(value) => Some(value.clone()),
        };

        let mut graph = self.graph.clone();
        if let Some(key) = conflict.field.strip_prefix("prop:") {
            let node = graph.nodes.get_mut(&conflict.node_id).ok_or_else(|| {
                Error::InvalidResolution(format!(
                    "cannot resolve property conflict: node {:?} is not in the merged graph",
                    conflict.node_id
                ))
            })?;
            match chosen {
                Some(value) => {
                    value.validate()?;
                    node.props.insert(key.to_owned(), value);
                }
                None => {
                    node.props.remove(key);
                }
            }
        } else {
            match conflict.field.as_str() {
                "kind" => {
                    let kind = string_value(&chosen, "kind")?;
                    if kind.trim().is_empty() {
                        return Err(Error::InvalidResolution(
                            "node kind cannot be empty".to_owned(),
                        ));
                    }
                    graph
                        .nodes
                        .get_mut(&conflict.node_id)
                        .ok_or_else(|| missing_resolution_node(&conflict))?
                        .kind = kind;
                }
                "assets" => {
                    let assets = hash_list(&chosen)?;
                    graph
                        .nodes
                        .get_mut(&conflict.node_id)
                        .ok_or_else(|| missing_resolution_node(&conflict))?
                        .assets = assets;
                }
                "parent" => {
                    let parent = optional_node_id(&chosen)?;
                    let parent = parent.ok_or_else(|| {
                        Error::InvalidResolution("a non-root node must have a parent".to_owned())
                    })?;
                    if conflict.node_id == graph.root {
                        return Err(Error::InvalidResolution(
                            "the root node cannot be reparented".to_owned(),
                        ));
                    }
                    if parent == conflict.node_id || graph.is_ancestor(&conflict.node_id, &parent) {
                        return Err(Error::InvalidResolution(format!(
                            "reparenting {:?} under {parent:?} would create a cycle",
                            conflict.node_id
                        )));
                    }
                    if !graph.nodes.contains_key(&parent) {
                        return Err(Error::InvalidResolution(format!(
                            "new parent {parent:?} is not in the merged graph"
                        )));
                    }
                    let old_parent = graph
                        .nodes
                        .get(&conflict.node_id)
                        .and_then(|node| node.parent.clone());
                    if old_parent.as_ref() != Some(&parent) {
                        if let Some(old_parent) = old_parent {
                            if let Some(old) = graph.nodes.get_mut(&old_parent) {
                                old.children.retain(|child| child != &conflict.node_id);
                            }
                        }
                        graph
                            .nodes
                            .get_mut(&parent)
                            .expect("parent existence checked")
                            .children
                            .push(conflict.node_id.clone());
                        graph
                            .nodes
                            .get_mut(&conflict.node_id)
                            .expect("node existence checked")
                            .parent = Some(parent);
                    }
                }
                "children" => {
                    let mut order = node_id_list(&chosen)?;
                    let parent = graph
                        .nodes
                        .get(&conflict.node_id)
                        .ok_or_else(|| missing_resolution_node(&conflict))?;
                    let mut existing = parent.children.clone();
                    let mut seen = BTreeSet::new();
                    for child in &order {
                        if !existing.contains(child) {
                            return Err(Error::InvalidResolution(format!(
                                "child {child:?} is not currently attached to {:?}",
                                conflict.node_id
                            )));
                        }
                        if !seen.insert(child.clone()) {
                            return Err(Error::InvalidResolution(format!(
                                "child order contains {child:?} more than once"
                            )));
                        }
                    }
                    order.extend(existing.drain(..).filter(|child| !seen.contains(child)));
                    graph
                        .nodes
                        .get_mut(&conflict.node_id)
                        .expect("parent existence checked")
                        .children = order;
                }
                "presence" => {
                    let present = bool_value(&chosen, "presence")?;
                    if conflict.node_id == graph.root && !present {
                        return Err(Error::InvalidResolution(
                            "the root node cannot be removed".to_owned(),
                        ));
                    }
                    if present {
                        if !graph.nodes.contains_key(&conflict.node_id) {
                            let source = match &choice {
                                ResolutionChoice::Ours => &self.ours,
                                ResolutionChoice::Theirs => &self.theirs,
                                ResolutionChoice::Value(_) => {
                                    if self.ours.nodes.contains_key(&conflict.node_id) {
                                        &self.ours
                                    } else {
                                        &self.theirs
                                    }
                                }
                            };
                            restore_subtree(&mut graph, source, &conflict.node_id)?;
                        }
                    } else if graph.nodes.contains_key(&conflict.node_id) {
                        graph.remove_subtree(&conflict.node_id)?;
                    }
                }
                other => {
                    return Err(Error::InvalidResolution(format!(
                        "unknown conflict field {other:?}"
                    )));
                }
            }
        }

        graph.validate()?;
        self.graph = graph;
        self.conflicts.remove(index);
        Ok(conflict)
    }
}

/// Three-way semantic merge parameterized by stable node and property identity.
///
/// Disjoint node edits and edits to different properties of the same node merge
/// automatically. Conflicting values keep the "ours" value in the returned
/// graph and are recorded as [`Conflict`]s.
pub fn merge(base: &SceneGraph, ours: &SceneGraph, theirs: &SceneGraph) -> Result<MergeResult> {
    base.validate()
        .map_err(|error| Error::InvalidGraph(format!("base: {error}")))?;
    ours.validate()
        .map_err(|error| Error::InvalidGraph(format!("ours: {error}")))?;
    theirs
        .validate()
        .map_err(|error| Error::InvalidGraph(format!("theirs: {error}")))?;

    if base.root != ours.root || base.root != theirs.root {
        return Err(Error::InvalidGraph(
            "all three graphs must share the same root node ID".to_owned(),
        ));
    }

    let mut reconciled_ours = ours.clone();
    let mut reconciled_theirs = theirs.clone();
    crate::reconcile::reconcile_ids(base, &mut reconciled_ours)?;
    crate::reconcile::reconcile_ids(base, &mut reconciled_theirs)?;
    let ours = &reconciled_ours;
    let theirs = &reconciled_theirs;

    let mut conflicts = Vec::new();
    let masked = deletion_mask(base, ours, theirs, &mut conflicts);

    let root_id = ours.root.clone();
    let candidates: BTreeSet<NodeId> = ours
        .nodes
        .keys()
        .chain(theirs.nodes.keys())
        .filter(|id| !masked.contains(*id))
        .cloned()
        .collect();

    if !candidates.contains(&root_id) {
        return Err(Error::InvalidGraph(
            "merge removed the root node".to_owned(),
        ));
    }

    let mut parents: BTreeMap<NodeId, Option<NodeId>> = BTreeMap::new();
    for id in &candidates {
        if id == &root_id {
            parents.insert(id.clone(), None);
            continue;
        }

        let base_node = base.nodes.get(id);
        let ours_node = ours.nodes.get(id);
        let theirs_node = theirs.nodes.get(id);
        let (parent, conflict) = choose_parent(id, base_node, ours_node, theirs_node);
        if let Some(conflict) = conflict {
            conflicts.push(conflict);
        }
        parents.insert(id.clone(), parent);
    }
    break_parent_cycles(
        &mut parents,
        &candidates,
        &root_id,
        base,
        ours,
        theirs,
        &mut conflicts,
    );

    // Build the candidate forest, then keep only nodes reachable from the root.
    // This preserves validity when a merged set of moves creates a cycle or
    // leaves a node under a masked/deleted parent.
    let mut candidate_children: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();
    for (id, parent) in &parents {
        if let Some(parent) = parent {
            candidate_children
                .entry(parent.clone())
                .or_default()
                .push(id.clone());
        }
    }
    let mut included = BTreeSet::new();
    let mut stack = vec![root_id.clone()];
    while let Some(id) = stack.pop() {
        if !included.insert(id.clone()) {
            continue;
        }
        if let Some(children) = candidate_children.get(&id) {
            stack.extend(children.iter().rev().cloned());
        }
    }

    let members_by_parent = child_members(&included, &parents);

    let mut merged_nodes: BTreeMap<NodeId, SceneNode> = BTreeMap::new();
    for id in &included {
        let base_node = base.nodes.get(id);
        let ours_node = ours.nodes.get(id);
        let theirs_node = theirs.nodes.get(id);

        let kind = choose_kind(id, base_node, ours_node, theirs_node, &mut conflicts);
        let props = merge_props(base_node, ours_node, theirs_node, id, &mut conflicts);
        let assets = merge_assets(base_node, ours_node, theirs_node, id, &mut conflicts);

        merged_nodes.insert(
            id.clone(),
            SceneNode {
                id: id.clone(),
                kind,
                parent: parents.get(id).cloned().flatten(),
                children: Vec::new(),
                props,
                assets,
            },
        );
    }

    for parent_id in &included {
        let members = members_by_parent
            .get(parent_id)
            .cloned()
            .unwrap_or_default();
        let base_parent = base.nodes.get(parent_id);
        let ours_parent = ours.nodes.get(parent_id);
        let theirs_parent = theirs.nodes.get(parent_id);

        let base_seq = filtered_children(base_parent, &members);
        let ours_seq = filtered_children(ours_parent, &members);
        let theirs_seq = filtered_children(theirs_parent, &members);

        let (order, conflict) =
            merge_child_order(parent_id, &base_seq, &ours_seq, &theirs_seq, &members);
        if let Some(conflict) = conflict {
            conflicts.push(conflict);
        }

        merged_nodes
            .get_mut(parent_id)
            .expect("included parents have merged nodes")
            .children = order;
    }

    let graph = SceneGraph {
        root: root_id,
        nodes: merged_nodes,
    };
    graph.validate().map_err(|error| {
        Error::InvalidGraph(format!("internal merge produced an invalid graph: {error}"))
    })?;

    conflicts.sort_by(|a, b| {
        a.node_id
            .cmp(&b.node_id)
            .then_with(|| a.field.cmp(&b.field))
    });

    Ok(MergeResult {
        graph,
        conflicts,
        ours: ours.clone(),
        theirs: theirs.clone(),
    })
}

fn deletion_mask(
    base: &SceneGraph,
    ours: &SceneGraph,
    theirs: &SceneGraph,
    conflicts: &mut Vec<Conflict>,
) -> BTreeSet<NodeId> {
    let mut masked = BTreeSet::new();

    for (id, base_node) in &base.nodes {
        let in_ours = ours.nodes.contains_key(id);
        let in_theirs = theirs.nodes.contains_key(id);
        if in_ours == in_theirs {
            continue;
        }

        let deleting_side = if in_ours { theirs } else { ours };
        let is_top_deletion = match &base_node.parent {
            None => true,
            Some(parent) => deleting_side.nodes.contains_key(parent),
        };
        if !is_top_deletion {
            continue;
        }

        let keeper = if in_ours { ours } else { theirs };
        let keeper_changed = !subtrees_equal(keeper, base, id);

        if in_ours {
            // Ours kept the node and theirs deleted it.
            if keeper_changed {
                conflicts.push(Conflict {
                    node_id: id.clone(),
                    field: "presence".to_owned(),
                    base: Some(PropValue::Bool(true)),
                    ours: Some(PropValue::Bool(true)),
                    theirs: Some(PropValue::Bool(false)),
                });
            } else {
                // A clean deletion wins over an untouched subtree.
                for subtree_id in base.subtree_ids(id) {
                    if !theirs.nodes.contains_key(&subtree_id) {
                        masked.insert(subtree_id);
                    }
                }
            }
        } else {
            // Ours deleted the node and theirs kept it.
            if keeper_changed {
                conflicts.push(Conflict {
                    node_id: id.clone(),
                    field: "presence".to_owned(),
                    base: Some(PropValue::Bool(true)),
                    ours: Some(PropValue::Bool(false)),
                    theirs: Some(PropValue::Bool(true)),
                });
            }
            // "Ours" wins provisionally: the deleted subtree is absent, except
            // for descendants that ours moved outside the deleted subtree.
            for subtree_id in base.subtree_ids(id) {
                if !ours.nodes.contains_key(&subtree_id) {
                    masked.insert(subtree_id);
                }
            }
        }
    }

    masked
}

fn subtrees_equal(a: &SceneGraph, b: &SceneGraph, root: &NodeId) -> bool {
    let (Some(a_node), Some(b_node)) = (a.nodes.get(root), b.nodes.get(root)) else {
        return false;
    };
    if a_node.kind != b_node.kind
        || a_node.props != b_node.props
        || a_node.assets != b_node.assets
        || a_node.children != b_node.children
    {
        return false;
    }
    a_node
        .children
        .iter()
        .all(|child| subtrees_equal(a, b, child))
}

fn choose_parent(
    id: &NodeId,
    base: Option<&SceneNode>,
    ours: Option<&SceneNode>,
    theirs: Option<&SceneNode>,
) -> (Option<NodeId>, Option<Conflict>) {
    match (ours, theirs) {
        (Some(ours), Some(theirs)) => {
            let base_parent = base.and_then(|node| node.parent.as_ref());
            let ours_parent = ours.parent.as_ref();
            let theirs_parent = theirs.parent.as_ref();

            if ours_parent == theirs_parent {
                return (ours_parent.cloned(), None);
            }
            if base_parent == ours_parent {
                return (theirs_parent.cloned(), None);
            }
            if base_parent == theirs_parent {
                return (ours_parent.cloned(), None);
            }

            (
                ours_parent.cloned(),
                Some(Conflict {
                    node_id: id.clone(),
                    field: "parent".to_owned(),
                    base: optional_node_value(base_parent),
                    ours: optional_node_value(ours_parent),
                    theirs: optional_node_value(theirs_parent),
                }),
            )
        }
        (Some(ours), None) => (ours.parent.clone(), None),
        (None, Some(theirs)) => (theirs.parent.clone(), None),
        (None, None) => (None, None),
    }
}

fn choose_kind(
    id: &NodeId,
    base: Option<&SceneNode>,
    ours: Option<&SceneNode>,
    theirs: Option<&SceneNode>,
    conflicts: &mut Vec<Conflict>,
) -> String {
    match (ours, theirs) {
        (Some(ours), Some(theirs)) => {
            if ours.kind == theirs.kind {
                return ours.kind.clone();
            }
            let base_kind = base.map(|node| node.kind.as_str());
            if base_kind == Some(ours.kind.as_str()) {
                return theirs.kind.clone();
            }
            if base_kind == Some(theirs.kind.as_str()) {
                return ours.kind.clone();
            }
            conflicts.push(Conflict {
                node_id: id.clone(),
                field: "kind".to_owned(),
                base: base_kind.map(|value| PropValue::String(value.to_owned())),
                ours: Some(PropValue::String(ours.kind.clone())),
                theirs: Some(PropValue::String(theirs.kind.clone())),
            });
            ours.kind.clone()
        }
        (Some(ours), None) => ours.kind.clone(),
        (None, Some(theirs)) => theirs.kind.clone(),
        (None, None) => String::new(),
    }
}

fn merge_props(
    base: Option<&SceneNode>,
    ours: Option<&SceneNode>,
    theirs: Option<&SceneNode>,
    id: &NodeId,
    conflicts: &mut Vec<Conflict>,
) -> BTreeMap<String, PropValue> {
    match (ours, theirs) {
        (Some(ours), Some(theirs)) => {
            let empty = BTreeMap::new();
            let base_props = base.map(|node| &node.props).unwrap_or(&empty);
            let fields: BTreeSet<&String> = base_props
                .keys()
                .chain(ours.props.keys())
                .chain(theirs.props.keys())
                .collect();
            let mut merged = BTreeMap::new();

            for field in fields {
                let base_value = base_props.get(field);
                let ours_value = ours.props.get(field);
                let theirs_value = theirs.props.get(field);

                let chosen = if ours_value == theirs_value {
                    ours_value
                } else if base_value == ours_value {
                    theirs_value
                } else if base_value == theirs_value {
                    ours_value
                } else {
                    conflicts.push(Conflict {
                        node_id: id.clone(),
                        field: format!("prop:{field}"),
                        base: base_value.cloned(),
                        ours: ours_value.cloned(),
                        theirs: theirs_value.cloned(),
                    });
                    ours_value
                };

                if let Some(value) = chosen {
                    merged.insert(field.clone(), value.clone());
                }
            }
            merged
        }
        (Some(ours), None) => ours.props.clone(),
        (None, Some(theirs)) => theirs.props.clone(),
        (None, None) => BTreeMap::new(),
    }
}

fn merge_assets(
    base: Option<&SceneNode>,
    ours: Option<&SceneNode>,
    theirs: Option<&SceneNode>,
    id: &NodeId,
    conflicts: &mut Vec<Conflict>,
) -> Vec<BlobHash> {
    match (ours, theirs) {
        (Some(ours), Some(theirs)) => {
            if ours.assets == theirs.assets {
                return ours.assets.clone();
            }
            let empty = Vec::new();
            let base_assets = base.map(|node| &node.assets).unwrap_or(&empty);
            if base_assets == &ours.assets {
                return theirs.assets.clone();
            }
            if base_assets == &theirs.assets {
                return ours.assets.clone();
            }

            conflicts.push(Conflict {
                node_id: id.clone(),
                field: "assets".to_owned(),
                base: Some(hash_list_value(base_assets)),
                ours: Some(hash_list_value(&ours.assets)),
                theirs: Some(hash_list_value(&theirs.assets)),
            });
            ours.assets.clone()
        }
        (Some(ours), None) => ours.assets.clone(),
        (None, Some(theirs)) => theirs.assets.clone(),
        (None, None) => Vec::new(),
    }
}

fn child_members(
    included: &BTreeSet<NodeId>,
    parents: &BTreeMap<NodeId, Option<NodeId>>,
) -> BTreeMap<NodeId, BTreeSet<NodeId>> {
    let mut members: BTreeMap<NodeId, BTreeSet<NodeId>> = BTreeMap::new();
    for id in included {
        if let Some(parent) = parents.get(id).and_then(Option::as_ref) {
            if included.contains(parent) {
                members
                    .entry(parent.clone())
                    .or_default()
                    .insert(id.clone());
            }
        }
    }
    members
}

fn filtered_children(parent: Option<&SceneNode>, members: &BTreeSet<NodeId>) -> Vec<NodeId> {
    let Some(parent) = parent else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    parent
        .children
        .iter()
        .filter(|child| members.contains(*child) && seen.insert((*child).clone()))
        .cloned()
        .collect()
}

fn merge_child_order(
    parent: &NodeId,
    base: &[NodeId],
    ours: &[NodeId],
    theirs: &[NodeId],
    members: &BTreeSet<NodeId>,
) -> (Vec<NodeId>, Option<Conflict>) {
    let base_common: Vec<NodeId> = base
        .iter()
        .filter(|id| ours.contains(*id) && theirs.contains(*id))
        .cloned()
        .collect();
    let ours_common: Vec<NodeId> = ours
        .iter()
        .filter(|id| base_common.contains(*id))
        .cloned()
        .collect();
    let theirs_common: Vec<NodeId> = theirs
        .iter()
        .filter(|id| base_common.contains(*id))
        .cloned()
        .collect();

    let ours_reordered = ours_common != base_common;
    let theirs_reordered = theirs_common != base_common;
    let order_conflict = if base_common.is_empty() {
        // No side inherits a base order for these siblings (for example, both
        // sides added the same new parent). If both propose different relative
        // orders for at least two shared children, that is a real conflict.
        let shared: BTreeSet<&NodeId> = ours.iter().filter(|id| theirs.contains(id)).collect();
        if shared.len() < 2 {
            false
        } else {
            let ours_shared: Vec<&NodeId> = ours.iter().filter(|id| shared.contains(id)).collect();
            let theirs_shared: Vec<&NodeId> =
                theirs.iter().filter(|id| shared.contains(id)).collect();
            ours_shared != theirs_shared
        }
    } else {
        ours_reordered && theirs_reordered && ours_common != theirs_common
    };

    let authority = if !ours_reordered && theirs_reordered {
        theirs
    } else {
        ours
    };

    let mut order: Vec<NodeId> = authority.to_vec();
    for source in [ours, theirs] {
        insert_missing(&mut order, source, members);
    }

    for member in members {
        if !order.contains(member) {
            if let Some(index) = base.iter().position(|id| id == member) {
                let insert_at = base[..index]
                    .iter()
                    .filter(|id| order.contains(*id))
                    .count();
                order.insert(insert_at, member.clone());
            } else {
                order.push(member.clone());
            }
        }
    }

    let conflict = order_conflict.then(|| Conflict {
        node_id: parent.clone(),
        field: "children".to_owned(),
        base: Some(node_id_list_value(base)),
        ours: Some(node_id_list_value(ours)),
        theirs: Some(node_id_list_value(theirs)),
    });

    (order, conflict)
}

fn insert_missing(order: &mut Vec<NodeId>, source: &[NodeId], members: &BTreeSet<NodeId>) {
    for (source_index, id) in source.iter().enumerate() {
        if !members.contains(id) || order.contains(id) {
            continue;
        }

        // Prefer the next known sibling as an anchor. This inserts new nodes
        // after nodes already added by the order authority but before the next
        // shared sibling, which yields stable ours-then-theirs ordering for
        // simultaneous insertions at the same position.
        let before = source[source_index + 1..]
            .iter()
            .find_map(|successor| order.iter().position(|candidate| candidate == successor));
        if let Some(position) = before {
            order.insert(position, id.clone());
        } else {
            order.push(id.clone());
        }
    }
}

fn break_parent_cycles(
    parents: &mut BTreeMap<NodeId, Option<NodeId>>,
    candidates: &BTreeSet<NodeId>,
    root: &NodeId,
    base: &SceneGraph,
    ours: &SceneGraph,
    theirs: &SceneGraph,
    conflicts: &mut Vec<Conflict>,
) {
    // Each input tree is valid, but combining two independent moves can create
    // a cycle. Break it deterministically, preserve every node, and surface the
    // structural conflict instead of silently dropping the unreachable branch.
    while let Some(cycle) = find_parent_cycle(parents, candidates) {
        let break_id = cycle
            .iter()
            .min()
            .expect("cycles contain at least one node")
            .clone();
        if &break_id == root {
            break;
        }

        let base_parent = base
            .nodes
            .get(&break_id)
            .and_then(|node| node.parent.clone());
        let fallback = base_parent
            .clone()
            .filter(|parent| candidates.contains(parent) && !cycle.contains(parent))
            .unwrap_or_else(|| root.clone());

        let ours_parent = ours
            .nodes
            .get(&break_id)
            .and_then(|node| node.parent.as_ref());
        let theirs_parent = theirs
            .nodes
            .get(&break_id)
            .and_then(|node| node.parent.as_ref());
        if !conflicts
            .iter()
            .any(|conflict| conflict.node_id == break_id && conflict.field == "parent")
        {
            conflicts.push(Conflict {
                node_id: break_id.clone(),
                field: "parent".to_owned(),
                base: optional_node_value(base_parent.as_ref()),
                ours: optional_node_value(ours_parent),
                theirs: optional_node_value(theirs_parent),
            });
        }
        parents.insert(break_id, Some(fallback));
    }
}

fn find_parent_cycle(
    parents: &BTreeMap<NodeId, Option<NodeId>>,
    candidates: &BTreeSet<NodeId>,
) -> Option<Vec<NodeId>> {
    for start in candidates {
        let mut path = Vec::new();
        let mut current = Some(start.clone());
        while let Some(id) = current {
            if !candidates.contains(&id) {
                break;
            }
            if let Some(position) = path.iter().position(|seen| seen == &id) {
                return Some(path[position..].to_vec());
            }
            path.push(id.clone());
            current = parents.get(&id).cloned().flatten();
        }
    }
    None
}

fn optional_node_value(value: Option<&NodeId>) -> Option<PropValue> {
    value.map(|id| PropValue::String(id.as_str().to_owned()))
}

fn node_id_list_value(ids: &[NodeId]) -> PropValue {
    PropValue::List(
        ids.iter()
            .map(|id| PropValue::String(id.as_str().to_owned()))
            .collect(),
    )
}

fn hash_list_value(hashes: &[BlobHash]) -> PropValue {
    PropValue::List(
        hashes
            .iter()
            .map(|hash| PropValue::String(hash.to_hex()))
            .collect(),
    )
}

fn string_value(value: &Option<PropValue>, field: &str) -> Result<String> {
    match value {
        Some(PropValue::String(value)) | Some(PropValue::Color(value)) => Ok(value.clone()),
        _ => Err(Error::InvalidResolution(format!(
            "conflict field {field:?} requires a string value"
        ))),
    }
}

fn bool_value(value: &Option<PropValue>, field: &str) -> Result<bool> {
    match value {
        Some(PropValue::Bool(value)) => Ok(*value),
        _ => Err(Error::InvalidResolution(format!(
            "conflict field {field:?} requires a boolean value"
        ))),
    }
}

fn optional_node_id(value: &Option<PropValue>) -> Result<Option<NodeId>> {
    match value {
        None | Some(PropValue::Null) => Ok(None),
        Some(PropValue::String(value)) => Ok(Some(NodeId::from(value.clone()))),
        _ => Err(Error::InvalidResolution(
            "parent conflict requires a node ID string or null".to_owned(),
        )),
    }
}

fn node_id_list(value: &Option<PropValue>) -> Result<Vec<NodeId>> {
    let values = match value {
        Some(PropValue::List(values)) => values,
        _ => {
            return Err(Error::InvalidResolution(
                "children conflict requires a list of node IDs".to_owned(),
            ));
        }
    };
    values
        .iter()
        .map(|value| match value {
            PropValue::String(id) => Ok(NodeId::from(id.clone())),
            _ => Err(Error::InvalidResolution(
                "children conflict list must contain only strings".to_owned(),
            )),
        })
        .collect()
}

fn hash_list(value: &Option<PropValue>) -> Result<Vec<BlobHash>> {
    let values = match value {
        Some(PropValue::List(values)) => values,
        Some(PropValue::Null) | None => return Ok(Vec::new()),
        _ => {
            return Err(Error::InvalidResolution(
                "assets conflict requires a list of hashes".to_owned(),
            ));
        }
    };
    values
        .iter()
        .map(|value| match value {
            PropValue::String(hash) => BlobHash::from_hex(hash),
            _ => Err(Error::InvalidResolution(
                "assets conflict list must contain only strings".to_owned(),
            )),
        })
        .collect()
}

fn missing_resolution_node(conflict: &Conflict) -> Error {
    Error::InvalidResolution(format!(
        "node {:?} is not in the merged graph",
        conflict.node_id
    ))
}

fn restore_subtree(graph: &mut SceneGraph, source: &SceneGraph, root: &NodeId) -> Result<()> {
    let root_node = source.nodes.get(root).ok_or_else(|| {
        Error::InvalidResolution(format!("node {root:?} is absent from the source graph"))
    })?;
    let parent = root_node
        .parent
        .clone()
        .ok_or_else(|| Error::InvalidResolution("cannot restore a second root node".to_owned()))?;
    if !graph.nodes.contains_key(&parent) {
        return Err(Error::InvalidResolution(format!(
            "cannot restore {root:?}: its parent {parent:?} is not in the merged graph"
        )));
    }

    let ids = source.subtree_ids(root);
    for id in &ids {
        if graph.nodes.contains_key(id) {
            return Err(Error::InvalidResolution(format!(
                "cannot restore subtree at {root:?}: node {id:?} already exists"
            )));
        }
    }

    for id in &ids {
        let node = source
            .nodes
            .get(id)
            .expect("subtree IDs exist in the source")
            .clone();
        graph.nodes.insert(id.clone(), node);
    }
    graph
        .nodes
        .get_mut(&parent)
        .expect("parent existence checked")
        .children
        .push(root.clone());
    Ok(())
}

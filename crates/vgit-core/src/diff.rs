use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::graph::{SceneGraph, SceneNode};
use crate::ids::{BlobHash, NodeId};
use crate::value::PropValue;

/// A typed, semantic change between two scene graphs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneChange {
    NodeAdded {
        node: SceneNode,
    },
    NodeRemoved {
        node: SceneNode,
    },
    NodeMoved {
        node_id: NodeId,
        from_parent: Option<NodeId>,
        to_parent: Option<NodeId>,
        from_index: usize,
        to_index: usize,
    },
    NodeReordered {
        parent: NodeId,
        before: Vec<NodeId>,
        after: Vec<NodeId>,
    },
    NodeKindChanged {
        node_id: NodeId,
        before: String,
        after: String,
    },
    PropChanged {
        node_id: NodeId,
        field: String,
        before: Option<PropValue>,
        after: Option<PropValue>,
    },
    AssetChanged {
        node_id: NodeId,
        before: Vec<BlobHash>,
        after: Vec<BlobHash>,
    },
}

/// Ordered, deterministic list of semantic changes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SceneDiff {
    pub changes: Vec<SceneChange>,
}

impl SceneDiff {
    pub fn len(&self) -> usize {
        self.changes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &SceneChange> {
        self.changes.iter()
    }
}

/// Computes a typed semantic diff from `base` to `target`.
///
/// The function expects validated graphs. It never compares serialized lines;
/// node identity comes from [`NodeId`] and property identity from property keys.
///
/// SVG nodes without explicit ids are reconciled against the base graph before
/// comparison so insertion of a sibling does not shift every following node's
/// structural id.
pub fn diff(base: &SceneGraph, target: &SceneGraph) -> SceneDiff {
    let reconciled = if base.root == target.root
        && base.root_node().kind == "svg"
        && target.root_node().kind == "svg"
    {
        let mut graph = target.clone();
        if crate::reconcile::reconcile_ids(base, &mut graph).is_ok() {
            Some(graph)
        } else {
            None
        }
    } else {
        None
    };
    let target = reconciled.as_ref().unwrap_or(target);

    let mut changes = Vec::new();
    let ids: BTreeSet<&NodeId> = base.nodes.keys().chain(target.nodes.keys()).collect();

    for id in ids {
        match (base.nodes.get(id), target.nodes.get(id)) {
            (None, Some(node)) => changes.push(SceneChange::NodeAdded { node: node.clone() }),
            (Some(node), None) => changes.push(SceneChange::NodeRemoved { node: node.clone() }),
            (Some(before), Some(after)) => {
                if before.kind != after.kind {
                    changes.push(SceneChange::NodeKindChanged {
                        node_id: id.clone(),
                        before: before.kind.clone(),
                        after: after.kind.clone(),
                    });
                }

                let fields: BTreeSet<&String> =
                    before.props.keys().chain(after.props.keys()).collect();
                for field in fields {
                    let old = before.props.get(field);
                    let new = after.props.get(field);
                    if old != new {
                        changes.push(SceneChange::PropChanged {
                            node_id: id.clone(),
                            field: field.clone(),
                            before: old.cloned(),
                            after: new.cloned(),
                        });
                    }
                }

                if before.assets != after.assets {
                    changes.push(SceneChange::AssetChanged {
                        node_id: id.clone(),
                        before: before.assets.clone(),
                        after: after.assets.clone(),
                    });
                }

                if before.parent != after.parent {
                    let from_index = index_in_parent(base, id, before.parent.as_ref());
                    let to_index = index_in_parent(target, id, after.parent.as_ref());
                    changes.push(SceneChange::NodeMoved {
                        node_id: id.clone(),
                        from_parent: before.parent.clone(),
                        to_parent: after.parent.clone(),
                        from_index,
                        to_index,
                    });
                }
            }
            (None, None) => {}
        }
    }

    let parents: BTreeSet<&NodeId> = base
        .nodes
        .keys()
        .filter(|id| target.nodes.contains_key(*id))
        .collect();
    for parent_id in parents {
        let (Some(before), Some(after)) = (base.nodes.get(parent_id), target.nodes.get(parent_id))
        else {
            continue;
        };
        let before_set: BTreeSet<_> = before.children.iter().collect();
        let after_set: BTreeSet<_> = after.children.iter().collect();
        if before_set == after_set && before.children != after.children {
            changes.push(SceneChange::NodeReordered {
                parent: parent_id.clone(),
                before: before.children.clone(),
                after: after.children.clone(),
            });
        }
    }

    SceneDiff { changes }
}

fn index_in_parent(graph: &SceneGraph, id: &NodeId, parent: Option<&NodeId>) -> usize {
    parent
        .and_then(|parent| graph.nodes.get(parent))
        .and_then(|node| node.children.iter().position(|child| child == id))
        .unwrap_or(0)
}

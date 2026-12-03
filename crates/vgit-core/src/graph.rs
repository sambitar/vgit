use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::ids::{BlobHash, NodeId};
use crate::value::PropValue;

/// One node in the universal scene graph.
///
/// `children` is ordered and therefore carries painter's-order / document-order
/// semantics. `parent` is denormalized for fast traversal; [`SceneGraph::validate`]
/// enforces that it agrees with every parent's `children` vector.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneNode {
    pub id: NodeId,
    pub kind: String,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub props: BTreeMap<String, PropValue>,
    pub assets: Vec<BlobHash>,
}

impl SceneNode {
    pub fn new(id: impl Into<NodeId>, kind: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: kind.into(),
            parent: None,
            children: Vec::new(),
            props: BTreeMap::new(),
            assets: Vec::new(),
        }
    }

    pub fn prop(&self, key: &str) -> Option<&PropValue> {
        self.props.get(key)
    }
}

/// A format-neutral scene tree with stable node IDs.
///
/// The graph is serialized deterministically: nodes are keyed by `NodeId` in a
/// [`BTreeMap`], properties are keyed in a [`BTreeMap`], and children retain
/// their semantically meaningful order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneGraph {
    pub root: NodeId,
    pub nodes: BTreeMap<NodeId, SceneNode>,
}

impl SceneGraph {
    /// Creates a graph containing a single root node.
    pub fn new(root: impl Into<NodeId>, kind: impl Into<String>) -> Self {
        let root = root.into();
        let mut nodes = BTreeMap::new();
        nodes.insert(root.clone(), SceneNode::new(root.clone(), kind));
        Self { root, nodes }
    }

    /// Builds a graph from nodes and validates every structural invariant.
    pub fn from_nodes(
        root: impl Into<NodeId>,
        nodes: impl IntoIterator<Item = SceneNode>,
    ) -> Result<Self> {
        let mut node_map = BTreeMap::new();
        for node in nodes {
            let id = node.id.clone();
            if node_map.insert(id.clone(), node).is_some() {
                return Err(Error::InvalidGraph(format!(
                    "node ID {id:?} appears more than once"
                )));
            }
        }
        let graph = Self {
            root: root.into(),
            nodes: node_map,
        };
        graph.validate()?;
        Ok(graph)
    }

    pub fn validate(&self) -> Result<()> {
        if self.nodes.is_empty() {
            return Err(Error::InvalidGraph("graph has no nodes".to_owned()));
        }

        let root = self
            .nodes
            .get(&self.root)
            .ok_or_else(|| Error::InvalidGraph(format!("root node {:?} is missing", self.root)))?;

        if root.parent.is_some() {
            return Err(Error::InvalidGraph(format!(
                "root node {:?} must not have a parent",
                self.root
            )));
        }

        for (key, node) in &self.nodes {
            if key != &node.id {
                return Err(Error::InvalidGraph(format!(
                    "node map key {key:?} does not match node id {:?}",
                    node.id
                )));
            }
            validate_node_id(key)?;
            if node.kind.trim().is_empty() {
                return Err(Error::InvalidGraph(format!(
                    "node {:?} has an empty kind",
                    node.id
                )));
            }

            if node.id == self.root {
                if node.parent.is_some() {
                    return Err(Error::InvalidGraph(format!(
                        "root node {:?} must not have a parent",
                        node.id
                    )));
                }
            } else if node.parent.is_none() {
                return Err(Error::InvalidGraph(format!(
                    "non-root node {:?} has no parent",
                    node.id
                )));
            }

            let mut child_set = BTreeSet::new();
            for child_id in &node.children {
                if !child_set.insert(child_id.clone()) {
                    return Err(Error::InvalidGraph(format!(
                        "node {:?} lists child {:?} more than once",
                        node.id, child_id
                    )));
                }
                if child_id == &node.id {
                    return Err(Error::InvalidGraph(format!(
                        "node {:?} is its own child",
                        node.id
                    )));
                }
                let child = self.nodes.get(child_id).ok_or_else(|| {
                    Error::InvalidGraph(format!(
                        "node {:?} references missing child {:?}",
                        node.id, child_id
                    ))
                })?;
                if child.parent.as_ref() != Some(&node.id) {
                    return Err(Error::InvalidGraph(format!(
                        "child {:?} does not point back to parent {:?}",
                        child_id, node.id
                    )));
                }
            }

            for (prop_key, value) in &node.props {
                if prop_key.is_empty() {
                    return Err(Error::InvalidGraph(format!(
                        "node {:?} has an empty property name",
                        node.id
                    )));
                }
                value.validate().map_err(|error| {
                    Error::InvalidGraph(format!(
                        "node {:?}, property {prop_key:?}: {error}",
                        node.id
                    ))
                })?;
            }
        }

        for (key, node) in &self.nodes {
            if key == &self.root {
                continue;
            }
            let parent_id = node.parent.as_ref().expect("checked above");
            let parent = self.nodes.get(parent_id).ok_or_else(|| {
                Error::InvalidGraph(format!(
                    "node {:?} references missing parent {:?}",
                    node.id, parent_id
                ))
            })?;
            if !parent.children.contains(key) {
                return Err(Error::InvalidGraph(format!(
                    "parent {:?} does not list child {:?}",
                    parent_id, node.id
                )));
            }
        }

        let mut seen = BTreeSet::new();
        let mut stack = vec![self.root.clone()];
        while let Some(id) = stack.pop() {
            if !seen.insert(id.clone()) {
                return Err(Error::InvalidGraph(format!(
                    "cycle or duplicate path at node {:?}",
                    id
                )));
            }
            let node = self.nodes.get(&id).expect("child existence checked");
            for child in node.children.iter().rev() {
                stack.push(child.clone());
            }
        }

        if seen.len() != self.nodes.len() {
            let unreachable = self
                .nodes
                .keys()
                .find(|id| !seen.contains(*id))
                .expect("lengths differ");
            return Err(Error::InvalidGraph(format!(
                "node {:?} is unreachable from root {:?}",
                unreachable, self.root
            )));
        }

        Ok(())
    }

    pub fn node(&self, id: &NodeId) -> Option<&SceneNode> {
        self.nodes.get(id)
    }

    pub fn node_mut(&mut self, id: &NodeId) -> Option<&mut SceneNode> {
        self.nodes.get_mut(id)
    }

    pub fn root_node(&self) -> &SceneNode {
        self.nodes
            .get(&self.root)
            .expect("validated graphs always contain their root")
    }

    /// Returns a node and all descendants in deterministic depth-first order.
    pub fn subtree_ids(&self, root: &NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(id) = stack.pop() {
            let Some(node) = self.nodes.get(&id) else {
                continue;
            };
            out.push(id);
            for child in node.children.iter().rev() {
                stack.push(child.clone());
            }
        }
        out
    }

    pub fn is_ancestor(&self, ancestor: &NodeId, node: &NodeId) -> bool {
        let mut current = self.nodes.get(node).and_then(|node| node.parent.as_ref());
        while let Some(parent) = current {
            if parent == ancestor {
                return true;
            }
            current = self.nodes.get(parent).and_then(|node| node.parent.as_ref());
        }
        false
    }

    /// Inserts a detached leaf under an existing parent.
    pub fn add_child(&mut self, parent: &NodeId, mut node: SceneNode) -> Result<()> {
        if !self.nodes.contains_key(parent) {
            return Err(Error::InvalidGraph(format!(
                "cannot add child: parent {parent:?} does not exist"
            )));
        }
        if node.parent.is_some() || !node.children.is_empty() {
            return Err(Error::InvalidGraph(
                "add_child expects a detached leaf; build larger subtrees directly".to_owned(),
            ));
        }
        if self.nodes.contains_key(&node.id) {
            return Err(Error::InvalidGraph(format!(
                "cannot add child: node {:?} already exists",
                node.id
            )));
        }
        if node.id == *parent {
            return Err(Error::InvalidGraph(
                "a node cannot be its own parent".to_owned(),
            ));
        }

        node.parent = Some(parent.clone());
        let child_id = node.id.clone();
        self.nodes.insert(child_id.clone(), node);
        self.nodes
            .get_mut(parent)
            .expect("parent existence checked")
            .children
            .push(child_id);
        Ok(())
    }

    pub fn set_prop(
        &mut self,
        node: &NodeId,
        key: impl Into<String>,
        value: PropValue,
    ) -> Result<()> {
        value.validate()?;
        let node = self
            .nodes
            .get_mut(node)
            .ok_or_else(|| Error::InvalidGraph(format!("node {node:?} does not exist")))?;
        node.props.insert(key.into(), value);
        Ok(())
    }

    pub fn remove_prop(&mut self, node: &NodeId, key: &str) -> Result<Option<PropValue>> {
        let node = self
            .nodes
            .get_mut(node)
            .ok_or_else(|| Error::InvalidGraph(format!("node {node:?} does not exist")))?;
        Ok(node.props.remove(key))
    }

    /// Moves a node (and its subtree) to a new parent at a specific index.
    pub fn move_node(&mut self, node: &NodeId, new_parent: &NodeId, index: usize) -> Result<()> {
        if node == &self.root {
            return Err(Error::InvalidGraph(
                "the root node cannot be moved".to_owned(),
            ));
        }
        if !self.nodes.contains_key(node) {
            return Err(Error::InvalidGraph(format!("node {node:?} does not exist")));
        }
        if !self.nodes.contains_key(new_parent) {
            return Err(Error::InvalidGraph(format!(
                "new parent {new_parent:?} does not exist"
            )));
        }
        if node == new_parent || self.is_ancestor(node, new_parent) {
            return Err(Error::InvalidGraph(format!(
                "moving {node:?} under {new_parent:?} would create a cycle"
            )));
        }

        if let Some(old_parent) = self.nodes[node].parent.clone() {
            let old = self
                .nodes
                .get_mut(&old_parent)
                .expect("validated parent exists");
            old.children.retain(|child| child != node);
        }

        let target = self
            .nodes
            .get_mut(new_parent)
            .expect("new parent existence checked");
        let insert_at = index.min(target.children.len());
        target.children.insert(insert_at, node.clone());
        self.nodes
            .get_mut(node)
            .expect("node existence checked")
            .parent = Some(new_parent.clone());
        Ok(())
    }

    /// Replaces a parent's child order. The supplied order must be a
    /// permutation of the existing children.
    pub fn reorder_children(&mut self, parent: &NodeId, order: Vec<NodeId>) -> Result<()> {
        let node = self
            .nodes
            .get_mut(parent)
            .ok_or_else(|| Error::InvalidGraph(format!("node {parent:?} does not exist")))?;
        let existing: BTreeSet<_> = node.children.iter().cloned().collect();
        let proposed: BTreeSet<_> = order.iter().cloned().collect();
        if existing != proposed || order.len() != proposed.len() {
            return Err(Error::InvalidGraph(
                "new child order must be a permutation of the existing children".to_owned(),
            ));
        }
        node.children = order;
        Ok(())
    }

    /// Removes a node and its entire subtree. The root cannot be removed.
    pub fn remove_subtree(&mut self, root: &NodeId) -> Result<()> {
        if root == &self.root {
            return Err(Error::InvalidGraph(
                "the root node cannot be removed".to_owned(),
            ));
        }
        let node = self
            .nodes
            .get(root)
            .ok_or_else(|| Error::InvalidGraph(format!("node {root:?} does not exist")))?;
        let parent_id = node.parent.clone();
        let ids = self.subtree_ids(root);
        if let Some(parent) = parent_id {
            if let Some(parent_node) = self.nodes.get_mut(&parent) {
                parent_node.children.retain(|child| child != root);
            }
        }
        for id in ids {
            self.nodes.remove(&id);
        }
        Ok(())
    }

    /// Canonical JSON bytes used for content addressing snapshots.
    ///
    /// Map and property ordering is stable, child ordering is semantic, and
    /// non-finite numbers are rejected before serialization.
    pub fn to_canonical_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        serde_json::to_vec(self).map_err(|error| Error::Serialize(error.to_string()))
    }

    pub fn from_canonical_bytes(bytes: &[u8]) -> Result<Self> {
        let graph: Self = serde_json::from_slice(bytes)?;
        graph.validate()?;
        Ok(graph)
    }

    /// BLAKE3 hash of [`SceneGraph::to_canonical_bytes`].
    pub fn content_hash(&self) -> Result<BlobHash> {
        Ok(BlobHash::of(&self.to_canonical_bytes()?))
    }
}

fn validate_node_id(id: &NodeId) -> Result<()> {
    if id.as_str().is_empty() {
        return Err(Error::InvalidGraph("node IDs must not be empty".to_owned()));
    }
    if id.as_str().contains('\0') {
        return Err(Error::InvalidGraph(format!(
            "node ID {id:?} contains a NUL byte"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_graph() -> SceneGraph {
        let mut graph = SceneGraph::new("root", "group");
        graph
            .add_child(&NodeId::from("root"), SceneNode::new("a", "rect"))
            .unwrap();
        graph
            .add_child(&NodeId::from("root"), SceneNode::new("b", "circle"))
            .unwrap();
        graph
            .set_prop(&NodeId::from("a"), "fill", PropValue::color("#ff0000"))
            .unwrap();
        graph
    }

    #[test]
    fn valid_graph_passes() {
        sample_graph().validate().unwrap();
    }

    #[test]
    fn canonical_bytes_are_stable() {
        let graph = sample_graph();
        assert_eq!(
            graph.to_canonical_bytes().unwrap(),
            graph.to_canonical_bytes().unwrap()
        );
        let loaded =
            SceneGraph::from_canonical_bytes(&graph.to_canonical_bytes().unwrap()).unwrap();
        assert_eq!(graph, loaded);
    }

    #[test]
    fn rejects_cycles_and_orphans() {
        let mut graph = sample_graph();
        graph.nodes.get_mut(&NodeId::from("a")).unwrap().parent = Some(NodeId::from("a"));
        assert!(graph.validate().is_err());

        let mut graph = sample_graph();
        graph.nodes.get_mut(&NodeId::from("b")).unwrap().parent = None;
        assert!(graph.validate().is_err());
    }

    #[test]
    fn rejects_duplicate_children_and_mismatched_parents() {
        let mut graph = sample_graph();
        graph
            .nodes
            .get_mut(&NodeId::from("root"))
            .unwrap()
            .children
            .push(NodeId::from("a"));
        assert!(graph.validate().is_err());

        let mut graph = sample_graph();
        graph.nodes.get_mut(&NodeId::from("a")).unwrap().parent = Some(NodeId::from("root"));
        graph.nodes.get_mut(&NodeId::from("b")).unwrap().parent = Some(NodeId::from("a"));
        assert!(graph.validate().is_err());
    }

    #[test]
    fn move_and_remove_keep_tree_consistent() {
        let mut graph = sample_graph();
        let a = NodeId::from("a");
        let b = NodeId::from("b");
        graph.move_node(&b, &a, 0).unwrap();
        assert_eq!(graph.nodes[&b].parent, Some(a.clone()));
        assert_eq!(graph.nodes[&a].children, vec![b.clone()]);

        graph.remove_subtree(&b).unwrap();
        assert!(!graph.nodes.contains_key(&b));
        graph.validate().unwrap();
    }

    #[test]
    fn from_nodes_rejects_duplicate_ids() {
        let duplicate = SceneNode::new("same", "rect");
        let error = SceneGraph::from_nodes(
            "root",
            vec![
                SceneNode::new("root", "group"),
                duplicate.clone(),
                duplicate,
            ],
        )
        .unwrap_err();
        assert!(error.to_string().contains("more than once"));
    }

    #[test]
    fn canonical_bytes_do_not_depend_on_construction_order() {
        let root = NodeId::from("root");
        let mut a = SceneNode::new("a", "rect");
        a.parent = Some(root.clone());
        a.props
            .insert("fill".to_owned(), PropValue::color("#ff0000"));
        let mut b = SceneNode::new("b", "circle");
        b.parent = Some(root.clone());
        let mut root_node = SceneNode::new("root", "group");
        root_node.children = vec![NodeId::from("a"), NodeId::from("b")];

        let first =
            SceneGraph::from_nodes(root.clone(), vec![root_node.clone(), a.clone(), b.clone()])
                .unwrap();
        let second = SceneGraph::from_nodes(root, vec![b, root_node, a]).unwrap();
        assert_eq!(
            first.to_canonical_bytes().unwrap(),
            second.to_canonical_bytes().unwrap()
        );
    }

    #[test]
    fn rejects_nonfinite_props() {
        let mut graph = sample_graph();
        graph
            .nodes
            .get_mut(&NodeId::from("a"))
            .unwrap()
            .props
            .insert("x".to_owned(), PropValue::Number(f64::INFINITY));
        assert!(graph.validate().is_err());
    }
}

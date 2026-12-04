//! `vgit-core` is the pure Rust semantic version-control engine behind vgit.
//!
//! It contains no CLI or UI code. A format adapter translates a concrete file
//! into a [`SceneGraph`]; the core then provides semantic diff, three-way merge
//! with non-blocking conflicts, and a BLAKE3 content-addressed store with a
//! one-step operation log.
//!
//! ```no_run
//! use vgit_core::{Author, NodeId, SceneGraph, SceneNode, Store};
//!
//! # fn main() -> Result<(), vgit_core::Error> {
//! let store = Store::init(".")?;
//! let mut graph = SceneGraph::new("root", "group");
//! graph.add_child(&NodeId::from("root"), SceneNode::new("rect", "rect"))?;
//! store.commit(
//!     "main",
//!     &graph,
//!     "initial scene",
//!     Author::human("Sam"),
//! )?;
//! # Ok(())
//! # }
//! ```

pub mod adapter;
pub mod diff;
pub mod error;
pub mod graph;
pub mod ids;
pub mod merge;
pub mod reconcile;
pub mod store;
pub mod value;

pub use adapter::SceneAdapter;
pub use diff::{SceneChange, SceneDiff, diff};
pub use error::{Error, Result};
pub use graph::{SceneGraph, SceneNode};
pub use ids::{BlobHash, NodeId};
pub use merge::{Conflict, MergeResult, ResolutionChoice, merge};
pub use reconcile::reconcile_ids;
pub use store::{
    Author, AuthorKind, Commit, Manifest, OperationKind, OplogEntry, RepoLock, Snapshot,
    SnapshotHash, Store,
};
pub use value::PropValue;

/// Test-only process failpoint. In production this is an empty inline no-op.
///
/// When the `test-failpoints` feature is enabled, setting `VGIT_FAILPOINT` to
/// the requested name aborts the process immediately before the next phase.
#[cfg(feature = "test-failpoints")]
#[inline(never)]
pub fn failpoint(name: &str) {
    if std::env::var("VGIT_FAILPOINT").ok().as_deref() == Some(name) {
        eprintln!("vgit failpoint reached: {name}");
        std::process::abort();
    }
}

/// Production/test default: zero-overhead no-op failpoint.
#[cfg(not(feature = "test-failpoints"))]
#[inline(always)]
pub fn failpoint(_name: &str) {}

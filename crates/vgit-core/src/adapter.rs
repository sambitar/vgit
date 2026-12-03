use crate::error::Result;
use crate::graph::SceneGraph;

/// A bidirectional bridge between a concrete file format and the universal
/// [`SceneGraph`].
///
/// Adapters own format-specific identity rules. In particular, they must return
/// stable [`crate::NodeId`]s across parses of semantically unchanged files, and
/// structural IDs for nodes that lack an explicit identity.
pub trait SceneAdapter {
    /// Stable identifier used in repository metadata, for example `"svg"`.
    fn format_id(&self) -> &'static str;

    /// Lower-case file extensions handled by this adapter, without a dot.
    fn extensions(&self) -> &'static [&'static str];

    fn parse(&self, bytes: &[u8]) -> Result<SceneGraph>;

    fn serialize(&self, graph: &SceneGraph) -> Result<Vec<u8>>;

    /// Optional SVG preview for formats that have a visual representation.
    fn preview_svg(&self, graph: &SceneGraph) -> Option<String>;
}

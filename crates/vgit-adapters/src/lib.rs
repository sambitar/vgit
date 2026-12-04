//! Day-one format adapters for vgit.
//!
//! - [`SvgAdapter`] maps SVG elements and attributes onto scene nodes.
//! - [`JsonTokensAdapter`] maps JSON / W3C Design Token trees by stable key path.

pub mod json_tokens;
pub mod svg;

pub use json_tokens::{JSON_ROOT_ID, JsonTokensAdapter, VALUE_PROP};
pub use svg::{SvgAdapter, TEXT_NODE_KIND, TEXT_PROP};

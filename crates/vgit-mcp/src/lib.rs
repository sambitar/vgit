//! Stdio Model Context Protocol server for vgit.
//!
//! The server is scoped to one initialized vgit repository. Every file path
//! accepted from an AI client is canonicalized and rejected if it contains
//! `..`, resolves outside the repository root, or escapes through a symbolic
//! link.
//!
//! The `repo` module is also reused by `vgit-cli` so the CLI and MCP server
//! operate on one shared repository/merge-state implementation.

mod paths;
mod server;
mod tools;

pub mod repo;

pub use server::serve_stdio;

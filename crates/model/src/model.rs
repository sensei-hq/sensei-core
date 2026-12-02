//! The bottom layer's domain models: each domain's pure half — its types and
//! the logic that needs no store. Each submodule is a future pure crate.

pub mod analysis;
pub mod catalogue;
pub mod code_graph;
pub mod code_read;
pub mod collective;
pub mod command_category;
pub mod dojo;
pub mod events;
pub mod libraries;
pub mod mcp;
pub mod sdlc;
pub mod task;
pub mod tool_signals;
pub mod tracker;
pub mod transcript;

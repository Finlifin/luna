//! Pure-FCU Flurry compiler CLI & library (`luna`).
//!
//! Zero `nir::Package`, zero `iir::Package`, zero textual `.ll` assembly.
pub mod agent;
pub mod build_context;
pub mod cli;
pub mod debug_info;
pub mod diagnostic_render;
pub mod fcu_driver;
pub mod host;
pub mod lsp;
pub mod mcp;
pub mod package_cache;
pub mod package_stream;
pub mod packages;
pub mod pkg;
pub mod serve_rpc;
pub mod symbolize;
pub mod timings;

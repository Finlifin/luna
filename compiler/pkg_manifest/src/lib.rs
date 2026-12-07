//! Shared `package.fl` / `umbrella.fl` manifest parser, SemVer 2.0 solver,
//! workspace discovery, and dependency graph resolution shared by `luna` CLI
//! and `anar` (`luna lsp`).

pub mod manifest;
pub mod semver;

use std::path::PathBuf;

/// Source entry metadata for one resolved package in a compilation graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcePackage {
    pub resolution_id: u32,
    pub identity: u64,
    pub name: String,
    pub entry: PathBuf,
}

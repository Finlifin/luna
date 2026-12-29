//! Luna package & Umbrella workspace management subsystem.
//!
//! Provides:
//! - [`semver`]: Zero-dependency SemVer 2.0 version and requirement engine.
//! - [`manifest`]: Full `package.fl` / `umbrella.fl` AST parser, constant
//!   evaluator, workspace discovery, and dependency graph resolver.
//! - [`lockfile`]: Deterministic `luna.lock` (v1) generation and SHA-256
//!   source integrity verification.
//! - [`sysroot`]: Safe automatic sysroot discovery for package contexts.
//! - [`ops`]: First-class package commands (`init`, `new`, `add`, `tree`,
//!   `lock`, `metadata`, `run`) and workspace-aware compilation orchestration.

pub mod config_eval;
pub mod lockfile;
pub use pkg_manifest::manifest;
pub mod ops;
pub use pkg_manifest::semver;
pub mod sysroot;

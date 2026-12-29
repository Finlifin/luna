//! Luna package & Umbrella workspace management subsystem.
//!
//! Provides:
//! - [`semver`]: Zero-dependency SemVer 2.0 version and requirement engine.
//! - [`manifest`]: Full `package.fl` / `umbrella.fl` AST parser, constant
//!   evaluator, workspace discovery, and dependency graph resolver.
//! - [`lockfile`]: Deterministic `luna.lock` (v1 & v2) generation, explicit
//!   v1-to-v2 migration, distribution snapshots, and SHA-256 integrity checks.
//! - [`sysroot`]: Safe automatic sysroot discovery for package contexts.
//! - [`ops`]: First-class package commands (`init`, `new`, `add`, `tree`,
//!   `lock`, `metadata`, `run`), versioned project queries, and workspace-aware
//!   compilation orchestration.
//! - [`task_runner`]: Declarative build task DAG validation, content-addressed
//!   execution caching, generated source registration, and strict failure
//!   propagation.

pub mod config_eval;
pub mod lockfile;

pub use pkg_manifest::manifest;

pub mod ops;

pub use pkg_manifest::semver;

pub mod sysroot;
pub mod task_runner;

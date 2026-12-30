//! Pure-FCU native host delivery via parallel per-CGU LLVM C-API (`LlvmCapiBuilderSink`).
//!
//! Zero `nir::Package`, zero `iir::Package`, and zero textual `.ll` IR assembly.
pub mod fcu_codegen;
pub mod fcu_continuations;
pub mod llvm_capi_builder;
mod tools;

pub use tools::{
    NativeBuildTarget, OptimizationLevel, TargetLayout, Toolchain, default_native_build_target,
};
pub(crate) use tools::{release_allocator_pages, run_test_shard};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOutput {
    Object,
    Bitcode,
    Executable,
}

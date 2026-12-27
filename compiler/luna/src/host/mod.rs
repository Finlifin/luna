//! Pure-FCU native host delivery via parallel per-CGU LLVM C-API (`LlvmCapiBuilderSink`).
//!
//! Zero `nir::Package`, zero `iir::Package`, and zero textual `.ll` IR assembly.
pub mod fcu_codegen;
pub mod fcu_continuations;
pub mod llvm_capi_builder;
mod tools;

pub(crate) use tools::run_test_shard;
pub use tools::{
    NativeBuildTarget, OptimizationLevel, TargetLayout, Toolchain, default_native_build_target,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOutput {
    Object,
    Bitcode,
    Executable,
}

//! Zero-LLVM POSIX W^X `x86_64` Baseline + Natural-Loop OSR JIT for `ComptimeVm v2`
//! (`03-body-ir-and-comptime.md` §三.5).
//!
//! Architecture:
//! - **Stage 2A ([`tier1`])**: Baseline native `x86_64` compiler triggered at `hotness >= 64`.
//!   Direct native control flow, per-PC `pc_offsets` table for instant OSR entry, inline 57-bit
//!   signed/unsigned integer & `RotatedF64`/`IMM_F64` SSE2 fast paths with hardware `JO`/`JC`
//!   overflow guards, inline `VmBudget` step countdown on `JMP_BACK`/`SAFEPOINT`, and zero-overhead
//!   clean exit (`JitExit::{InterpretAt, HostObserve, TierUp, BudgetExhausted, Return, Finished}`).
//! - **Stage 2B ([`tier2`])**: Natural-loop GP/XMM unboxing specializer triggered at
//!   `hotness >= 512` (disabled after `MAX_DEOPTS = 8` deoptimizations). Keeps hot scalar loop
//!   variables unboxed in 7 dedicated GP + 14 dedicated XMM registers with zero tag shifts or
//!   slot memory traffic inside the loop body.
//! - **Strict W^X + Bounded Memory ([`code_cache`])**: Hard `16 MiB` `CodeCache` cap; any
//!   unsupported platform or `CodeCacheFull` falls back transparently to Tier-1 bytecode.

pub mod code_cache;

#[cfg(all(target_arch = "x86_64", any(unix, windows)))]
pub mod tier1;

#[cfg(all(target_arch = "x86_64", any(unix, windows)))]
pub mod tier2;

#[cfg(all(target_arch = "x86_64", any(unix, windows)))]
pub mod x86_64;

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::arena::ComptimeArena;
use crate::bytecode::ComptimeBc;
use crate::value::ComptimeVal;

pub use code_cache::{CodeCache, DEFAULT_MAX_CODE_BYTES, ExecutableBuffer, JitError};

/// Back-edge / entry hotness threshold for Stage 2A Baseline JIT compilation.
pub const BASELINE_HOTNESS_THRESHOLD: u64 = 64;

/// Back-edge hotness threshold for Stage 2B Natural-Loop OSR unboxed compilation.
pub const OSR_HOTNESS_THRESHOLD: u64 = 512;

/// Maximum per-function deoptimizations before permanently suppressing OSR loop re-entry.
pub const MAX_DEOPTS: u32 = 8;

/// Runtime JIT execution policy (configured via `LUNA_COMPTIME_JIT=off|baseline|osr|auto`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JitMode {
    /// Automatically enable Baseline + Loop-OSR JIT on supported `x86_64` platforms.
    Auto,
    /// Disable native JIT completely (Tier 0 / Tier 1 only).
    Off,
    /// Enable Baseline native JIT only (no Tier-2 Loop-OSR specialization).
    Baseline,
    /// Enable full Baseline + Tier-2 Natural-Loop OSR JIT.
    Osr,
}

impl JitMode {
    pub fn from_env() -> Self {
        match std::env::var("LUNA_COMPTIME_JIT")
            .ok()
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("off" | "0" | "false" | "none") => Self::Off,
            Some("baseline" | "tier1") => Self::Baseline,
            Some("osr" | "tier2" | "full") => Self::Osr,
            _ => Self::Auto,
        }
    }

    #[inline]
    pub const fn is_enabled(self) -> bool {
        cfg!(all(target_arch = "x86_64", any(unix, windows))) && !matches!(self, Self::Off)
    }

    #[inline]
    pub const fn allows_osr(self) -> bool {
        cfg!(all(target_arch = "x86_64", any(unix, windows)))
            && matches!(self, Self::Auto | Self::Osr)
    }
}

/// Reason returned by native JIT code when transferring control back to the Tier-1 loop.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JitExitKind {
    Finished = 0,
    Return = 1,
    ReturnUnit = 2,
    InterpretAt = 3,
    TierUp = 4,
    HostObserve = 5,
    BudgetExhausted = 6,
    Trap = 7,
}

impl JitExitKind {
    #[inline]
    pub const fn from_u32(raw: u32) -> Self {
        match raw {
            0 => Self::Finished,
            1 => Self::Return,
            2 => Self::ReturnUnit,
            3 => Self::InterpretAt,
            4 => Self::TierUp,
            5 => Self::HostObserve,
            6 => Self::BudgetExhausted,
            _ => Self::Trap,
        }
    }
}

/// Exit record written by JIT code into `[r15]` immediately before returning to Rust.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct JitExit {
    pub kind: u32,
    pub pc: u32,
    pub value: u64,
}

impl JitExit {
    pub const OFF_KIND: i32 = std::mem::offset_of!(Self, kind) as i32;

    pub const OFF_PC: i32 = std::mem::offset_of!(Self, pc) as i32;

    pub const OFF_VALUE: i32 = std::mem::offset_of!(Self, value) as i32;

    #[inline]
    pub const fn exit_kind(self) -> JitExitKind {
        JitExitKind::from_u32(self.kind)
    }
}

/// Helper called from Tier-2 loop exit stubs ONLY when a live-out `f64` is a non-zero subnormal
/// with non-zero low 7 bits that cannot fit in `RotatedF64` or `IMM_F64`.
///
/// Returns the `ComptimeVal::raw()` of the allocated `ArenaObj::BoxedF64`, or `TAG_UNINIT` if the
/// arena budget was exhausted.
pub(crate) unsafe extern "sysv64" fn helper_box_f64_arena(
    arena_opaque: *mut c_void,
    bits: u64,
) -> u64 {
    if arena_opaque.is_null() {
        return ComptimeVal::UNINIT.raw();
    }
    // SAFETY: `arena_opaque` is a live `&mut ComptimeArena` exclusively borrowed for this JIT call.
    let arena = unsafe { &mut *(arena_opaque.cast::<ComptimeArena>()) };
    match arena.from_f64_bits(bits) {
        Ok(v) => v.raw(),
        Err(_) => ComptimeVal::UNINIT.raw(),
    }
}

/// Fixed-layout execution context passed in `rdi` (pinned in `r12`) to every JIT entry point.
#[repr(C)]
pub struct JitRuntimeCtx {
    pub regs_ptr: *mut u64,
    pub slots_ptr: *mut u64,
    pub slots_len: u64,
    pub consts_ptr: *const u64,
    pub steps_remaining: i64,
    pub hotness_ptr: *mut u64,
    pub deopt_ptr: *mut u32,
    pub arena_ptr: *mut c_void,
    pub box_f64_fn: unsafe extern "sysv64" fn(*mut c_void, u64) -> u64,
    pub allow_tier_up: u8,
    pub allow_osr_loops: u8,
    // Native artifacts are shared across invocations, including target changes.
    pub pointer_bits: u8,
    pub _pad: u8,
    pub used_pointer_width: u32,
}

impl JitRuntimeCtx {
    pub const OFF_REGS_PTR: i32 = std::mem::offset_of!(Self, regs_ptr) as i32;

    pub const OFF_SLOTS_PTR: i32 = std::mem::offset_of!(Self, slots_ptr) as i32;

    pub const OFF_SLOTS_LEN: i32 = std::mem::offset_of!(Self, slots_len) as i32;

    pub const OFF_CONSTS_PTR: i32 = std::mem::offset_of!(Self, consts_ptr) as i32;

    pub const OFF_STEPS_REMAINING: i32 = std::mem::offset_of!(Self, steps_remaining) as i32;

    pub const OFF_HOTNESS_PTR: i32 = std::mem::offset_of!(Self, hotness_ptr) as i32;

    pub const OFF_DEOPT_PTR: i32 = std::mem::offset_of!(Self, deopt_ptr) as i32;

    pub const OFF_ARENA_PTR: i32 = std::mem::offset_of!(Self, arena_ptr) as i32;

    pub const OFF_BOX_F64_FN: i32 = std::mem::offset_of!(Self, box_f64_fn) as i32;

    pub const OFF_ALLOW_TIER_UP: i32 = std::mem::offset_of!(Self, allow_tier_up) as i32;

    pub const OFF_ALLOW_OSR_LOOPS: i32 = std::mem::offset_of!(Self, allow_osr_loops) as i32;

    pub const OFF_POINTER_BITS: i32 = std::mem::offset_of!(Self, pointer_bits) as i32;
    pub const OFF_USED_POINTER_WIDTH: i32 = std::mem::offset_of!(Self, used_pointer_width) as i32;
}

/// SysV64 entry signature for both Baseline (Stage 2A) and Loop-OSR (Stage 2B) native functions.
#[cfg(all(target_arch = "x86_64", any(unix, windows)))]
pub type JitEntryFn = unsafe extern "sysv64" fn(
    ctx: *mut JitRuntimeCtx,
    regs: *mut u64,
    entry_native_offset: u64,
    out_exit: *mut JitExit,
);

/// Compiled, immutable, thread-safe (`Send + Sync`) native code artifact for a [`ComptimeBc`].
#[derive(Debug)]
pub struct CompiledNativeFn {
    buffer: ExecutableBuffer,
    pc_offsets: Box<[u32]>,
    is_osr: bool,
    specialized_loops: usize,
}

impl CompiledNativeFn {
    #[inline]
    pub fn is_osr(&self) -> bool {
        self.is_osr
    }

    #[inline]
    pub fn specialized_loops(&self) -> usize {
        self.specialized_loops
    }

    #[inline]
    pub fn code_len(&self) -> usize {
        self.buffer.code_len()
    }

    #[inline]
    pub fn native_offset_for_pc(&self, pc: usize) -> Option<u32> {
        let off = *self.pc_offsets.get(pc)?;
        if off == u32::MAX { None } else { Some(off) }
    }

    /// Enter native code at bytecode instruction `pc` (supporting instant loop-header OSR!).
    #[cfg(all(target_arch = "x86_64", any(unix, windows)))]
    #[inline]
    pub fn invoke(
        &self,
        ctx: &mut JitRuntimeCtx,
        regs: &mut [ComptimeVal; 32],
        pc: usize,
    ) -> JitExit {
        let Some(off) = self.native_offset_for_pc(pc) else {
            return JitExit {
                kind: JitExitKind::InterpretAt as u32,
                pc: pc as u32,
                value: 0,
            };
        };
        let entry_offset = if pc == 0 { 0u64 } else { u64::from(off) };
        let mut out_exit = JitExit::default();
        // SAFETY: `self.buffer` holds valid SysV64 RX code emitted by `tier1`/`tier2` matching
        // `JitEntryFn`; `ctx`, `regs`, and `out_exit` are valid exclusively borrowed pointers.
        unsafe {
            let func: JitEntryFn = std::mem::transmute(self.buffer.as_ptr());
            func(
                ctx as *mut JitRuntimeCtx,
                regs.as_mut_ptr().cast::<u64>(),
                entry_offset,
                &mut out_exit as *mut JitExit,
            );
        }
        out_exit
    }

    #[cfg(not(all(target_arch = "x86_64", any(unix, windows))))]
    #[inline]
    pub fn invoke(
        &self,
        _ctx: &mut JitRuntimeCtx,
        _regs: &mut [ComptimeVal; 32],
        pc: usize,
    ) -> JitExit {
        JitExit {
            kind: JitExitKind::InterpretAt as u32,
            pc: pc as u32,
            value: 0,
        }
    }
}

/// Telemetry snapshot for [`ComptimeJitEngine`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JitStats {
    pub baseline_compiled: usize,
    pub osr_compiled: usize,
    pub specialized_loops: usize,
    pub code_cache_used_bytes: usize,
    pub code_cache_max_bytes: usize,
    pub code_cache_full_fallbacks: usize,
}

/// Shared concurrent JIT compiler & bounded [`CodeCache`] owned by `ComptimeServices`.
pub struct ComptimeJitEngine {
    mode: JitMode,
    cache: CodeCache,
    baseline_compiled: AtomicUsize,
    osr_compiled: AtomicUsize,
    specialized_loops: AtomicUsize,
    cache_full_fallbacks: AtomicUsize,
}

impl Default for ComptimeJitEngine {
    fn default() -> Self {
        Self::new(
            JitMode::from_env(),
            code_cache::default_max_code_bytes_from_env(),
        )
    }
}

impl ComptimeJitEngine {
    pub fn new(mode: JitMode, max_code_bytes: usize) -> Self {
        Self {
            mode,
            cache: CodeCache::new(max_code_bytes),
            baseline_compiled: AtomicUsize::new(0),
            osr_compiled: AtomicUsize::new(0),
            specialized_loops: AtomicUsize::new(0),
            cache_full_fallbacks: AtomicUsize::new(0),
        }
    }

    #[inline]
    pub fn mode(&self) -> JitMode {
        self.mode
    }

    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.mode.is_enabled()
    }

    #[inline]
    pub fn allows_osr(&self) -> bool {
        self.mode.allows_osr()
    }

    pub fn stats(&self) -> JitStats {
        JitStats {
            baseline_compiled: self.baseline_compiled.load(Ordering::Relaxed),
            osr_compiled: self.osr_compiled.load(Ordering::Relaxed),
            specialized_loops: self.specialized_loops.load(Ordering::Relaxed),
            code_cache_used_bytes: self.cache.used_bytes(),
            code_cache_max_bytes: self.cache.max_bytes(),
            code_cache_full_fallbacks: self.cache_full_fallbacks.load(Ordering::Relaxed),
        }
    }

    /// Get or compile the Stage 2A Baseline native artifact for `bc`.
    /// Returns `None` on unsupported platform, `JitMode::Off`, or `CodeCacheFull` (graceful fallback).
    pub fn get_or_compile_baseline(&self, bc: &ComptimeBc) -> Option<Arc<CompiledNativeFn>> {
        if !self.mode.is_enabled() {
            return None;
        }
        if let Some(existing) = bc.native.get() {
            return existing.clone();
        }
        #[cfg(all(target_arch = "x86_64", any(unix, windows)))]
        {
            let compiled = match tier1::compile_baseline(bc) {
                Ok(emitted) => match self.cache.allocate(&emitted.bytes) {
                    Ok(buffer) => {
                        self.baseline_compiled.fetch_add(1, Ordering::Relaxed);
                        Some(Arc::new(CompiledNativeFn {
                            buffer,
                            pc_offsets: emitted.pc_offsets,
                            is_osr: false,
                            specialized_loops: 0,
                        }))
                    }
                    Err(JitError::CodeCacheFull { .. }) => {
                        self.cache_full_fallbacks.fetch_add(1, Ordering::Relaxed);
                        None
                    }
                    Err(_) => None,
                },
                Err(_) => None,
            };
            let _ = bc.native.set(compiled);
            bc.native.get().and_then(|o| o.clone())
        }
        #[cfg(not(all(target_arch = "x86_64", any(unix, windows))))]
        {
            let _ = bc;
            None
        }
    }

    /// Get or compile the Stage 2B Natural-Loop OSR native artifact for `bc`.
    /// Returns `None` if no eligible scalar loop exists, `JitMode` disables OSR, or `CodeCacheFull`.
    pub fn get_or_compile_osr(&self, bc: &ComptimeBc) -> Option<Arc<CompiledNativeFn>> {
        if !self.mode.allows_osr() {
            return None;
        }
        if let Some(existing) = bc.native_osr.get() {
            return existing.clone();
        }
        #[cfg(all(target_arch = "x86_64", any(unix, windows)))]
        {
            let compiled = match tier2::compile_osr(bc) {
                Ok(emitted) => match self.cache.allocate(&emitted.bytes) {
                    Ok(buffer) => {
                        self.osr_compiled.fetch_add(1, Ordering::Relaxed);
                        self.specialized_loops
                            .fetch_add(emitted.specialized_loops, Ordering::Relaxed);
                        Some(Arc::new(CompiledNativeFn {
                            buffer,
                            pc_offsets: emitted.pc_offsets,
                            is_osr: true,
                            specialized_loops: emitted.specialized_loops,
                        }))
                    }
                    Err(JitError::CodeCacheFull { .. }) => {
                        self.cache_full_fallbacks.fetch_add(1, Ordering::Relaxed);
                        None
                    }
                    Err(_) => None,
                },
                Err(_) => None,
            };
            let _ = bc.native_osr.set(compiled);
            bc.native_osr.get().and_then(|o| o.clone())
        }
        #[cfg(not(all(target_arch = "x86_64", any(unix, windows))))]
        {
            let _ = bc;
            None
        }
    }
}

/// Process-wide fallback JIT engine used when a standalone `ComptimeVm` runs without
/// `ComptimeServices` (e.g., direct unit tests).
pub(crate) fn global_default_jit_engine() -> &'static ComptimeJitEngine {
    static GLOBAL: std::sync::OnceLock<ComptimeJitEngine> = std::sync::OnceLock::new();
    GLOBAL.get_or_init(ComptimeJitEngine::default)
}

#[cfg(all(target_arch = "x86_64", any(unix, windows)))]
pub(crate) struct EmittedNativeCode {
    pub bytes: Vec<u8>,
    pub pc_offsets: Box<[u32]>,
    pub specialized_loops: usize,
}

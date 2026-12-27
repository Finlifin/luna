//! Self-contained FCU pooled-stack delimited continuation runtime (Stage 5C-1B).
//!
//! Design & literature foundations:
//! - Algebraic effect handlers (G. Plotkin & M. Pretnar, ESOP 2009), generalized
//!   evidence passing (N. Xie & D. Leijen, ICFP 2020 / ICFP 2021; Koka, Apache-2.0),
//!   and multi-prompt pooled-stack delimited control (D. Leijen, `libmprompt`, MIT).
//!
//! Emits the entire continuation runtime support module directly via [`fcu_iir::LlvmBuilderSink`]
//! / [`super::llvm_capi_builder::LlvmCapiBuilderSink`] (LLVM 21 C-API) into a dedicated,
//! content-addressed, cached `.flobj` CGU (`flurry_cont_rt`) with:
//! - ZERO dependency on legacy `compiler/nir`, `compiler/iir`, or `host/llvm.rs`;
//! - ZERO textual `.ll` IR generation or `LLVMParseIRInContext` parsing;
//! - POSIX `mmap` + `mprotect(PROT_NONE)` guard pages and a 16-slot thread-local stack pool;
//! - Optional custom stack pool vtable dispatch (`{ acquire, release, ctx }`) and OOM failure
//!   sentinel (`inttoptr 1`) without trapping;
//! - PIC-safe `flurry_ctx_switch` & `flurry_ctx_trampoline` target assembly for `x86_64` (preserving
//!   callee-saved GPRs + MXCSR + x87 FCW) and `aarch64` (preserving callee-saved GPRs/FPRs + FPCR);
//! - Multi-stack nested capturing boundary routing, single-shot resumption, implicit/explicit
//!   cancellation unwinding along the hidden abort channel (including multi-boundary ancestor abort
//!   propagation), C-frame crossing detection with abort trap, and origin thread ID tracking.

use body_ir::IntegerOp;
use fcu::{CguId, Fcu, ModuleId, PackageId};
use fcu_iir::{
    COMPILER_CODEGEN_ABI_VERSION, CallConv, CguArtifactKind, CguCacheKey, CguDiskCache, CguKind,
    IirUnit, LlvmBuilderSink, LlvmCmpPred, LlvmFnId, LlvmTypeDesc, LlvmTypeId, LlvmValId, LtoMode,
    OptimizationLevel as FcuOptLevel,
};
use flurry_hash::Sha256;

use super::fcu_codegen::CompiledCguArtifact;
use super::llvm_capi_builder::{LlvmBuilderEngine, LlvmBuilderOptions, LlvmCapiBuilderSink};
use super::tools::{ArtifactKind, TargetLayout, TargetTripleInfo, validate_artifact_bytes};

/// Bump whenever the continuation runtime ABI or emitted IR changes so cached `.flobj`s refresh.
const CONTINUATION_RUNTIME_ABI_VERSION: u32 = 11;

/// Default pooled stack usable size (256 KiB).
const DEFAULT_STACK_BYTES: u64 = 262_144;

/// Bounded pooled stack usable size (64 KiB).
const BOUNDED_STACK_BYTES: u64 = 65_536;

/// Maximum number of default-sized stacks cached in the thread-local free list.
const TLS_POOL_MAX_CACHED: u64 = 16;

// LLVM LLVMAtomicOrdering codes.
const ATOMIC_ACQUIRE: u32 = 4;

const ATOMIC_RELEASE: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContinuationTargetArch {
    X86_64,
    AArch64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContinuationTargetSpec {
    pub arch: ContinuationTargetArch,
    pub is_windows: bool,
    pub is_darwin: bool,
    pub is_darwin_or_bsd: bool,
    pub mmap_anon_flags: u64,
    /// Nominal target page size for planning only. POSIX code queries the running OS;
    /// Win64 x86_64 uses the architectural 4 KiB guard page size.
    pub guard_bytes: u64,
}

impl ContinuationTargetSpec {
    pub fn from_triple(target_triple: &str) -> Result<Self, String> {
        let info = TargetTripleInfo::parse(target_triple);
        let arch = match info.arch {
            "x86_64" | "amd64" => ContinuationTargetArch::X86_64,
            "aarch64" | "aarch64_be" | "arm64" => ContinuationTargetArch::AArch64,
            other => {
                return Err(format!(
                    "FCU pooled-stack capturing continuations require x86_64 or aarch64 target, got {other:?}"
                ));
            }
        };
        if info.is_windows {
            if arch != ContinuationTargetArch::X86_64 {
                return Err(format!(
                    "FCU pooled-stack capturing continuations on Windows currently support x86_64 Win64 ABI only, got {target_triple:?}"
                ));
            }
            return Ok(Self {
                arch,
                is_windows: true,
                is_darwin: false,
                is_darwin_or_bsd: false,
                mmap_anon_flags: 0,
                guard_bytes: 4_096,
            });
        }
        let is_darwin = info.is_darwin
            || target_triple
                .split('-')
                .skip(1)
                .any(|part| part.to_ascii_lowercase().starts_with("ios"));
        let is_darwin_or_bsd = is_darwin
            || target_triple.contains("freebsd")
            || target_triple.contains("netbsd")
            || target_triple.contains("openbsd");
        // MAP_PRIVATE | MAP_ANONYMOUS: 0x02 | 0x20 = 34 on Linux; 0x02 | 0x1000 = 4098 on Darwin/BSD.
        let mmap_anon_flags = if is_darwin_or_bsd { 4098 } else { 34 };
        // Apple Silicon uses 16 KiB pages; x86_64/Linux uses 4 KiB pages.
        let guard_bytes = if is_darwin && arch == ContinuationTargetArch::AArch64 {
            16_384
        } else {
            4_096
        };
        Ok(Self {
            arch,
            is_windows: false,
            is_darwin,
            is_darwin_or_bsd,
            mmap_anon_flags,
            guard_bytes,
        })
    }

    pub fn context_switch_asm(self) -> &'static str {
        match (self.arch, self.is_windows, self.is_darwin) {
            (ContinuationTargetArch::X86_64, true, _) => X86_64_WIN64_CTX_SWITCH_ASM,
            (ContinuationTargetArch::X86_64, false, false) => X86_64_ELF_CTX_SWITCH_ASM,
            (ContinuationTargetArch::X86_64, false, true) => X86_64_MACHO_CTX_SWITCH_ASM,
            (ContinuationTargetArch::AArch64, _, false) => AARCH64_ELF_CTX_SWITCH_ASM,
            (ContinuationTargetArch::AArch64, _, true) => AARCH64_MACHO_CTX_SWITCH_ASM,
        }
    }
}

/// Microsoft x64 (Win64) COFF context-switch and initial trampoline.
///
/// Arguments: `rcx = out_save_sp`, `rdx = new_sp`, `r8 = transfer_val`; returns in `rax`.
/// Preserves all Win64 callee-saved GPRs (`rbp`, `rbx`, `rdi`, `rsi`, `r12`..`r15`),
/// all 10 callee-saved XMM registers (`xmm6`..`xmm15`), `MXCSR`, and `x87 FCW`.
const X86_64_WIN64_CTX_SWITCH_ASM: &str = r#"
.text
.p2align 4
.globl flurry_ctx_switch
flurry_ctx_switch:
  push %rbp
  push %rbx
  push %rdi
  push %rsi
  push %r12
  push %r13
  push %r14
  push %r15
  sub $168, %rsp
  stmxcsr (%rsp)
  fnstcw 4(%rsp)
  movups %xmm6, 8(%rsp)
  movups %xmm7, 24(%rsp)
  movups %xmm8, 40(%rsp)
  movups %xmm9, 56(%rsp)
  movups %xmm10, 72(%rsp)
  movups %xmm11, 88(%rsp)
  movups %xmm12, 104(%rsp)
  movups %xmm13, 120(%rsp)
  movups %xmm14, 136(%rsp)
  movups %xmm15, 152(%rsp)
  mov %rsp, (%rcx)
  mov %rdx, %rsp
  mov %r8, %rax
  movups 152(%rsp), %xmm15
  movups 136(%rsp), %xmm14
  movups 120(%rsp), %xmm13
  movups 104(%rsp), %xmm12
  movups 88(%rsp), %xmm11
  movups 72(%rsp), %xmm10
  movups 56(%rsp), %xmm9
  movups 40(%rsp), %xmm8
  movups 24(%rsp), %xmm7
  movups 8(%rsp), %xmm6
  fldcw 4(%rsp)
  ldmxcsr (%rsp)
  add $168, %rsp
  pop %r15
  pop %r14
  pop %r13
  pop %r12
  pop %rsi
  pop %rdi
  pop %rbx
  pop %rbp
  ret

.p2align 4
.globl flurry_ctx_trampoline
flurry_ctx_trampoline:
  mov %rax, %rcx
  jmp *%r12
"#;

const X86_64_ELF_CTX_SWITCH_ASM: &str = r#"
.text
.p2align 4
.globl flurry_ctx_switch
.type flurry_ctx_switch, @function
flurry_ctx_switch:
  push %rbp
  push %rbx
  push %r12
  push %r13
  push %r14
  push %r15
  sub $8, %rsp
  stmxcsr (%rsp)
  fnstcw 4(%rsp)
  mov %rsp, (%rdi)
  mov %rsi, %rsp
  mov %rdx, %rax
  fldcw 4(%rsp)
  ldmxcsr (%rsp)
  add $8, %rsp
  pop %r15
  pop %r14
  pop %r13
  pop %r12
  pop %rbx
  pop %rbp
  ret
.size flurry_ctx_switch, .-flurry_ctx_switch

.p2align 4
.globl flurry_ctx_trampoline
.type flurry_ctx_trampoline, @function
flurry_ctx_trampoline:
  mov %rax, %rdi
  jmp *%r12
.size flurry_ctx_trampoline, .-flurry_ctx_trampoline

.section .note.GNU-stack,"",@progbits
"#;

const X86_64_MACHO_CTX_SWITCH_ASM: &str = r#"
.text
.p2align 4
.globl _flurry_ctx_switch
_flurry_ctx_switch:
  push %rbp
  push %rbx
  push %r12
  push %r13
  push %r14
  push %r15
  sub $8, %rsp
  stmxcsr (%rsp)
  fnstcw 4(%rsp)
  mov %rsp, (%rdi)
  mov %rsi, %rsp
  mov %rdx, %rax
  fldcw 4(%rsp)
  ldmxcsr (%rsp)
  add $8, %rsp
  pop %r15
  pop %r14
  pop %r13
  pop %r12
  pop %rbx
  pop %rbp
  ret

.p2align 4
.globl _flurry_ctx_trampoline
_flurry_ctx_trampoline:
  mov %rax, %rdi
  jmp *%r12
"#;

const AARCH64_ELF_CTX_SWITCH_ASM: &str = r#"
.text
.p2align 4
.globl flurry_ctx_switch
.type flurry_ctx_switch, @function
flurry_ctx_switch:
  sub sp, sp, #176
  stp x19, x20, [sp, #0]
  stp x21, x22, [sp, #16]
  stp x23, x24, [sp, #32]
  stp x25, x26, [sp, #48]
  stp x27, x28, [sp, #64]
  stp x29, x30, [sp, #80]
  stp d8, d9, [sp, #96]
  stp d10, d11, [sp, #112]
  stp d12, d13, [sp, #128]
  stp d14, d15, [sp, #144]
  mrs x3, fpcr
  str x3, [sp, #160]
  mov x3, sp
  str x3, [x0]
  mov sp, x1
  ldr x3, [sp, #160]
  msr fpcr, x3
  ldp d14, d15, [sp, #144]
  ldp d12, d13, [sp, #128]
  ldp d10, d11, [sp, #112]
  ldp d8, d9, [sp, #96]
  ldp x29, x30, [sp, #80]
  ldp x27, x28, [sp, #64]
  ldp x25, x26, [sp, #48]
  ldp x23, x24, [sp, #32]
  ldp x21, x22, [sp, #16]
  ldp x19, x20, [sp, #0]
  add sp, sp, #176
  mov x0, x2
  ret
.size flurry_ctx_switch, .-flurry_ctx_switch

.p2align 4
.globl flurry_ctx_trampoline
.type flurry_ctx_trampoline, @function
flurry_ctx_trampoline:
  br x19
.size flurry_ctx_trampoline, .-flurry_ctx_trampoline

.section .note.GNU-stack,"",@progbits
"#;

const AARCH64_MACHO_CTX_SWITCH_ASM: &str = r#"
.text
.p2align 4
.globl _flurry_ctx_switch
_flurry_ctx_switch:
  sub sp, sp, #176
  stp x19, x20, [sp, #0]
  stp x21, x22, [sp, #16]
  stp x23, x24, [sp, #32]
  stp x25, x26, [sp, #48]
  stp x27, x28, [sp, #64]
  stp x29, x30, [sp, #80]
  stp d8, d9, [sp, #96]
  stp d10, d11, [sp, #112]
  stp d12, d13, [sp, #128]
  stp d14, d15, [sp, #144]
  mrs x3, fpcr
  str x3, [sp, #160]
  mov x3, sp
  str x3, [x0]
  mov sp, x1
  ldr x3, [sp, #160]
  msr fpcr, x3
  ldp d14, d15, [sp, #144]
  ldp d12, d13, [sp, #128]
  ldp d10, d11, [sp, #112]
  ldp d8, d9, [sp, #96]
  ldp x29, x30, [sp, #80]
  ldp x27, x28, [sp, #64]
  ldp x25, x26, [sp, #48]
  ldp x23, x24, [sp, #32]
  ldp x21, x22, [sp, #16]
  ldp x19, x20, [sp, #0]
  add sp, sp, #176
  mov x0, x2
  ret

.p2align 4
.globl _flurry_ctx_trampoline
_flurry_ctx_trampoline:
  br x19
"#;

/// Returns `true` iff any compiled `IirUnit` in `all_units` requires the pooled-stack
/// capturing delimited continuation runtime.
///
/// Pure functions, error-result functions, and `Direct`/`DirectPassing` effects return `false`
/// so they incur zero runtime compilation or linking overhead.
pub fn any_unit_uses_capturing_continuations(fcu: &Fcu, all_units: &[IirUnit]) -> bool {
    all_units
        .iter()
        .any(|u| u.uses_capturing_continuations(fcu))
}

/// Compute the deterministic content-addressed cache key for the continuation runtime CGU.
pub fn continuation_runtime_cache_key(
    llvm_major_version: u16,
    target: &TargetLayout,
    cpu: Option<&str>,
    attrs: Option<&str>,
    opt_level: FcuOptLevel,
) -> CguCacheKey {
    let mut h = Sha256::new();
    h.update(b"FLURRY_CONT_RUNTIME_CGU_V1");
    h.update_u32(COMPILER_CODEGEN_ABI_VERSION);
    h.update_u32(CONTINUATION_RUNTIME_ABI_VERSION);
    h.update_u32(llvm_major_version as u32);
    h.update_str(&target.triple);
    h.update_str(cpu.unwrap_or("generic"));
    h.update_str(attrs.unwrap_or(""));
    h.update_u32(target.pointer_bits);
    h.update_u8(opt_level as u8);
    CguCacheKey(h.finalize())
}

/// Compile or fetch from `disk_cache` the dedicated `.flobj` CGU providing the FCU pooled-stack
/// delimited continuation runtime.
#[allow(clippy::too_many_arguments)]
pub fn compile_continuation_runtime_cgu(
    engine: &'static LlvmBuilderEngine,
    target: &TargetLayout,
    cpu: Option<String>,
    attrs: Option<String>,
    opt_level: FcuOptLevel,
    verify_module: bool,
    disk_cache: &CguDiskCache,
    cgu_id: CguId,
) -> Result<CompiledCguArtifact, String> {
    let cache_key = continuation_runtime_cache_key(
        engine.llvm_major_version(),
        target,
        cpu.as_deref(),
        attrs.as_deref(),
        opt_level,
    );
    let kind = CguKind::LibraryModule {
        pkg: PackageId(0),
        module: ModuleId(u32::MAX),
        shard: 0,
    };
    let artifact_kind = CguArtifactKind::Flobj;

    if let Some(cached_path) = disk_cache.lookup(cache_key, artifact_kind)
        && let Ok(bytes) = std::fs::read(&cached_path)
        && validate_artifact_bytes(
            &bytes,
            "cached continuation runtime CGU",
            ArtifactKind::NativeObject,
        )
        .is_ok()
    {
        return Ok(CompiledCguArtifact {
            cgu_id,
            name: "flurry_cont_rt".to_string(),
            kind,
            artifact_kind,
            cache_key,
            path: cached_path,
            cache_hit: true,
            byte_len: bytes.len(),
        });
    }

    let mut builder_opts = LlvmBuilderOptions::new(target.clone(), opt_level, LtoMode::None)
        .with_cpu_and_attrs(cpu, attrs);
    builder_opts.verify_module = verify_module;

    let mut sink = LlvmCapiBuilderSink::new(engine, builder_opts);
    emit_continuation_runtime_into_sink(&mut sink, &target.triple)?;
    let bytes = sink
        .emit_artifact(artifact_kind)
        .map_err(|e| format!("continuation runtime CGU LLVM-C emission failed: {e}"))?;

    let path = disk_cache
        .write_atomic(cache_key, artifact_kind, &bytes)
        .map_err(|e| format!("failed to cache continuation runtime CGU: {e}"))?;

    Ok(CompiledCguArtifact {
        cgu_id,
        name: "flurry_cont_rt".to_string(),
        kind,
        artifact_kind,
        cache_key,
        path,
        cache_hit: false,
        byte_len: bytes.len(),
    })
}

/// Emit the complete FCU pooled-stack delimited continuation runtime into any [`LlvmBuilderSink`]
/// using direct LLVM-C builder operations (ZERO textual `.ll` IR!).
pub fn emit_continuation_runtime_into_sink<S: LlvmBuilderSink>(
    sink: &mut S,
    target_triple: &str,
) -> Result<(), String> {
    let spec = ContinuationTargetSpec::from_triple(target_triple)?;
    sink.begin_module("flurry_cont_rt", target_triple);
    sink.append_module_inline_asm(spec.context_switch_asm());

    let mut rt = RuntimeBuilder::new(sink, spec);
    rt.emit_all();

    sink.end_module();
    Ok(())
}

// ── Direct LLVM-C IRBuilder Runtime Emitter ──────────────────────────────────

struct RuntimeTypes {
    void_ty: LlvmTypeId,
    i1_ty: LlvmTypeId,
    i8_ty: LlvmTypeId,
    i16_ty: LlvmTypeId,
    i32_ty: LlvmTypeId,
    i64_ty: LlvmTypeId,
    ptr_ty: LlvmTypeId,
    task_ty: LlvmTypeId,
    pool_ty: LlvmTypeId,
    pair_ty: LlvmTypeId,
    ctx_ty: LlvmTypeId,
    ev_ty: LlvmTypeId,
    anc_link_ty: LlvmTypeId,
    drop_node_ty: LlvmTypeId,
    cont_ty: LlvmTypeId,
}

/// Read-only target constants. Page size is a runtime property.
struct RuntimeGlobals {
    mmap_anon_flags: LlvmValId,
}

enum OsMemExterns {
    Posix {
        getpagesize_fn: LlvmFnId,
        mmap_fn: LlvmFnId,
        mprotect_fn: LlvmFnId,
        munmap_fn: LlvmFnId,
    },
    Win64 {
        virtual_alloc_fn: LlvmFnId,
        virtual_protect_fn: LlvmFnId,
        virtual_free_fn: LlvmFnId,
    },
}

struct RuntimeExterns {
    os_mem: OsMemExterns,
    malloc_fn: LlvmFnId,
    free_fn: LlvmFnId,
    ctx_switch_fn: LlvmFnId,
    ctx_trampoline_fn: LlvmFnId,
}

struct RuntimeFns {
    task_init: LlvmFnId,
    task_cancel: LlvmFnId,
    task_poll: LlvmFnId,
    task_pool: LlvmFnId,
    ctx_init: LlvmFnId,
    ctx_destroy: LlvmFnId,
    ctx_root: LlvmFnId,
    ev_push: LlvmFnId,
    ev_pop: LlvmFnId,
    ev_lookup: LlvmFnId,
    ev_set_disabled: LlvmFnId,
    ev_capture_slice: LlvmFnId,
    ev_swap_ancestor: LlvmFnId,
    swap_pool: LlvmFnId,
    is_aborting: LlvmFnId,
    set_direct_abort: LlvmFnId,
    is_direct_aborting: LlvmFnId,
    c_frame_enter: LlvmFnId,
    c_frame_exit: LlvmFnId,
    c_barrier_push: LlvmFnId,
    c_barrier_pop: LlvmFnId,
    osdc_unwind: LlvmFnId,
    abort_enter: LlvmFnId,
    init_frame: LlvmFnId,
    stack_acquire_ctx: LlvmFnId,
    stack_acquire: LlvmFnId,
    stack_release_ctx: LlvmFnId,
    stack_release: LlvmFnId,
    rebind_cont: LlvmFnId,
    cont_entry: LlvmFnId,
    owns_handler: LlvmFnId,
    cont_suspend: LlvmFnId,
    cont_free: LlvmFnId,
    drop_on_root: LlvmFnId,
    dispatch_loop: LlvmFnId,
    cap_run_sized: LlvmFnId,
    cap_run_with_handlers: LlvmFnId,
    cap_run_bounded: LlvmFnId,
    cap_run: LlvmFnId,
    resume_raw: LlvmFnId,
    abort: LlvmFnId,
    crosses_c_frame: LlvmFnId,
    origin_thread_id: LlvmFnId,
}

// `%flurry.ctx` field indices (11 fields, Zero-TLS execution context).
const C_ROOT: u32 = 0;

const C_ACTIVE_CONT: u32 = 1;

const C_EV_HEAD: u32 = 2;

const C_STACK_POOL: u32 = 3;

const C_FREE_STACKS: u32 = 4;

const C_FREE_COUNT: u32 = 5;

const C_C_FRAME_DEPTH: u32 = 6;

const C_ABORT_PENDING: u32 = 7;

const C_DIRECT_ABORT: u32 = 8;

const C_STATE_FLAGS: u32 = 9;

const C_DROP_HEAD: u32 = 10;

const C_ANCESTOR_EV: u32 = 11;

// `%flurry.anc_link` field indices (24-byte immutable ancestor handler slice link).
const A_CONT: u32 = 0;

const A_HEAD: u32 = 1;

const A_PARENT: u32 = 2;

// `%flurry.ev` field indices (5 fields, stack-allocated evidence chain node).
const E_PREV: u32 = 0;

const E_OP_KEY: u32 = 1;

const E_FN_PTR: u32 = 2;

const E_ENV_PTR: u32 = 3;

const E_DISABLED: u32 = 4;

// `%flurry.drop_node` field indices (32-byte intrusive OSDCU drop-chain node).
const D_PREV: u32 = 0;

const D_THUNK: u32 = 1;

const D_FRAME_PTR: u32 = 2;

const D_LIVE_STATE: u32 = 3;

const D_KIND_FLAGS: u32 = 4;

// OSDCU DropNode `kind_flags` values (0 = normal, 1 = boundary sentinel, 2 = C barrier).
const DROP_KIND_BOUNDARY: u64 = 1;

const DROP_KIND_C_BARRIER: u64 = 2;

// `%flurry.ctx` `state_flags` bitmasks.
const STATE_UNWINDING_CANCEL: u64 = 1 << 1;

const STATE_UNWINDING_ABORT: u64 = 1 << 2;

// `%flurry.cont` field indices (35 fields total).
const F_SAVED_SP: u32 = 0;

const F_STACK_BASE: u32 = 1;

const F_STACK_BYTES: u32 = 2;

const F_CALLER_SP: u32 = 3;

const F_POOL: u32 = 4;

const F_STATUS: u32 = 5;

const F_HANDLER_FN: u32 = 6;

const F_HANDLER_ENV: u32 = 7;

const F_ARGS_PTR: u32 = 8;

const F_Y_PTR: u32 = 9;

const F_Y_BYTES: u32 = 10;

const F_B_STORAGE: u32 = 11;

const F_B_BYTES: u32 = 12;

const F_CTRL: u32 = 13;

const F_ENTRY_FN: u32 = 14;

const F_ENTRY_ENV: u32 = 15;

const F_CROSSED_C: u32 = 16;

const F_START_C_DEPTH: u32 = 17;

const F_ORIGIN_TID: u32 = 18;

const F_INNER_CTX: u32 = 19;

const F_PARENT: u32 = 20;

const F_OWN_HANDLERS: u32 = 21;

const F_OWN_COUNT: u32 = 22;

const F_RESUME_ACTIVE: u32 = 23;

const F_EV_TAIL: u32 = 24;

const F_SAVED_EV_HEAD: u32 = 25;

const F_ORIGIN_ROOT: u32 = 26;

const F_BOUNDARY_NODE: u32 = 27;

const F_SAVED_DROP_HEAD: u32 = 28;

const F_POOL_VTABLE: u32 = 29;

// Three opaque words owned by the paired Flurry acquire/release callbacks.
const F_POOL_RECEIPT: u32 = 30;

// A synchronous request borrows its slot from S until the direct switch
// back. These fields never overlap user suspension or pool state.
const F_SYNC_GLUE: u32 = 33;

const F_SYNC_SLOT: u32 = 34;

// Continuation status values.
const STATUS_RUNNING: u64 = 0;

const STATUS_SUSPENDED: u64 = 1;

const STATUS_COMPLETED: u64 = 2;

const STATUS_UNWIND_PANIC: u64 = 3;

const STATUS_ABORTING: u64 = 4;

const STATUS_SYNC_DROP: u64 = 5;

struct RuntimeBuilder<'a, S: LlvmBuilderSink> {
    sink: &'a mut S,
    spec: ContinuationTargetSpec,
    t: RuntimeTypes,
    g: RuntimeGlobals,
    ext: RuntimeExterns,
    fns: RuntimeFns,
}

impl<'a, S: LlvmBuilderSink> RuntimeBuilder<'a, S> {
    fn new(sink: &'a mut S, spec: ContinuationTargetSpec) -> Self {
        let void_ty = sink.define_type(LlvmTypeDesc::Void);
        let i1_ty = sink.define_type(LlvmTypeDesc::Int(1));
        let i8_ty = sink.define_type(LlvmTypeDesc::Int(8));
        let i16_ty = sink.define_type(LlvmTypeDesc::Int(16));
        let i32_ty = sink.define_type(LlvmTypeDesc::Int(32));
        let i64_ty = sink.define_type(LlvmTypeDesc::Int(64));
        let ptr_ty = sink.define_type(LlvmTypeDesc::Ptr);

        let task_ty = sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![i8_ty, ptr_ty],
            packed: false,
        });
        let pool_ty = sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![ptr_ty, ptr_ty, ptr_ty],
            packed: false,
        });
        let pair_ty = sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![ptr_ty, ptr_ty],
            packed: false,
        });
        let ctx_ty = sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![
                ptr_ty, // 0: root
                ptr_ty, // 1: active_cont
                ptr_ty, // 2: ev_head
                ptr_ty, // 3: stack_pool
                ptr_ty, // 4: free_stacks
                i64_ty, // 5: free_count
                i64_ty, // 6: c_frame_depth
                i8_ty,  // 7: abort_pending
                i8_ty,  // 8: direct_abort
                i32_ty, // 9: state_flags
                ptr_ty, // 10: drop_head
                ptr_ty, // 11: ancestor_ev (O(1) immutable ancestor handler snapshot chain)
            ],
            packed: false,
        });
        let ev_ty = sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![
                ptr_ty, // 0: prev
                i64_ty, // 1: op_key
                ptr_ty, // 2: fn_ptr
                ptr_ty, // 3: env_ptr
                i8_ty,  // 4: disabled
            ],
            packed: false,
        });
        let anc_link_ty = sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![
                ptr_ty, // 0: cont_ptr
                ptr_ty, // 1: ev_head
                ptr_ty, // 2: parent
            ],
            packed: false,
        });
        let drop_node_ty = sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![
                ptr_ty, // 0: prev
                ptr_ty, // 1: thunk (coldcc fn(*u8, u32, *TaskContext))
                ptr_ty, // 2: frame_ptr
                i32_ty, // 3: live_state
                i32_ty, // 4: kind_flags (0 = normal, 1 = boundary, 2 = C barrier)
            ],
            packed: false,
        });
        let cont_ty = sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![
                ptr_ty,       // 0: saved_sp
                ptr_ty,       // 1: stack_base
                i64_ty,       // 2: stack_bytes
                ptr_ty,       // 3: caller_sp
                ptr_ty,       // 4: pool
                i32_ty,       // 5: status
                ptr_ty,       // 6: handler_fn
                ptr_ty,       // 7: handler_env
                ptr_ty,       // 8: args_ptr
                ptr_ty,       // 9: y_ptr
                i64_ty,       // 10: y_bytes
                ptr_ty,       // 11: b_storage
                i64_ty,       // 12: b_bytes
                ptr_ty,       // 13: ctrl
                ptr_ty,       // 14: entry_fn
                ptr_ty,       // 15: entry_env
                i8_ty,        // 16: crossed_c
                i64_ty,       // 17: start_c_depth
                i64_ty,       // 18: origin_tid
                ctx_ty,       // 19: inner_ctx
                ptr_ty,       // 20: parent
                ptr_ty,       // 21: own_handlers
                i64_ty,       // 22: own_count
                ptr_ty,       // 23: resume_active
                ptr_ty,       // 24: ev_tail
                ptr_ty,       // 25: saved_ev_head
                ptr_ty,       // 26: origin_root
                drop_node_ty, // 27: boundary_node (OSDCU sentinel)
                ptr_ty,       // 28: saved_drop_head
                pool_ty,      // 29: value-copied pool prefix
                i64_ty,       // 30..32: StackPoolReceipt (LP64 targets only)
                i64_ty,
                i64_ty,
                ptr_ty, // 33: synchronous Drop glue
                ptr_ty, // 34: synchronous Drop slot
            ],
            packed: false,
        });

        let flags_c = sink.const_int(i32_ty, spec.mmap_anon_flags, false);

        // ZERO TLS globals: only read-only target constants!
        let g = RuntimeGlobals {
            mmap_anon_flags: sink.define_internal_const_global(
                "flurry_mmap_anon_flags",
                i32_ty,
                flags_c,
            ),
        };

        let os_mem = if spec.is_windows {
            OsMemExterns::Win64 {
                virtual_alloc_fn: sink.declare_external_fn(
                    "VirtualAlloc",
                    CallConv::C,
                    &[ptr_ty, i64_ty, i32_ty, i32_ty],
                    ptr_ty,
                ),
                virtual_protect_fn: sink.declare_external_fn(
                    "VirtualProtect",
                    CallConv::C,
                    &[ptr_ty, i64_ty, i32_ty, ptr_ty],
                    i32_ty,
                ),
                virtual_free_fn: sink.declare_external_fn(
                    "VirtualFree",
                    CallConv::C,
                    &[ptr_ty, i64_ty, i32_ty],
                    i32_ty,
                ),
            }
        } else {
            OsMemExterns::Posix {
                getpagesize_fn: sink.declare_external_fn("getpagesize", CallConv::C, &[], i32_ty),
                mmap_fn: sink.declare_external_fn(
                    "mmap",
                    CallConv::C,
                    &[ptr_ty, i64_ty, i32_ty, i32_ty, i32_ty, i64_ty],
                    ptr_ty,
                ),
                mprotect_fn: sink.declare_external_fn(
                    "mprotect",
                    CallConv::C,
                    &[ptr_ty, i64_ty, i32_ty],
                    i32_ty,
                ),
                munmap_fn: sink.declare_external_fn(
                    "munmap",
                    CallConv::C,
                    &[ptr_ty, i64_ty],
                    i32_ty,
                ),
            }
        };

        let ext = RuntimeExterns {
            os_mem,
            malloc_fn: sink.declare_external_fn("malloc", CallConv::C, &[i64_ty], ptr_ty),
            free_fn: sink.declare_external_fn("free", CallConv::C, &[ptr_ty], void_ty),
            ctx_switch_fn: sink.declare_external_fn(
                "flurry_ctx_switch",
                CallConv::C,
                &[ptr_ty, ptr_ty, ptr_ty],
                ptr_ty,
            ),
            ctx_trampoline_fn: sink.declare_external_fn(
                "flurry_ctx_trampoline",
                CallConv::C,
                &[],
                void_ty,
            ),
        };

        // Pre-define all Zero-TLS runtime functions so cross-calls work cleanly in any order.
        let fns = RuntimeFns {
            task_init: sink.define_fn("flurry_task_init", CallConv::C, &[ptr_ty, ptr_ty], void_ty),
            task_cancel: sink.define_fn("flurry_task_cancel", CallConv::C, &[ptr_ty], void_ty),
            task_poll: sink.define_fn("flurry_task_poll", CallConv::C, &[ptr_ty], ptr_ty),
            task_pool: sink.define_fn("flurry_task_pool", CallConv::C, &[ptr_ty], ptr_ty),
            ctx_init: sink.define_fn("flurry_ctx_init", CallConv::C, &[ptr_ty, ptr_ty], void_ty),
            ctx_destroy: sink.define_fn("flurry_ctx_destroy", CallConv::C, &[ptr_ty], void_ty),
            ctx_root: sink.define_fn("flurry_ctx_root", CallConv::C, &[ptr_ty], ptr_ty),
            ev_push: sink.define_fn(
                "flurry_ev_push",
                CallConv::C,
                &[ptr_ty, ptr_ty, i64_ty, ptr_ty, ptr_ty],
                void_ty,
            ),
            ev_pop: sink.define_fn("flurry_ev_pop", CallConv::C, &[ptr_ty, ptr_ty], void_ty),
            ev_lookup: sink.define_fn(
                "flurry_ev_lookup",
                CallConv::C,
                &[ptr_ty, i64_ty, ptr_ty],
                ptr_ty,
            ),
            ev_set_disabled: sink.define_fn(
                "flurry_ev_set_disabled",
                CallConv::C,
                &[ptr_ty, i8_ty],
                i8_ty,
            ),
            ev_capture_slice: sink.define_fn(
                "flurry_ev_capture_slice",
                CallConv::C,
                &[ptr_ty, ptr_ty, ptr_ty],
                void_ty,
            ),
            ev_swap_ancestor: sink.define_fn(
                "flurry_ev_swap_ancestor",
                CallConv::C,
                &[ptr_ty, i64_ty],
                i64_ty,
            ),
            swap_pool: sink.define_fn(
                "flurry_cont_swap_pool",
                CallConv::C,
                &[ptr_ty, ptr_ty],
                ptr_ty,
            ),
            is_aborting: sink.define_fn("flurry_cont_is_aborting", CallConv::C, &[ptr_ty], i1_ty),
            set_direct_abort: sink.define_fn(
                "flurry_ctx_set_direct_abort",
                CallConv::C,
                &[ptr_ty, i8_ty],
                void_ty,
            ),
            is_direct_aborting: sink.define_fn(
                "flurry_ctx_is_direct_aborting",
                CallConv::C,
                &[ptr_ty],
                i1_ty,
            ),
            c_frame_enter: sink.define_fn("flurry_c_frame_enter", CallConv::C, &[ptr_ty], i64_ty),
            c_frame_exit: sink.define_fn(
                "flurry_c_frame_exit",
                CallConv::C,
                &[ptr_ty, i64_ty],
                void_ty,
            ),
            c_barrier_push: sink.define_fn(
                "flurry_c_barrier_push",
                CallConv::C,
                &[ptr_ty, ptr_ty],
                void_ty,
            ),
            c_barrier_pop: sink.define_fn(
                "flurry_c_barrier_pop",
                CallConv::C,
                &[ptr_ty, ptr_ty],
                void_ty,
            ),
            osdc_unwind: sink.define_fn(
                "flurry_osdc_unwind",
                CallConv::C,
                &[ptr_ty, ptr_ty, ptr_ty],
                void_ty,
            ),
            abort_enter: sink.define_fn(
                "flurry_abort_enter",
                CallConv::C,
                &[ptr_ty, ptr_ty],
                void_ty,
            ),
            init_frame: sink.define_fn(
                "flurry_cont_init_frame",
                CallConv::C,
                &[ptr_ty, i64_ty, ptr_ty],
                ptr_ty,
            ),
            stack_acquire_ctx: sink.define_fn(
                "flurry_stack_acquire_ctx",
                CallConv::C,
                &[ptr_ty, ptr_ty, i64_ty, ptr_ty],
                ptr_ty,
            ),
            stack_acquire: sink.define_fn(
                "flurry_stack_acquire",
                CallConv::C,
                &[ptr_ty, i64_ty, ptr_ty],
                ptr_ty,
            ),
            stack_release_ctx: sink.define_fn(
                "flurry_stack_release_ctx",
                CallConv::C,
                &[ptr_ty, ptr_ty, ptr_ty, i64_ty],
                void_ty,
            ),
            stack_release: sink.define_fn(
                "flurry_stack_release",
                CallConv::C,
                &[ptr_ty, ptr_ty, i64_ty],
                void_ty,
            ),
            rebind_cont: sink.define_fn(
                "flurry_cont_rebind_root",
                CallConv::C,
                &[ptr_ty, ptr_ty],
                void_ty,
            ),
            cont_entry: sink.define_fn("flurry_cont_entry", CallConv::C, &[ptr_ty], void_ty),
            owns_handler: sink.define_fn(
                "flurry_cont_owns_handler",
                CallConv::C,
                &[ptr_ty, ptr_ty, ptr_ty],
                i1_ty,
            ),
            cont_suspend: sink.define_fn(
                "flurry_cont_suspend",
                CallConv::C,
                &[ptr_ty, ptr_ty, ptr_ty, ptr_ty, ptr_ty, i64_ty],
                i8_ty,
            ),
            cont_free: sink.define_fn("flurry_cont_free", CallConv::C, &[ptr_ty, ptr_ty], void_ty),
            drop_on_root: sink.define_fn(
                "flurry_cont_drop_on_root",
                CallConv::C,
                &[ptr_ty, ptr_ty, ptr_ty],
                void_ty,
            ),
            dispatch_loop: sink.define_fn(
                "flurry_cont_dispatch_loop",
                CallConv::C,
                &[ptr_ty, ptr_ty, ptr_ty],
                ptr_ty,
            ),
            cap_run_sized: sink.define_fn(
                "flurry_cap_run_with_handlers_sized",
                CallConv::C,
                &[
                    ptr_ty, ptr_ty, ptr_ty, i64_ty, ptr_ty, i64_ty, ptr_ty, i64_ty,
                ],
                ptr_ty,
            ),
            cap_run_with_handlers: sink.define_fn(
                "flurry_cap_run_with_handlers",
                CallConv::C,
                &[ptr_ty, ptr_ty, ptr_ty, i64_ty, ptr_ty, i64_ty, ptr_ty],
                ptr_ty,
            ),
            cap_run_bounded: sink.define_fn(
                "flurry_cap_run_bounded_with_handlers",
                CallConv::C,
                &[ptr_ty, ptr_ty, ptr_ty, i64_ty, ptr_ty, i64_ty, ptr_ty],
                ptr_ty,
            ),
            cap_run: sink.define_fn(
                "flurry_cap_run",
                CallConv::C,
                &[ptr_ty, ptr_ty, ptr_ty, i64_ty, ptr_ty],
                ptr_ty,
            ),
            resume_raw: sink.define_fn(
                "flurry_cont_resume_raw",
                CallConv::C,
                &[ptr_ty, i64_ty, i64_ty, ptr_ty],
                i64_ty,
            ),
            abort: sink.define_fn("flurry_cont_abort", CallConv::C, &[ptr_ty, ptr_ty], void_ty),
            crosses_c_frame: sink.define_fn(
                "flurry_cont_crosses_c_frame",
                CallConv::C,
                &[ptr_ty],
                i1_ty,
            ),
            origin_thread_id: sink.define_fn(
                "flurry_cont_origin_thread_id",
                CallConv::C,
                &[ptr_ty],
                i64_ty,
            ),
        };

        Self {
            sink,
            spec,
            t: RuntimeTypes {
                void_ty,
                i1_ty,
                i8_ty,
                i16_ty,
                i32_ty,
                i64_ty,
                ptr_ty,
                task_ty,
                pool_ty,
                pair_ty,
                ctx_ty,
                ev_ty,
                anc_link_ty,
                drop_node_ty,
                cont_ty,
            },
            g,
            ext,
            fns,
        }
    }

    fn emit_all(&mut self) {
        self.emit_task_helpers();
        self.emit_osdc_helpers();
        self.emit_init_frame();
        self.emit_stack_acquire();
        self.emit_stack_release();
        self.emit_rebind_cont();
        self.emit_cont_entry();
        self.emit_owns_handler();
        self.emit_cont_suspend();
        self.emit_cont_free();
        self.emit_drop_on_root();
        self.emit_dispatch_loop();
        self.emit_cap_run_sized();
        self.emit_cap_run_wrappers();
        self.emit_resume_raw();
        self.emit_abort();
        self.emit_queries();
    }

    fn cont_field(&mut self, cont: LlvmValId, field: u32, name: &str) -> LlvmValId {
        self.sink
            .build_struct_gep(self.t.cont_ty, cont, field, name)
    }

    fn ctx_field(&mut self, ctx: LlvmValId, field: u32, name: &str) -> LlvmValId {
        self.sink.build_struct_gep(self.t.ctx_ty, ctx, field, name)
    }

    fn ev_field(&mut self, ev: LlvmValId, field: u32, name: &str) -> LlvmValId {
        self.sink.build_struct_gep(self.t.ev_ty, ev, field, name)
    }

    fn drop_field(&mut self, node: LlvmValId, field: u32, name: &str) -> LlvmValId {
        self.sink
            .build_struct_gep(self.t.drop_node_ty, node, field, name)
    }

    fn failure_ctrl_ptr(&mut self) -> LlvmValId {
        let one = self.sink.const_int(self.t.i64_ty, 1, false);
        self.sink.build_int_to_ptr(one, self.t.ptr_ty, "fail_ctrl")
    }

    // ── 1. Zero-TLS Context, Evidence & Task Helpers ─────────────────────────

    fn emit_task_helpers(&mut self) {
        // flurry_task_init(ptr %task, ptr %pool)
        {
            let f = self.fns.task_init;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let task = self.sink.fn_param(f, 0);
            let pool = self.sink.fn_param(f, 1);
            let owner = self.sink.build_struct_gep(self.t.task_ty, task, 1, "owner");
            self.sink.build_store_aligned(pool, owner, 8);
            let zero = self.sink.const_int(self.t.i8_ty, 0, false);
            self.sink.build_atomic_store(zero, task, ATOMIC_RELEASE, 1);
            self.sink.build_ret_void();
        }
        // flurry_task_cancel(ptr %task)
        {
            let f = self.fns.task_cancel;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let task = self.sink.fn_param(f, 0);
            let one = self.sink.const_int(self.t.i8_ty, 1, false);
            self.sink.build_atomic_store(one, task, ATOMIC_RELEASE, 1);
            self.sink.build_ret_void();
        }
        // flurry_task_poll(ptr %task) -> ptr
        {
            let f = self.fns.task_poll;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let task = self.sink.fn_param(f, 0);
            let flag = self
                .sink
                .build_atomic_load(self.t.i8_ty, task, ATOMIC_ACQUIRE, 1, "flag");
            let zero = self.sink.const_int(self.t.i8_ty, 0, false);
            let cancelled = self.sink.build_icmp(LlvmCmpPred::Ne, flag, zero, "cancel");
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let ctrl = self.sink.build_select(cancelled, task, null_p, "ctrl");
            self.sink.build_ret(ctrl);
        }
        // flurry_task_pool(ptr %task) -> ptr
        {
            let f = self.fns.task_pool;
            let entry = self.sink.append_block(f, "entry");
            let load_bb = self.sink.append_block(f, "load_pool");
            let null_bb = self.sink.append_block(f, "ret_null");
            self.sink.position_at_end(entry);
            let task = self.sink.fn_param(f, 0);
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let nonnull = self.sink.build_icmp(LlvmCmpPred::Ne, task, null_p, "nn");
            self.sink.build_cond_br(nonnull, load_bb, null_bb);
            self.sink.position_at_end(load_bb);
            let owner = self.sink.build_struct_gep(self.t.task_ty, task, 1, "owner");
            let pool = self
                .sink
                .build_load_aligned(self.t.ptr_ty, owner, 8, "pool");
            self.sink.build_ret(pool);
            self.sink.position_at_end(null_bb);
            self.sink.build_ret(null_p);
        }
        // flurry_ctx_init(ptr %ctx, ptr %opt_pool)
        {
            let f = self.fns.ctx_init;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let ctx = self.sink.fn_param(f, 0);
            let opt_pool = self.sink.fn_param(f, 1);
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let z64 = self.sink.const_int(self.t.i64_ty, 0, false);
            let z32 = self.sink.const_int(self.t.i32_ty, 0, false);
            let z8 = self.sink.const_int(self.t.i8_ty, 0, false);
            let p0 = self.ctx_field(ctx, C_ROOT, "c_root");
            self.sink.build_store_aligned(ctx, p0, 8);
            let p1 = self.ctx_field(ctx, C_ACTIVE_CONT, "c_act");
            self.sink.build_store_aligned(null_p, p1, 8);
            let p2 = self.ctx_field(ctx, C_EV_HEAD, "c_ev");
            self.sink.build_store_aligned(null_p, p2, 8);
            let p3 = self.ctx_field(ctx, C_STACK_POOL, "c_pool");
            self.sink.build_store_aligned(opt_pool, p3, 8);
            let p4 = self.ctx_field(ctx, C_FREE_STACKS, "c_free");
            self.sink.build_store_aligned(null_p, p4, 8);
            let p5 = self.ctx_field(ctx, C_FREE_COUNT, "c_fcnt");
            self.sink.build_store_aligned(z64, p5, 8);
            let p6 = self.ctx_field(ctx, C_C_FRAME_DEPTH, "c_cd");
            self.sink.build_store_aligned(z64, p6, 8);
            let p7 = self.ctx_field(ctx, C_ABORT_PENDING, "c_ab");
            self.sink.build_store_aligned(z8, p7, 1);
            let p8 = self.ctx_field(ctx, C_DIRECT_ABORT, "c_dab");
            self.sink.build_store_aligned(z8, p8, 1);
            let p9 = self.ctx_field(ctx, C_STATE_FLAGS, "c_sf");
            self.sink.build_store_aligned(z32, p9, 4);
            let p10 = self.ctx_field(ctx, C_DROP_HEAD, "c_dh");
            self.sink.build_store_aligned(null_p, p10, 8);
            let p11 = self.ctx_field(ctx, C_ANCESTOR_EV, "c_anc");
            self.sink.build_store_aligned(null_p, p11, 8);
            self.sink.build_ret_void();
        }
        // flurry_ctx_destroy(ptr %ctx): munmaps any default cached stacks owned by a root ctx.
        {
            let f = self.fns.ctx_destroy;
            let entry = self.sink.append_block(f, "entry");
            let loop_bb = self.sink.append_block(f, "drain_loop");
            let unmap_bb = self.sink.append_block(f, "unmap_one");
            let done_bb = self.sink.append_block(f, "done");
            let ctx = self.sink.fn_param(f, 0);
            self.sink.position_at_end(entry);
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let ctx_nn = self.sink.build_icmp(LlvmCmpPred::Ne, ctx, null_p, "nn");
            self.sink.build_cond_br(ctx_nn, loop_bb, done_bb);

            self.sink.position_at_end(loop_bb);
            let head_p = self.ctx_field(ctx, C_FREE_STACKS, "fh_p");
            let head = self.sink.build_load_aligned(self.t.ptr_ty, head_p, 8, "fh");
            let has_node = self.sink.build_icmp(LlvmCmpPred::Ne, head, null_p, "has");
            self.sink.build_cond_br(has_node, unmap_bb, done_bb);

            self.sink.position_at_end(unmap_bb);
            let next = self.sink.build_load_aligned(self.t.ptr_ty, head, 8, "next");
            self.sink.build_store_aligned(next, head_p, 8);
            let guard = self.stack_guard_bytes();
            let zero64 = self.sink.const_int(self.t.i64_ty, 0, false);
            let neg_guard = self
                .sink
                .build_int_binop(IntegerOp::Subtract, zero64, guard, "ng");
            let raw = self.sink.build_gep(self.t.i8_ty, head, &[neg_guard], "raw");
            let std_sz = self
                .sink
                .const_int(self.t.i64_ty, DEFAULT_STACK_BYTES, false);
            let total = self
                .sink
                .build_int_binop(IntegerOp::Add, std_sz, guard, "tot");
            self.emit_os_stack_unmap(raw, total);
            self.sink.build_br(loop_bb);

            self.sink.position_at_end(done_bb);
            self.sink.build_ret_void();
        }
        // flurry_ctx_root(ptr %ctx) -> ptr
        {
            let f = self.fns.ctx_root;
            let entry = self.sink.append_block(f, "entry");
            let load_bb = self.sink.append_block(f, "load_root");
            let null_bb = self.sink.append_block(f, "ret_null");
            let ctx = self.sink.fn_param(f, 0);
            self.sink.position_at_end(entry);
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let nn = self.sink.build_icmp(LlvmCmpPred::Ne, ctx, null_p, "nn");
            self.sink.build_cond_br(nn, load_bb, null_bb);
            self.sink.position_at_end(load_bb);
            let rp = self.ctx_field(ctx, C_ROOT, "rp");
            let root = self.sink.build_load_aligned(self.t.ptr_ty, rp, 8, "root");
            self.sink.build_ret(root);
            self.sink.position_at_end(null_bb);
            self.sink.build_ret(null_p);
        }
        // flurry_ev_push(ptr %ctx, ptr %entry, i64 %op_key, ptr %fn_ptr, ptr %env_ptr)
        {
            let f = self.fns.ev_push;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let ctx = self.sink.fn_param(f, 0);
            let ev = self.sink.fn_param(f, 1);
            let op_key = self.sink.fn_param(f, 2);
            let fn_ptr = self.sink.fn_param(f, 3);
            let env_ptr = self.sink.fn_param(f, 4);
            let root = self
                .sink
                .build_call(self.fns.ctx_root, &[ctx], self.t.ptr_ty, "root");
            let head_p = self.ctx_field(root, C_EV_HEAD, "ev_head_p");
            let old_head = self
                .sink
                .build_load_aligned(self.t.ptr_ty, head_p, 8, "old_head");
            let p0 = self.ev_field(ev, E_PREV, "ep0");
            self.sink.build_store_aligned(old_head, p0, 8);
            let p1 = self.ev_field(ev, E_OP_KEY, "ep1");
            self.sink.build_store_aligned(op_key, p1, 8);
            let p2 = self.ev_field(ev, E_FN_PTR, "ep2");
            self.sink.build_store_aligned(fn_ptr, p2, 8);
            let p3 = self.ev_field(ev, E_ENV_PTR, "ep3");
            self.sink.build_store_aligned(env_ptr, p3, 8);
            let z8 = self.sink.const_int(self.t.i8_ty, 0, false);
            let p4 = self.ev_field(ev, E_DISABLED, "ep4");
            self.sink.build_store_aligned(z8, p4, 1);
            self.sink.build_store_aligned(ev, head_p, 8);
            self.sink.build_ret_void();
        }
        // flurry_ev_pop(ptr %ctx, ptr %entry)
        {
            let f = self.fns.ev_pop;
            let entry = self.sink.append_block(f, "entry");
            let pop_bb = self.sink.append_block(f, "do_pop");
            let done_bb = self.sink.append_block(f, "done");
            let ctx = self.sink.fn_param(f, 0);
            let ev = self.sink.fn_param(f, 1);
            self.sink.position_at_end(entry);
            let root = self
                .sink
                .build_call(self.fns.ctx_root, &[ctx], self.t.ptr_ty, "root");
            let head_p = self.ctx_field(root, C_EV_HEAD, "ev_head_p");
            let cur_head = self
                .sink
                .build_load_aligned(self.t.ptr_ty, head_p, 8, "cur_head");
            let is_top = self
                .sink
                .build_icmp(LlvmCmpPred::Eq, cur_head, ev, "is_top");
            self.sink.build_cond_br(is_top, pop_bb, done_bb);
            self.sink.position_at_end(pop_bb);
            let prev_p = self.ev_field(ev, E_PREV, "prev_p");
            let prev = self
                .sink
                .build_load_aligned(self.t.ptr_ty, prev_p, 8, "prev");
            self.sink.build_store_aligned(prev, head_p, 8);
            self.sink.build_br(done_bb);
            self.sink.position_at_end(done_bb);
            self.sink.build_ret_void();
        }
        // flurry_ev_lookup(ptr %ctx, i64 %op_key, ptr %out_fn_ptr) -> ptr (env_ptr)
        {
            let f = self.fns.ev_lookup;
            let entry = self.sink.append_block(f, "entry");
            let loop_bb = self.sink.append_block(f, "loop");
            let check_bb = self.sink.append_block(f, "check");
            let step_bb = self.sink.append_block(f, "step");
            let anc_init_bb = self.sink.append_block(f, "anc_init");
            let anc_loop_bb = self.sink.append_block(f, "anc_loop");
            let anc_load_bb = self.sink.append_block(f, "anc_load");
            let anc_ev_loop_bb = self.sink.append_block(f, "anc_ev_loop");
            let anc_ev_check_bb = self.sink.append_block(f, "anc_ev_check");
            let anc_ev_step_bb = self.sink.append_block(f, "anc_ev_step");
            let anc_next_bb = self.sink.append_block(f, "anc_next");
            let found_bb = self.sink.append_block(f, "found");
            let store_fn_bb = self.sink.append_block(f, "store_fn");
            let ret_env_bb = self.sink.append_block(f, "ret_env");
            let miss_bb = self.sink.append_block(f, "miss");

            let ctx = self.sink.fn_param(f, 0);
            let op_key = self.sink.fn_param(f, 1);
            let out_fn_ptr = self.sink.fn_param(f, 2);

            self.sink.position_at_end(entry);
            let cur_slot = self.sink.build_alloca(self.t.ptr_ty, "ev_cur_slot");
            let anc_slot = self.sink.build_alloca(self.t.ptr_ty, "anc_slot");
            let stop_slot = self.sink.build_alloca(self.t.ptr_ty, "stop_slot");
            let root = self
                .sink
                .build_call(self.fns.ctx_root, &[ctx], self.t.ptr_ty, "root");
            let head_p = self.ctx_field(root, C_EV_HEAD, "ev_head_p");
            let head = self
                .sink
                .build_load_aligned(self.t.ptr_ty, head_p, 8, "ev_head");
            self.sink.build_store_aligned(head, cur_slot, 8);
            self.sink.build_br(loop_bb);

            let null_p = self.sink.const_null(self.t.ptr_ty);
            let z8 = self.sink.const_int(self.t.i8_ty, 0, false);
            self.sink.position_at_end(loop_bb);
            let cur = self
                .sink
                .build_load_aligned(self.t.ptr_ty, cur_slot, 8, "cur");
            let nn = self.sink.build_icmp(LlvmCmpPred::Ne, cur, null_p, "nn");
            self.sink.build_cond_br(nn, check_bb, anc_init_bb);

            self.sink.position_at_end(check_bb);
            let dis_p = self.ev_field(cur, E_DISABLED, "dis_p");
            let dis = self.sink.build_load_aligned(self.t.i8_ty, dis_p, 1, "dis");
            let enabled = self.sink.build_icmp(LlvmCmpPred::Eq, dis, z8, "en");
            let key_p = self.ev_field(cur, E_OP_KEY, "key_p");
            let k = self.sink.build_load_aligned(self.t.i64_ty, key_p, 8, "k");
            let key_eq = self.sink.build_icmp(LlvmCmpPred::Eq, k, op_key, "keq");
            let hit = self.sink.build_and(enabled, key_eq, "hit");
            self.sink.build_cond_br(hit, found_bb, step_bb);

            self.sink.position_at_end(step_bb);
            let prev_p = self.ev_field(cur, E_PREV, "prev_p");
            let prev = self
                .sink
                .build_load_aligned(self.t.ptr_ty, prev_p, 8, "prev");
            self.sink.build_store_aligned(prev, cur_slot, 8);
            self.sink.build_br(loop_bb);

            // Walk O(1) immutable ancestor handler snapshot chain (`root->ancestor_ev`).
            self.sink.position_at_end(anc_init_bb);
            let anc_p = self.ctx_field(root, C_ANCESTOR_EV, "anc_p");
            let anc0 = self
                .sink
                .build_load_aligned(self.t.ptr_ty, anc_p, 8, "anc0");
            self.sink.build_store_aligned(anc0, anc_slot, 8);
            self.sink.build_br(anc_loop_bb);

            self.sink.position_at_end(anc_loop_bb);
            let link = self
                .sink
                .build_load_aligned(self.t.ptr_ty, anc_slot, 8, "link");
            let link_nn = self.sink.build_icmp(LlvmCmpPred::Ne, link, null_p, "lnn");
            self.sink.build_cond_br(link_nn, anc_load_bb, miss_bb);

            self.sink.position_at_end(anc_load_bb);
            let ac_p = self
                .sink
                .build_struct_gep(self.t.anc_link_ty, link, A_CONT, "ac_p");
            let acont = self
                .sink
                .build_load_aligned(self.t.ptr_ty, ac_p, 8, "acont");
            let ah_p = self
                .sink
                .build_struct_gep(self.t.anc_link_ty, link, A_HEAD, "ah_p");
            let ahead = self
                .sink
                .build_load_aligned(self.t.ptr_ty, ah_p, 8, "ahead");
            let astop_p = self.cont_field(acont, F_EV_TAIL, "astop_p");
            let astop = self
                .sink
                .build_load_aligned(self.t.ptr_ty, astop_p, 8, "astop");
            self.sink.build_store_aligned(ahead, cur_slot, 8);
            self.sink.build_store_aligned(astop, stop_slot, 8);
            self.sink.build_br(anc_ev_loop_bb);

            self.sink.position_at_end(anc_ev_loop_bb);
            let acur = self
                .sink
                .build_load_aligned(self.t.ptr_ty, cur_slot, 8, "acur");
            let stop_v = self
                .sink
                .build_load_aligned(self.t.ptr_ty, stop_slot, 8, "stop_v");
            let acur_nn = self.sink.build_icmp(LlvmCmpPred::Ne, acur, null_p, "ann");
            let not_stop = self.sink.build_icmp(LlvmCmpPred::Ne, acur, stop_v, "nst");
            let keep_go = self.sink.build_and(acur_nn, not_stop, "keep");
            self.sink
                .build_cond_br(keep_go, anc_ev_check_bb, anc_next_bb);

            self.sink.position_at_end(anc_ev_check_bb);
            let adis_p = self.ev_field(acur, E_DISABLED, "adis_p");
            let adis = self
                .sink
                .build_load_aligned(self.t.i8_ty, adis_p, 1, "adis");
            let aen = self.sink.build_icmp(LlvmCmpPred::Eq, adis, z8, "aen");
            let akey_p = self.ev_field(acur, E_OP_KEY, "akey_p");
            let ak = self.sink.build_load_aligned(self.t.i64_ty, akey_p, 8, "ak");
            let akeq = self.sink.build_icmp(LlvmCmpPred::Eq, ak, op_key, "akeq");
            let ahit = self.sink.build_and(aen, akeq, "ahit");
            self.sink.build_cond_br(ahit, found_bb, anc_ev_step_bb);

            self.sink.position_at_end(anc_ev_step_bb);
            let aprev_p = self.ev_field(acur, E_PREV, "aprev_p");
            let aprev = self
                .sink
                .build_load_aligned(self.t.ptr_ty, aprev_p, 8, "aprev");
            self.sink.build_store_aligned(aprev, cur_slot, 8);
            self.sink.build_br(anc_ev_loop_bb);

            self.sink.position_at_end(anc_next_bb);
            let apar_p = self
                .sink
                .build_struct_gep(self.t.anc_link_ty, link, A_PARENT, "apar_p");
            let apar = self
                .sink
                .build_load_aligned(self.t.ptr_ty, apar_p, 8, "apar");
            self.sink.build_store_aligned(apar, anc_slot, 8);
            self.sink.build_br(anc_loop_bb);

            self.sink.position_at_end(found_bb);
            let hit_ev = self
                .sink
                .build_load_aligned(self.t.ptr_ty, cur_slot, 8, "hit_ev");
            let want_fn = self
                .sink
                .build_icmp(LlvmCmpPred::Ne, out_fn_ptr, null_p, "want_fn");
            self.sink.build_cond_br(want_fn, store_fn_bb, ret_env_bb);

            self.sink.position_at_end(store_fn_bb);
            let fn_p = self.ev_field(hit_ev, E_FN_PTR, "fn_p");
            let fv = self.sink.build_load_aligned(self.t.ptr_ty, fn_p, 8, "fv");
            self.sink.build_store_aligned(fv, out_fn_ptr, 8);
            self.sink.build_br(ret_env_bb);

            self.sink.position_at_end(ret_env_bb);
            let env_p = self.ev_field(hit_ev, E_ENV_PTR, "env_p");
            let env = self.sink.build_load_aligned(self.t.ptr_ty, env_p, 8, "env");
            self.sink.build_ret(env);

            self.sink.position_at_end(miss_bb);
            self.sink.build_trap();
            self.sink.build_unreachable();
        }
        // flurry_ev_set_disabled(ptr %entry, i8 %val) -> i8 (old value)
        {
            let f = self.fns.ev_set_disabled;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let ev = self.sink.fn_param(f, 0);
            let val = self.sink.fn_param(f, 1);
            let dis_p = self.ev_field(ev, E_DISABLED, "dis_p");
            let old = self.sink.build_load_aligned(self.t.i8_ty, dis_p, 1, "old");
            self.sink.build_store_aligned(val, dis_p, 1);
            self.sink.build_ret(old);
        }
        // flurry_ev_capture_slice(ptr %ctx, ptr %out_cont, ptr %out_head) -> void
        {
            let f = self.fns.ev_capture_slice;
            let entry = self.sink.append_block(f, "entry");
            let has_ctx_bb = self.sink.append_block(f, "has_ctx");
            let has_act_bb = self.sink.append_block(f, "has_act");
            let store_bb = self.sink.append_block(f, "store_slice");
            let empty_bb = self.sink.append_block(f, "empty_slice");
            let ctx = self.sink.fn_param(f, 0);
            let out_cont = self.sink.fn_param(f, 1);
            let out_head = self.sink.fn_param(f, 2);

            self.sink.position_at_end(entry);
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let z64 = self.sink.const_int(self.t.i64_ty, 0, false);
            let ctx_nn = self.sink.build_icmp(LlvmCmpPred::Ne, ctx, null_p, "cnn");
            self.sink.build_cond_br(ctx_nn, has_ctx_bb, empty_bb);

            self.sink.position_at_end(has_ctx_bb);
            let root = self
                .sink
                .build_call(self.fns.ctx_root, &[ctx], self.t.ptr_ty, "root");
            let act_p = self.ctx_field(root, C_ACTIVE_CONT, "act_p");
            let act = self.sink.build_load_aligned(self.t.ptr_ty, act_p, 8, "act");
            let act_nn = self.sink.build_icmp(LlvmCmpPred::Ne, act, null_p, "ann");
            self.sink.build_cond_br(act_nn, has_act_bb, empty_bb);

            self.sink.position_at_end(has_act_bb);
            let ev_p = self.ctx_field(root, C_EV_HEAD, "ev_p");
            let ev_h = self.sink.build_load_aligned(self.t.ptr_ty, ev_p, 8, "ev_h");
            let tail_p = self.cont_field(act, F_EV_TAIL, "tail_p");
            let ev_t = self
                .sink
                .build_load_aligned(self.t.ptr_ty, tail_p, 8, "ev_t");
            let has_own = self.sink.build_icmp(LlvmCmpPred::Ne, ev_h, ev_t, "own");
            self.sink.build_cond_br(has_own, store_bb, empty_bb);

            self.sink.position_at_end(store_bb);
            let act_i = self.sink.build_ptr_to_int(act, self.t.i64_ty, "act_i");
            let ev_i = self.sink.build_ptr_to_int(ev_h, self.t.i64_ty, "ev_i");
            self.sink.build_store_aligned(act_i, out_cont, 8);
            self.sink.build_store_aligned(ev_i, out_head, 8);
            self.sink.build_ret_void();

            self.sink.position_at_end(empty_bb);
            self.sink.build_store_aligned(z64, out_cont, 8);
            self.sink.build_store_aligned(z64, out_head, 8);
            self.sink.build_ret_void();
        }
        // flurry_ev_swap_ancestor(ptr %ctx, i64 %new_anc) -> i64
        {
            let f = self.fns.ev_swap_ancestor;
            let entry = self.sink.append_block(f, "entry");
            let swap_bb = self.sink.append_block(f, "swap");
            let null_bb = self.sink.append_block(f, "null_ctx");
            let ctx = self.sink.fn_param(f, 0);
            let new_anc_i = self.sink.fn_param(f, 1);

            self.sink.position_at_end(entry);
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let ctx_nn = self.sink.build_icmp(LlvmCmpPred::Ne, ctx, null_p, "cnn");
            self.sink.build_cond_br(ctx_nn, swap_bb, null_bb);

            self.sink.position_at_end(swap_bb);
            let root = self
                .sink
                .build_call(self.fns.ctx_root, &[ctx], self.t.ptr_ty, "root");
            let anc_p = self.ctx_field(root, C_ANCESTOR_EV, "anc_p");
            let old = self
                .sink
                .build_load_aligned(self.t.ptr_ty, anc_p, 8, "old_anc");
            let new_p = self
                .sink
                .build_int_to_ptr(new_anc_i, self.t.ptr_ty, "new_anc_p");
            self.sink.build_store_aligned(new_p, anc_p, 8);
            let old_i = self.sink.build_ptr_to_int(old, self.t.i64_ty, "old_i");
            self.sink.build_ret(old_i);

            self.sink.position_at_end(null_bb);
            let z64 = self.sink.const_int(self.t.i64_ty, 0, false);
            self.sink.build_ret(z64);
        }
        // flurry_cont_swap_pool(ptr %ctx, ptr %new_pool) -> ptr (previous pool vtable)
        {
            let f = self.fns.swap_pool;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let ctx = self.sink.fn_param(f, 0);
            let new_pool = self.sink.fn_param(f, 1);
            let root = self
                .sink
                .build_call(self.fns.ctx_root, &[ctx], self.t.ptr_ty, "root");
            let owner = self.ctx_field(root, C_STACK_POOL, "pool_p");
            let prev = self
                .sink
                .build_load_aligned(self.t.ptr_ty, owner, 8, "prev_pool");
            self.sink.build_store_aligned(new_pool, owner, 8);
            self.sink.build_ret(prev);
        }
        // flurry_cont_is_aborting(ptr %ctx) -> i1
        {
            let f = self.fns.is_aborting;
            let entry = self.sink.append_block(f, "entry");
            let load_bb = self.sink.append_block(f, "load_ab");
            let null_bb = self.sink.append_block(f, "ret_false");
            let ctx = self.sink.fn_param(f, 0);
            self.sink.position_at_end(entry);
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let nn = self.sink.build_icmp(LlvmCmpPred::Ne, ctx, null_p, "nn");
            self.sink.build_cond_br(nn, load_bb, null_bb);
            self.sink.position_at_end(load_bb);
            let root = self
                .sink
                .build_call(self.fns.ctx_root, &[ctx], self.t.ptr_ty, "root");
            let ab_p = self.ctx_field(root, C_ABORT_PENDING, "ab_p");
            let flag = self.sink.build_load_aligned(self.t.i8_ty, ab_p, 1, "ab");
            let zero = self.sink.const_int(self.t.i8_ty, 0, false);
            let res = self.sink.build_icmp(LlvmCmpPred::Ne, flag, zero, "is_ab");
            self.sink.build_ret(res);
            self.sink.position_at_end(null_bb);
            let f0 = self.sink.const_int(self.t.i1_ty, 0, false);
            self.sink.build_ret(f0);
        }
        // flurry_ctx_set_direct_abort(ptr %ctx, i8 %val)
        {
            let f = self.fns.set_direct_abort;
            let entry = self.sink.append_block(f, "entry");
            let store_bb = self.sink.append_block(f, "store_dab");
            let done_bb = self.sink.append_block(f, "done");
            let ctx = self.sink.fn_param(f, 0);
            let val = self.sink.fn_param(f, 1);
            self.sink.position_at_end(entry);
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let nn = self.sink.build_icmp(LlvmCmpPred::Ne, ctx, null_p, "nn");
            self.sink.build_cond_br(nn, store_bb, done_bb);
            self.sink.position_at_end(store_bb);
            let root = self
                .sink
                .build_call(self.fns.ctx_root, &[ctx], self.t.ptr_ty, "root");
            let dab_p = self.ctx_field(root, C_DIRECT_ABORT, "dab_p");
            self.sink.build_store_aligned(val, dab_p, 1);
            self.sink.build_br(done_bb);
            self.sink.position_at_end(done_bb);
            self.sink.build_ret_void();
        }
        // flurry_ctx_is_direct_aborting(ptr %ctx) -> i1
        {
            let f = self.fns.is_direct_aborting;
            let entry = self.sink.append_block(f, "entry");
            let load_bb = self.sink.append_block(f, "load_dab");
            let null_bb = self.sink.append_block(f, "ret_false");
            let ctx = self.sink.fn_param(f, 0);
            self.sink.position_at_end(entry);
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let nn = self.sink.build_icmp(LlvmCmpPred::Ne, ctx, null_p, "nn");
            self.sink.build_cond_br(nn, load_bb, null_bb);
            self.sink.position_at_end(load_bb);
            let root = self
                .sink
                .build_call(self.fns.ctx_root, &[ctx], self.t.ptr_ty, "root");
            let dab_p = self.ctx_field(root, C_DIRECT_ABORT, "dab_p");
            let flag = self.sink.build_load_aligned(self.t.i8_ty, dab_p, 1, "dab");
            let zero = self.sink.const_int(self.t.i8_ty, 0, false);
            let res = self.sink.build_icmp(LlvmCmpPred::Ne, flag, zero, "is_dab");
            self.sink.build_ret(res);
            self.sink.position_at_end(null_bb);
            let f0 = self.sink.const_int(self.t.i1_ty, 0, false);
            self.sink.build_ret(f0);
        }
        // flurry_c_frame_enter(ptr %ctx) -> i64
        {
            let f = self.fns.c_frame_enter;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let ctx = self.sink.fn_param(f, 0);
            let root = self
                .sink
                .build_call(self.fns.ctx_root, &[ctx], self.t.ptr_ty, "root");
            let cd_p = self.ctx_field(root, C_C_FRAME_DEPTH, "cd_p");
            let d0 = self.sink.build_load_aligned(self.t.i64_ty, cd_p, 8, "d0");
            let one = self.sink.const_int(self.t.i64_ty, 1, false);
            let d1 = self.sink.build_int_binop(IntegerOp::Add, d0, one, "d1");
            self.sink.build_store_aligned(d1, cd_p, 8);
            self.sink.build_ret(d0);
        }
        // flurry_c_frame_exit(ptr %ctx, i64 %prev)
        {
            let f = self.fns.c_frame_exit;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let ctx = self.sink.fn_param(f, 0);
            let prev = self.sink.fn_param(f, 1);
            let root = self
                .sink
                .build_call(self.fns.ctx_root, &[ctx], self.t.ptr_ty, "root");
            let cd_p = self.ctx_field(root, C_C_FRAME_DEPTH, "cd_p");
            self.sink.build_store_aligned(prev, cd_p, 8);
            self.sink.build_ret_void();
        }
    }

    // ── 1b. OSDCU Out-of-Stack Drop-Chain Unwinding, C-Barrier & New Abort ───

    fn emit_osdc_helpers(&mut self) {
        // flurry_c_barrier_push(ptr %ctx, ptr %node)
        {
            let f = self.fns.c_barrier_push;
            let entry = self.sink.append_block(f, "entry");
            let push_bb = self.sink.append_block(f, "push");
            let done_bb = self.sink.append_block(f, "done");
            let ctx = self.sink.fn_param(f, 0);
            let node = self.sink.fn_param(f, 1);

            self.sink.position_at_end(entry);
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let nn = self.sink.build_icmp(LlvmCmpPred::Ne, ctx, null_p, "nn");
            self.sink.build_cond_br(nn, push_bb, done_bb);

            self.sink.position_at_end(push_bb);
            let root = self
                .sink
                .build_call(self.fns.ctx_root, &[ctx], self.t.ptr_ty, "root");
            let dh_p = self.ctx_field(root, C_DROP_HEAD, "dh_p");
            let prev = self.sink.build_load_aligned(self.t.ptr_ty, dh_p, 8, "prev");
            let d0 = self.drop_field(node, D_PREV, "d_prev");
            self.sink.build_store_aligned(prev, d0, 8);
            let d1 = self.drop_field(node, D_THUNK, "d_thunk");
            self.sink.build_store_aligned(null_p, d1, 8);
            let d2 = self.drop_field(node, D_FRAME_PTR, "d_fp");
            self.sink.build_store_aligned(null_p, d2, 8);
            let z32 = self.sink.const_int(self.t.i32_ty, 0, false);
            let d3 = self.drop_field(node, D_LIVE_STATE, "d_ls");
            self.sink.build_store_aligned(z32, d3, 4);
            let kind_cb = self
                .sink
                .const_int(self.t.i32_ty, DROP_KIND_C_BARRIER, false);
            let d4 = self.drop_field(node, D_KIND_FLAGS, "d_kind");
            self.sink.build_store_aligned(kind_cb, d4, 4);
            self.sink.build_store_aligned(node, dh_p, 8);
            let cd_p = self.ctx_field(root, C_C_FRAME_DEPTH, "cd_p");
            let d_old = self
                .sink
                .build_load_aligned(self.t.i64_ty, cd_p, 8, "d_old");
            let one64 = self.sink.const_int(self.t.i64_ty, 1, false);
            let d_new = self
                .sink
                .build_int_binop(IntegerOp::Add, d_old, one64, "d_new");
            self.sink.build_store_aligned(d_new, cd_p, 8);
            self.sink.build_br(done_bb);

            self.sink.position_at_end(done_bb);
            self.sink.build_ret_void();
        }
        // flurry_c_barrier_pop(ptr %ctx, ptr %node)
        {
            let f = self.fns.c_barrier_pop;
            let entry = self.sink.append_block(f, "entry");
            let pop_bb = self.sink.append_block(f, "pop");
            let done_bb = self.sink.append_block(f, "done");
            let ctx = self.sink.fn_param(f, 0);
            let node = self.sink.fn_param(f, 1);

            self.sink.position_at_end(entry);
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let nn = self.sink.build_icmp(LlvmCmpPred::Ne, ctx, null_p, "nn");
            self.sink.build_cond_br(nn, pop_bb, done_bb);

            self.sink.position_at_end(pop_bb);
            let root = self
                .sink
                .build_call(self.fns.ctx_root, &[ctx], self.t.ptr_ty, "root");
            let d0 = self.drop_field(node, D_PREV, "d_prev");
            let prev = self.sink.build_load_aligned(self.t.ptr_ty, d0, 8, "prev");
            let dh_p = self.ctx_field(root, C_DROP_HEAD, "dh_p");
            self.sink.build_store_aligned(prev, dh_p, 8);
            let cd_p = self.ctx_field(root, C_C_FRAME_DEPTH, "cd_p");
            let d_old = self
                .sink
                .build_load_aligned(self.t.i64_ty, cd_p, 8, "d_old");
            let neg1 = self.sink.const_int(self.t.i64_ty, (-1i64) as u64, true);
            let d_new = self
                .sink
                .build_int_binop(IntegerOp::Add, d_old, neg1, "d_new");
            self.sink.build_store_aligned(d_new, cd_p, 8);
            self.sink.build_br(done_bb);

            self.sink.position_at_end(done_bb);
            self.sink.build_ret_void();
        }
        // flurry_osdc_unwind(ptr %root, ptr %start_head, ptr %stop_boundary)
        // Walks `DropNode` chain directly on S0 in strict LIFO order:
        // - `node == null || node == stop_boundary` => stop (fast path ~2ns when Drop-free!)
        // - `kind == DROP_KIND_C_BARRIER` => deterministic trap!
        // - `kind == DROP_KIND_BOUNDARY` => inner nested continuation: free after inner Drops ran!
        // - `kind == DROP_KIND_NORMAL` => if `live_state != 0 && thunk != null`, invoke coldcc thunk!
        {
            let f = self.fns.osdc_unwind;
            let entry = self.sink.append_block(f, "entry");
            let loop_bb = self.sink.append_block(f, "loop");
            let step_bb = self.sink.append_block(f, "step");
            let trap_c_bb = self.sink.append_block(f, "trap_c_barrier");
            let check_bnd_bb = self.sink.append_block(f, "check_boundary");
            let free_inner_bb = self.sink.append_block(f, "free_inner_cont");
            let normal_bb = self.sink.append_block(f, "normal_drop");
            let invoke_bb = self.sink.append_block(f, "invoke_thunk");
            let advance_bb = self.sink.append_block(f, "advance");
            let done_bb = self.sink.append_block(f, "done");

            let root = self.sink.fn_param(f, 0);
            let start_head = self.sink.fn_param(f, 1);
            let stop_boundary = self.sink.fn_param(f, 2);

            self.sink.position_at_end(entry);
            let cur_slot = self.sink.build_alloca(self.t.ptr_ty, "cur_slot");
            let prev_slot = self.sink.build_alloca(self.t.ptr_ty, "prev_slot");
            self.sink.build_store_aligned(start_head, cur_slot, 8);
            let null_p = self.sink.const_null(self.t.ptr_ty);
            self.sink.build_br(loop_bb);

            self.sink.position_at_end(loop_bb);
            let cur = self
                .sink
                .build_load_aligned(self.t.ptr_ty, cur_slot, 8, "cur");
            let is_null = self
                .sink
                .build_icmp(LlvmCmpPred::Eq, cur, null_p, "is_null");
            let at_stop = self
                .sink
                .build_icmp(LlvmCmpPred::Eq, cur, stop_boundary, "at_stop");
            let stop = self.sink.build_or(is_null, at_stop, "stop");
            self.sink.build_cond_br(stop, done_bb, step_bb);

            self.sink.position_at_end(step_bb);
            let d0 = self.drop_field(cur, D_PREV, "d_prev");
            let prev = self.sink.build_load_aligned(self.t.ptr_ty, d0, 8, "prev");
            self.sink.build_store_aligned(prev, prev_slot, 8);
            let d4 = self.drop_field(cur, D_KIND_FLAGS, "d_kind");
            let kind = self.sink.build_load_aligned(self.t.i32_ty, d4, 4, "kind");
            let k_cb = self
                .sink
                .const_int(self.t.i32_ty, DROP_KIND_C_BARRIER, false);
            let is_cb = self.sink.build_icmp(LlvmCmpPred::Eq, kind, k_cb, "is_cb");
            self.sink.build_cond_br(is_cb, trap_c_bb, check_bnd_bb);

            self.sink.position_at_end(trap_c_bb);
            self.sink.build_trap();
            self.sink.build_unreachable();

            self.sink.position_at_end(check_bnd_bb);
            let k_bnd = self
                .sink
                .const_int(self.t.i32_ty, DROP_KIND_BOUNDARY, false);
            let is_bnd = self.sink.build_icmp(LlvmCmpPred::Eq, kind, k_bnd, "is_bnd");
            self.sink.build_cond_br(is_bnd, free_inner_bb, normal_bb);

            self.sink.position_at_end(free_inner_bb);
            let d2_b = self.drop_field(cur, D_FRAME_PTR, "inner_cont_p");
            let inner_cont = self
                .sink
                .build_load_aligned(self.t.ptr_ty, d2_b, 8, "inner_cont");
            let _ =
                self.sink
                    .build_call(self.fns.cont_free, &[inner_cont, root], self.t.void_ty, "");
            self.sink.build_br(advance_bb);

            self.sink.position_at_end(normal_bb);
            let d3 = self.drop_field(cur, D_LIVE_STATE, "d_ls");
            let live_state = self.sink.build_load_aligned(self.t.i32_ty, d3, 4, "ls");
            let z32 = self.sink.const_int(self.t.i32_ty, 0, false);
            let has_live = self
                .sink
                .build_icmp(LlvmCmpPred::Ne, live_state, z32, "has_ls");
            let d1 = self.drop_field(cur, D_THUNK, "d_thunk");
            let thunk = self.sink.build_load_aligned(self.t.ptr_ty, d1, 8, "thunk");
            let has_thunk = self
                .sink
                .build_icmp(LlvmCmpPred::Ne, thunk, null_p, "has_th");
            let do_call = self.sink.build_and(has_live, has_thunk, "do_call");
            self.sink.build_cond_br(do_call, invoke_bb, advance_bb);

            self.sink.position_at_end(invoke_bb);
            let d2 = self.drop_field(cur, D_FRAME_PTR, "d_fp");
            let frame_ptr = self.sink.build_load_aligned(self.t.ptr_ty, d2, 8, "fp");
            let _ = self.sink.build_indirect_call_with_cc(
                thunk,
                CallConv::Cold,
                &[frame_ptr, live_state, root],
                self.t.void_ty,
                "",
            );
            self.sink.build_br(advance_bb);

            self.sink.position_at_end(advance_bb);
            let next = self
                .sink
                .build_load_aligned(self.t.ptr_ty, prev_slot, 8, "next");
            self.sink.build_store_aligned(next, cur_slot, 8);
            self.sink.build_br(loop_bb);

            self.sink.position_at_end(done_bb);
            self.sink.build_ret_void();
        }
        // flurry_abort_enter(ptr %ctx, ptr %payload)
        // New Abort / Task Panic entry (Proposal 0004 §3.4 Path B):
        // - Double-Abort guard (`STATE_UNWINDING_ABORT` already set => immediate trap!).
        // - If executing on a pooled stack S (`root->active_cont != null`): switch cleanly back
        //   to S0 so `dispatch_loop` unwinds S's DropNodes on S0 and returns `ctrl`.
        // - If executing on the top-level OS stack S0: unwind `root->drop_head` on S0 then trap!
        {
            let f = self.fns.abort_enter;
            let entry = self.sink.append_block(f, "entry");
            let check_double_bb = self.sink.append_block(f, "check_double");
            let trap_bb = self.sink.append_block(f, "trap");
            let begin_abort_bb = self.sink.append_block(f, "begin_abort");
            let on_cont_bb = self.sink.append_block(f, "on_cont_stack");
            let on_os_bb = self.sink.append_block(f, "on_os_stack");

            let ctx = self.sink.fn_param(f, 0);
            let payload = self.sink.fn_param(f, 1);

            self.sink.position_at_end(entry);
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let ctx_nn = self.sink.build_icmp(LlvmCmpPred::Ne, ctx, null_p, "ctx_nn");
            self.sink.build_cond_br(ctx_nn, check_double_bb, trap_bb);

            self.sink.position_at_end(check_double_bb);
            let root = self
                .sink
                .build_call(self.fns.ctx_root, &[ctx], self.t.ptr_ty, "root");
            let sf_p = self.ctx_field(root, C_STATE_FLAGS, "sf_p");
            let flags = self
                .sink
                .build_load_aligned(self.t.i32_ty, sf_p, 4, "flags");
            let bit_ab = self
                .sink
                .const_int(self.t.i32_ty, STATE_UNWINDING_ABORT, false);
            let z32 = self.sink.const_int(self.t.i32_ty, 0, false);
            let masked = self.sink.build_and(flags, bit_ab, "ab_bit");
            let is_double = self
                .sink
                .build_icmp(LlvmCmpPred::Ne, masked, z32, "is_double");
            self.sink.build_cond_br(is_double, trap_bb, begin_abort_bb);

            self.sink.position_at_end(trap_bb);
            self.sink.build_trap();
            self.sink.build_unreachable();

            self.sink.position_at_end(begin_abort_bb);
            let new_flags = self.sink.build_or(flags, bit_ab, "new_flags");
            self.sink.build_store_aligned(new_flags, sf_p, 4);
            let act_p = self.ctx_field(root, C_ACTIVE_CONT, "act_p");
            let active = self
                .sink
                .build_load_aligned(self.t.ptr_ty, act_p, 8, "active");
            let has_act = self
                .sink
                .build_icmp(LlvmCmpPred::Ne, active, null_p, "has_act");
            self.sink.build_cond_br(has_act, on_cont_bb, on_os_bb);

            self.sink.position_at_end(on_cont_bb);
            let status_p = self.cont_field(active, F_STATUS, "status_p");
            let st_panic = self
                .sink
                .const_int(self.t.i32_ty, STATUS_UNWIND_PANIC, false);
            self.sink.build_store_aligned(st_panic, status_p, 4);
            let has_pay = self
                .sink
                .build_icmp(LlvmCmpPred::Ne, payload, null_p, "has_pay");
            let fail_ctrl = self.failure_ctrl_ptr();
            let eff_ctrl = self
                .sink
                .build_select(has_pay, payload, fail_ctrl, "eff_ctrl");
            let ctrl_p = self.cont_field(active, F_CTRL, "ctrl_p");
            self.sink.build_store_aligned(eff_ctrl, ctrl_p, 8);
            // Detach active drop sub-chain `[root->drop_head .. &active->boundary_node]`
            // so S0 can unwind it cleanly after `flurry_ctx_switch` returns to `dispatch_loop`.
            let dh_p = self.ctx_field(root, C_DROP_HEAD, "dh_p");
            let cur_dh = self
                .sink
                .build_load_aligned(self.t.ptr_ty, dh_p, 8, "cur_dh");
            let sdh_p = self.cont_field(active, F_SAVED_DROP_HEAD, "sdh_p");
            self.sink.build_store_aligned(cur_dh, sdh_p, 8);
            let bnode = self.cont_field(active, F_BOUNDARY_NODE, "bnode");
            let bprev_p = self.drop_field(bnode, D_PREV, "bprev_p");
            let bprev = self
                .sink
                .build_load_aligned(self.t.ptr_ty, bprev_p, 8, "bprev");
            self.sink.build_store_aligned(bprev, dh_p, 8);
            self.sink.build_store_aligned(null_p, bprev_p, 8);
            // Restore outer evidence head & active_cont, then switch back to S0!
            let ev_tail_p = self.cont_field(active, F_EV_TAIL, "ev_tail_p");
            let ev_tail = self
                .sink
                .build_load_aligned(self.t.ptr_ty, ev_tail_p, 8, "ev_tail");
            let ev_head_p = self.ctx_field(root, C_EV_HEAD, "ev_head_p");
            self.sink.build_store_aligned(ev_tail, ev_head_p, 8);
            let parent_p = self.cont_field(active, F_PARENT, "parent_p");
            let parent = self
                .sink
                .build_load_aligned(self.t.ptr_ty, parent_p, 8, "parent");
            self.sink.build_store_aligned(parent, act_p, 8);
            let sp_p = self.cont_field(active, F_SAVED_SP, "sp_p");
            let csp_p = self.cont_field(active, F_CALLER_SP, "csp_p");
            let caller_sp = self.sink.build_load_aligned(self.t.ptr_ty, csp_p, 8, "csp");
            let _ = self.sink.build_call(
                self.ext.ctx_switch_fn,
                &[sp_p, caller_sp, null_p],
                self.t.ptr_ty,
                "sw",
            );
            self.sink.build_trap();
            self.sink.build_unreachable();

            self.sink.position_at_end(on_os_bb);
            let os_dh_p = self.ctx_field(root, C_DROP_HEAD, "os_dh_p");
            let os_dh = self
                .sink
                .build_load_aligned(self.t.ptr_ty, os_dh_p, 8, "os_dh");
            self.sink.build_store_aligned(null_p, os_dh_p, 8);
            let _ = self.sink.build_call(
                self.fns.osdc_unwind,
                &[root, os_dh, null_p],
                self.t.void_ty,
                "",
            );
            let clear_mask = self.sink.const_int(
                self.t.i32_ty,
                (!(STATE_UNWINDING_ABORT as u32)) as u64,
                false,
            );
            let after_flags = self.sink.build_load_aligned(self.t.i32_ty, sf_p, 4, "af");
            let cleared = self.sink.build_and(after_flags, clear_mask, "cleared");
            self.sink.build_store_aligned(cleared, sf_p, 4);
            self.sink.build_trap();
            self.sink.build_unreachable();
        }
    }

    // ── 2. Target Initial Frame Layout ───────────────────────────────────────

    fn stack_guard_bytes(&mut self) -> LlvmValId {
        match self.ext.os_mem {
            OsMemExterns::Posix { getpagesize_fn, .. } => {
                let page = self
                    .sink
                    .build_call(getpagesize_fn, &[], self.t.i32_ty, "page_size");
                self.sink.build_conv(
                    body_ir::UnaryConvOp::PrimitiveConvert,
                    page,
                    self.t.i64_ty,
                    "guard",
                )
            }
            OsMemExterns::Win64 { .. } => {
                self.sink
                    .const_int(self.t.i64_ty, self.spec.guard_bytes, false)
            }
        }
    }

    fn emit_os_stack_unmap(&mut self, raw: LlvmValId, total: LlvmValId) {
        match self.ext.os_mem {
            OsMemExterns::Posix { munmap_fn, .. } => {
                let _ = self
                    .sink
                    .build_call(munmap_fn, &[raw, total], self.t.i32_ty, "u_unmap");
            }
            OsMemExterns::Win64 {
                virtual_free_fn, ..
            } => {
                // VirtualFree(raw, 0, MEM_RELEASE = 0x8000)
                let zero64 = self.sink.const_int(self.t.i64_ty, 0, false);
                let mem_release = self.sink.const_int(self.t.i32_ty, 0x8000, false);
                let _ = self.sink.build_call(
                    virtual_free_fn,
                    &[raw, zero64, mem_release],
                    self.t.i32_ty,
                    "u_vfree",
                );
            }
        }
    }

    // Work in unsigned integers until both ends of the interval are checked.
    // The saved image and the requested stack share the same aligned top.
    fn stack_window(
        &mut self,
        base: LlvmValId,
        bytes: LlvmValId,
        required: LlvmValId,
    ) -> (LlvmValId, LlvmValId) {
        let addr = self.sink.build_ptr_to_int(base, self.t.i64_ty, "base_i");
        let end = self
            .sink
            .build_int_binop(IntegerOp::Add, addr, bytes, "end_i");
        let align = i64::from(fcu::ContinuationStackLayout::ALIGNMENT);
        let mask = self.sink.const_int(self.t.i64_ty, (-align) as u64, true);
        let top = self.sink.build_and(end, mask, "top_i");
        let start_ok = self
            .sink
            .build_icmp(LlvmCmpPred::Uge, top, addr, "in_range");
        let usable = self
            .sink
            .build_int_binop(IntegerOp::Subtract, top, addr, "usable");
        let size_ok = self
            .sink
            .build_icmp(LlvmCmpPred::Uge, usable, required, "fits");
        let null = self.sink.const_null(self.t.ptr_ty);
        let nonnull = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, base, null, "has_slot");
        let span_ok = self.sink.build_and(start_ok, size_ok, "span_ok");
        (top, self.sink.build_and(nonnull, span_ok, "slot_ok"))
    }

    fn emit_init_frame(&mut self) {
        let f = self.fns.init_frame;
        let bb = self.sink.append_block(f, "entry");
        self.sink.position_at_end(bb);
        let base = self.sink.fn_param(f, 0);
        let bytes = self.sink.fn_param(f, 1);
        let entry_target = self.sink.fn_param(f, 2);

        let frame_bytes: u64 = match (self.spec.arch, self.spec.is_windows) {
            // Win64 x86_64 initial frame: 280 bytes (8B MXCSR/FCW + 160B XMM6..XMM15 +
            // 64B 8 GPRs + 8B trampoline ret + 8B dummy ret + 32B Win64 shadow/home space).
            (ContinuationTargetArch::X86_64, true) => 280,
            (ContinuationTargetArch::X86_64, false) => {
                u64::from(fcu::ContinuationStackLayout::X86_64.initial_image_bytes)
            }
            (ContinuationTargetArch::AArch64, _) => {
                u64::from(fcu::ContinuationStackLayout::AARCH64.initial_image_bytes)
            }
        };
        let frame_sz = self.sink.const_int(self.t.i64_ty, frame_bytes, false);
        let (top_i, fits) = self.stack_window(base, bytes, frame_sz);
        let write = self.sink.append_block(f, "write_frame");
        let fail = self.sink.append_block(f, "invalid_slot");
        self.sink.build_cond_br(fits, write, fail);
        self.sink.position_at_end(fail);
        let null = self.sink.const_null(self.t.ptr_ty);
        self.sink.build_ret(null);
        self.sink.position_at_end(write);
        let tramp_ptr = self.sink.fn_ptr_val(self.ext.ctx_trampoline_fn);

        match (self.spec.arch, self.spec.is_windows) {
            (ContinuationTargetArch::X86_64, true) => {
                // Win64 x86_64 frame: 280 bytes (35 x 8-byte slots):
                // [0..4): MXCSR = 0x1F80, [4..6): x87 FCW = 0x037F, [6..8): 0
                // [8..168): xmm6..xmm15 = 0 (slots 1..21)
                // [168..232): r15, r14, r13, r12=entry_target (slot 24), rsi, rdi, rbx, rbp
                // [232..240): ret addr = flurry_ctx_trampoline (slot 29)
                // [240..248): dummy ret addr = null (slot 30, ensures rsp % 16 == 8)
                // [248..280): 32-byte Win64 home/shadow space (slots 31..35)
                let sp_i = self
                    .sink
                    .build_int_binop(IntegerOp::Subtract, top_i, frame_sz, "sp_i");
                let sp = self.sink.build_int_to_ptr(sp_i, self.t.ptr_ty, "sp");

                let mxcsr = self.sink.const_int(self.t.i32_ty, 0x1F80, false);
                self.sink.build_store_aligned(mxcsr, sp, 4);

                let off4 = self.sink.const_int(self.t.i64_ty, 4, false);
                let fcw_p = self.sink.build_gep(self.t.i8_ty, sp, &[off4], "fcw_p");
                let fcw = self.sink.const_int(self.t.i16_ty, 0x037F, false);
                self.sink.build_store_aligned(fcw, fcw_p, 2);

                let off6 = self.sink.const_int(self.t.i64_ty, 6, false);
                let pad_p = self.sink.build_gep(self.t.i8_ty, sp, &[off6], "pad_p");
                let zero16 = self.sink.const_int(self.t.i16_ty, 0, false);
                self.sink.build_store_aligned(zero16, pad_p, 2);

                let null_p = self.sink.const_null(self.t.ptr_ty);
                for slot_idx in 1u64..35 {
                    let val = match slot_idx {
                        24 => entry_target,
                        29 => tramp_ptr,
                        _ => null_p,
                    };
                    let idx_v = self.sink.const_int(self.t.i64_ty, slot_idx, false);
                    let p = self.sink.build_gep(self.t.ptr_ty, sp, &[idx_v], "slot");
                    self.sink.build_store_aligned(val, p, 8);
                }
                self.sink.build_ret(sp);
            }
            (ContinuationTargetArch::X86_64, false) => {
                // SysV x86_64 frame: 72 bytes (9 slots):
                // [0..4): MXCSR = 0x1F80 (8064), [4..6): x87 FCW = 0x037F (895), [6..8): 0
                // [8..56): r15, r14, r13, r12=entry_target, rbx, rbp
                // [56..64): ret addr = flurry_ctx_trampoline
                // [64..72): dummy ret addr = null (maintains rsp % 16 == 8 on entry_target)
                let sp_i = self
                    .sink
                    .build_int_binop(IntegerOp::Subtract, top_i, frame_sz, "sp_i");
                let sp = self.sink.build_int_to_ptr(sp_i, self.t.ptr_ty, "sp");

                let mxcsr = self.sink.const_int(self.t.i32_ty, 0x1F80, false);
                self.sink.build_store_aligned(mxcsr, sp, 4);

                let off4 = self.sink.const_int(self.t.i64_ty, 4, false);
                let fcw_p = self.sink.build_gep(self.t.i8_ty, sp, &[off4], "fcw_p");
                let fcw = self.sink.const_int(self.t.i16_ty, 0x037F, false);
                self.sink.build_store_aligned(fcw, fcw_p, 2);

                let off6 = self.sink.const_int(self.t.i64_ty, 6, false);
                let pad_p = self.sink.build_gep(self.t.i8_ty, sp, &[off6], "pad_p");
                let zero16 = self.sink.const_int(self.t.i16_ty, 0, false);
                self.sink.build_store_aligned(zero16, pad_p, 2);

                let null_p = self.sink.const_null(self.t.ptr_ty);
                for (slot_idx, val) in [
                    (1u64, null_p),
                    (2, null_p),
                    (3, null_p),
                    (4, entry_target),
                    (5, null_p),
                    (6, null_p),
                    (7, tramp_ptr),
                    (8, null_p),
                ] {
                    let idx_v = self.sink.const_int(self.t.i64_ty, slot_idx, false);
                    let p = self.sink.build_gep(self.t.ptr_ty, sp, &[idx_v], "slot");
                    self.sink.build_store_aligned(val, p, 8);
                }
                self.sink.build_ret(sp);
            }
            (ContinuationTargetArch::AArch64, _) => {
                // AAPCS64 frame: 176 bytes (16-byte aligned):
                // [0]: x19 = entry_target, [88]: x30 = flurry_ctx_trampoline, [160]: fpcr = 0.
                let sp_i = self
                    .sink
                    .build_int_binop(IntegerOp::Subtract, top_i, frame_sz, "sp_i");
                let sp = self.sink.build_int_to_ptr(sp_i, self.t.ptr_ty, "sp");

                self.sink.build_store_aligned(entry_target, sp, 8);
                let off88 = self.sink.const_int(self.t.i64_ty, 88, false);
                let x30_p = self.sink.build_gep(self.t.i8_ty, sp, &[off88], "x30_p");
                self.sink.build_store_aligned(tramp_ptr, x30_p, 8);
                let off160 = self.sink.const_int(self.t.i64_ty, 160, false);
                let fpcr_p = self.sink.build_gep(self.t.i8_ty, sp, &[off160], "fpcr_p");
                let zero64 = self.sink.const_int(self.t.i64_ty, 0, false);
                self.sink.build_store_aligned(zero64, fpcr_p, 8);
                self.sink.build_ret(sp);
            }
        }
    }

    // ── 3. Pooled Stack Acquire & Release (`mmap` + `mprotect` Guard Pages) ──

    fn emit_stack_acquire(&mut self) {
        // flurry_stack_acquire(ptr %pool, i64 %req_bytes, ptr %out_bytes) -> ptr
        {
            let f = self.fns.stack_acquire;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let pool = self.sink.fn_param(f, 0);
            let req = self.sink.fn_param(f, 1);
            let out = self.sink.fn_param(f, 2);
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let res = self.sink.build_call(
                self.fns.stack_acquire_ctx,
                &[null_p, pool, req, out],
                self.t.ptr_ty,
                "res",
            );
            self.sink.build_ret(res);
        }

        // flurry_stack_acquire_ctx(ptr %root_ctx, ptr %pool, i64 %req_bytes, ptr %out_bytes) -> ptr
        let f = self.fns.stack_acquire_ctx;
        let entry = self.sink.append_block(f, "entry");
        let custom_bb = self.sink.append_block(f, "custom_pool");
        let default_bb = self.sink.append_block(f, "default_pool");
        let try_cache_bb = self.sink.append_block(f, "try_cache");
        let pop_bb = self.sink.append_block(f, "pop");
        let alloc_bb = self.sink.append_block(f, "alloc");
        let protect_bb = self.sink.append_block(f, "protect_guard");
        let unmap_fail_bb = self.sink.append_block(f, "unmap_fail");
        let done_bb = self.sink.append_block(f, "done");
        let oom_bb = self.sink.append_block(f, "oom");

        let root_ctx = self.sink.fn_param(f, 0);
        let pool = self.sink.fn_param(f, 1);
        let req_bytes = self.sink.fn_param(f, 2);
        let out_bytes = self.sink.fn_param(f, 3);

        self.sink.position_at_end(entry);
        let null_p = self.sink.const_null(self.t.ptr_ty);
        let has_custom = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, pool, null_p, "has_custom");
        self.sink.build_cond_br(has_custom, custom_bb, default_bb);

        // Custom pool vtable dispatch
        self.sink.position_at_end(custom_bb);
        let acq_p = self.sink.build_struct_gep(self.t.pool_ty, pool, 0, "acq_p");
        let acq_fn = self
            .sink
            .build_load_aligned(self.t.ptr_ty, acq_p, 8, "acq_fn");
        let ctx_p = self.sink.build_struct_gep(self.t.pool_ty, pool, 2, "ctx_p");
        let pctx = self.sink.build_load_aligned(self.t.ptr_ty, ctx_p, 8, "ctx");
        let custom_mem = self.sink.build_indirect_call(
            acq_fn,
            &[pctx, req_bytes, out_bytes],
            self.t.ptr_ty,
            "custom_mem",
        );
        self.sink.build_ret(custom_mem);

        // Default pool size selection
        self.sink.position_at_end(default_bb);
        let zero64 = self.sink.const_int(self.t.i64_ty, 0, false);
        let std_sz = self
            .sink
            .const_int(self.t.i64_ty, DEFAULT_STACK_BYTES, false);
        let use_def = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, req_bytes, zero64, "use_def");
        let size = self.sink.build_select(use_def, std_sz, req_bytes, "size");
        let is_std = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, size, std_sz, "is_std");
        let has_ctx = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, root_ctx, null_p, "has_ctx");
        let can_pop = self.sink.build_and(is_std, has_ctx, "can_pop");
        self.sink.build_cond_br(can_pop, try_cache_bb, alloc_bb);

        // Per-ExecCtx cache pop (ZERO TLS!)
        self.sink.position_at_end(try_cache_bb);
        let head_p = self.ctx_field(root_ctx, C_FREE_STACKS, "fh_p");
        let head = self
            .sink
            .build_load_aligned(self.t.ptr_ty, head_p, 8, "head");
        let has_cached = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, head, null_p, "has_cached");
        self.sink.build_cond_br(has_cached, pop_bb, alloc_bb);

        self.sink.position_at_end(pop_bb);
        let next = self.sink.build_load_aligned(self.t.ptr_ty, head, 8, "next");
        self.sink.build_store_aligned(next, head_p, 8);
        let cnt_p = self.ctx_field(root_ctx, C_FREE_COUNT, "fc_p");
        let cnt = self.sink.build_load_aligned(self.t.i64_ty, cnt_p, 8, "cnt");
        let one64 = self.sink.const_int(self.t.i64_ty, 1, false);
        let dec = self
            .sink
            .build_int_binop(IntegerOp::Subtract, cnt, one64, "dec");
        self.sink.build_store_aligned(dec, cnt_p, 8);
        self.sink.build_store_aligned(std_sz, out_bytes, 8);
        self.sink.build_ret(head);

        // Fresh OS stack allocation + guard page (`mmap`/`mprotect` on POSIX,
        // `VirtualAlloc`/`VirtualProtect` on Win64).
        self.sink.position_at_end(alloc_bb);
        let guard = self.stack_guard_bytes();
        let total = self
            .sink
            .build_int_binop(IntegerOp::Add, size, guard, "total");
        let fits = self
            .sink
            .build_icmp(LlvmCmpPred::Ugt, total, size, "mapping_fits");
        let mmap_bb = self.sink.append_block(f, "map_stack");
        self.sink.build_cond_br(fits, mmap_bb, oom_bb);
        self.sink.position_at_end(mmap_bb);
        let raw = match self.ext.os_mem {
            OsMemExterns::Posix { mmap_fn, .. } => {
                let flags =
                    self.sink
                        .build_load_aligned(self.t.i32_ty, self.g.mmap_anon_flags, 4, "flags");
                let prot_rw = self.sink.const_int(self.t.i32_ty, 3, false);
                let neg_one32 = self.sink.const_int(self.t.i32_ty, (-1i32) as u64, true);
                let raw = self.sink.build_call(
                    mmap_fn,
                    &[null_p, total, prot_rw, flags, neg_one32, zero64],
                    self.t.ptr_ty,
                    "raw",
                );
                let neg_one64 = self.sink.const_int(self.t.i64_ty, (-1i64) as u64, true);
                let map_failed = self
                    .sink
                    .build_int_to_ptr(neg_one64, self.t.ptr_ty, "map_failed");
                let is_failed = self
                    .sink
                    .build_icmp(LlvmCmpPred::Eq, raw, map_failed, "is_failed");
                let is_null = self
                    .sink
                    .build_icmp(LlvmCmpPred::Eq, raw, null_p, "is_null");
                let bad_map = self.sink.build_or(is_failed, is_null, "bad_map");
                self.sink.build_cond_br(bad_map, oom_bb, protect_bb);
                raw
            }
            OsMemExterns::Win64 {
                virtual_alloc_fn, ..
            } => {
                // VirtualAlloc(NULL, total, MEM_COMMIT | MEM_RESERVE (0x3000), PAGE_READWRITE (0x04))
                let alloc_ty = self.sink.const_int(self.t.i32_ty, 0x3000, false);
                let page_rw = self.sink.const_int(self.t.i32_ty, 0x04, false);
                let raw = self.sink.build_call(
                    virtual_alloc_fn,
                    &[null_p, total, alloc_ty, page_rw],
                    self.t.ptr_ty,
                    "raw",
                );
                let is_null = self
                    .sink
                    .build_icmp(LlvmCmpPred::Eq, raw, null_p, "is_null");
                self.sink.build_cond_br(is_null, oom_bb, protect_bb);
                raw
            }
        };

        self.sink.position_at_end(protect_bb);
        let zero32 = self.sink.const_int(self.t.i32_ty, 0, false);
        let mp_ok = match self.ext.os_mem {
            OsMemExterns::Posix { mprotect_fn, .. } => {
                let prot_none = self.sink.const_int(self.t.i32_ty, 0, false);
                let mp_rc = self.sink.build_call(
                    mprotect_fn,
                    &[raw, guard, prot_none],
                    self.t.i32_ty,
                    "mp_rc",
                );
                self.sink
                    .build_icmp(LlvmCmpPred::Eq, mp_rc, zero32, "mp_ok")
            }
            OsMemExterns::Win64 {
                virtual_protect_fn, ..
            } => {
                // VirtualProtect(raw, guard, PAGE_NOACCESS (0x01), &old_prot) != 0
                let old_prot = self.sink.build_alloca(self.t.i32_ty, "old_prot");
                let page_noaccess = self.sink.const_int(self.t.i32_ty, 0x01, false);
                let vp_rc = self.sink.build_call(
                    virtual_protect_fn,
                    &[raw, guard, page_noaccess, old_prot],
                    self.t.i32_ty,
                    "vp_rc",
                );
                self.sink
                    .build_icmp(LlvmCmpPred::Ne, vp_rc, zero32, "vp_ok")
            }
        };
        self.sink.build_cond_br(mp_ok, done_bb, unmap_fail_bb);

        self.sink.position_at_end(unmap_fail_bb);
        self.emit_os_stack_unmap(raw, total);
        self.sink.build_br(oom_bb);

        self.sink.position_at_end(done_bb);
        let usable = self.sink.build_gep(self.t.i8_ty, raw, &[guard], "usable");
        self.sink.build_store_aligned(size, out_bytes, 8);
        self.sink.build_ret(usable);

        self.sink.position_at_end(oom_bb);
        self.sink.build_store_aligned(zero64, out_bytes, 8);
        self.sink.build_ret(null_p);
    }

    fn emit_stack_release(&mut self) {
        // flurry_stack_release(ptr %pool, ptr %base, i64 %bytes)
        {
            let f = self.fns.stack_release;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let pool = self.sink.fn_param(f, 0);
            let base = self.sink.fn_param(f, 1);
            let bytes = self.sink.fn_param(f, 2);
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let _ = self.sink.build_call(
                self.fns.stack_release_ctx,
                &[null_p, pool, base, bytes],
                self.t.void_ty,
                "",
            );
            self.sink.build_ret_void();
        }

        // flurry_stack_release_ctx(ptr %root_ctx, ptr %pool, ptr %base, i64 %bytes)
        let f = self.fns.stack_release_ctx;
        let entry = self.sink.append_block(f, "entry");
        let dispatch_bb = self.sink.append_block(f, "dispatch");
        let custom_bb = self.sink.append_block(f, "custom_release");
        let check_ctx_bb = self.sink.append_block(f, "check_ctx");
        let check_cap_bb = self.sink.append_block(f, "check_cap");
        let push_bb = self.sink.append_block(f, "push");
        let unmap_bb = self.sink.append_block(f, "unmap_slot");
        let ret_bb = self.sink.append_block(f, "ret_void");

        let root_ctx = self.sink.fn_param(f, 0);
        let pool = self.sink.fn_param(f, 1);
        let base = self.sink.fn_param(f, 2);
        let bytes = self.sink.fn_param(f, 3);

        self.sink.position_at_end(entry);
        let null_p = self.sink.const_null(self.t.ptr_ty);
        let is_null = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, base, null_p, "is_null");
        self.sink.build_cond_br(is_null, ret_bb, dispatch_bb);

        self.sink.position_at_end(dispatch_bb);
        let has_custom = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, pool, null_p, "has_custom");
        self.sink.build_cond_br(has_custom, custom_bb, check_ctx_bb);

        self.sink.position_at_end(custom_bb);
        let rel_p = self.sink.build_struct_gep(self.t.pool_ty, pool, 1, "rel_p");
        let rel_fn = self
            .sink
            .build_load_aligned(self.t.ptr_ty, rel_p, 8, "rel_fn");
        let ctx_p = self.sink.build_struct_gep(self.t.pool_ty, pool, 2, "ctx_p");
        let pctx = self.sink.build_load_aligned(self.t.ptr_ty, ctx_p, 8, "ctx");
        let _ = self
            .sink
            .build_indirect_call(rel_fn, &[pctx, base, bytes], self.t.void_ty, "");
        self.sink.build_ret_void();

        self.sink.position_at_end(check_ctx_bb);
        let std_sz = self
            .sink
            .const_int(self.t.i64_ty, DEFAULT_STACK_BYTES, false);
        let is_std = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, bytes, std_sz, "is_std");
        let has_ctx = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, root_ctx, null_p, "has_ctx");
        let can_check = self.sink.build_and(is_std, has_ctx, "can_check");
        self.sink.build_cond_br(can_check, check_cap_bb, unmap_bb);

        self.sink.position_at_end(check_cap_bb);
        let cnt_p = self.ctx_field(root_ctx, C_FREE_COUNT, "fc_p");
        let cnt = self.sink.build_load_aligned(self.t.i64_ty, cnt_p, 8, "cnt");
        let cap = self
            .sink
            .const_int(self.t.i64_ty, TLS_POOL_MAX_CACHED, false);
        let under_cap = self
            .sink
            .build_icmp(LlvmCmpPred::Ult, cnt, cap, "under_cap");
        self.sink.build_cond_br(under_cap, push_bb, unmap_bb);

        self.sink.position_at_end(push_bb);
        let head_p = self.ctx_field(root_ctx, C_FREE_STACKS, "fh_p");
        let head = self
            .sink
            .build_load_aligned(self.t.ptr_ty, head_p, 8, "head");
        self.sink.build_store_aligned(head, base, 8);
        self.sink.build_store_aligned(base, head_p, 8);
        let one64 = self.sink.const_int(self.t.i64_ty, 1, false);
        let inc = self.sink.build_int_binop(IntegerOp::Add, cnt, one64, "inc");
        self.sink.build_store_aligned(inc, cnt_p, 8);
        self.sink.build_ret_void();

        self.sink.position_at_end(unmap_bb);
        let guard = self.stack_guard_bytes();
        let zero64 = self.sink.const_int(self.t.i64_ty, 0, false);
        let neg_guard = self
            .sink
            .build_int_binop(IntegerOp::Subtract, zero64, guard, "neg_guard");
        let raw = self.sink.build_gep(self.t.i8_ty, base, &[neg_guard], "raw");
        let total = self
            .sink
            .build_int_binop(IntegerOp::Add, bytes, guard, "total");
        self.emit_os_stack_unmap(raw, total);
        self.sink.build_ret_void();

        self.sink.position_at_end(ret_bb);
        self.sink.build_ret_void();
    }

    // ── 3b. Rebind Suspended Continuation Chain to Active Root ExecCtx & Splice Saved Evidence ──

    fn emit_rebind_cont(&mut self) {
        // flurry_cont_rebind_root(ptr %cont, ptr %root)
        let f = self.fns.rebind_cont;
        let entry = self.sink.append_block(f, "entry");
        let walk_bb = self.sink.append_block(f, "walk_cont");
        let walk_body_bb = self.sink.append_block(f, "walk_body");
        let check_ev_bb = self.sink.append_block(f, "check_ev");
        let splice_loop_bb = self.sink.append_block(f, "splice_loop");
        let splice_step_bb = self.sink.append_block(f, "splice_step");
        let splice_link_bb = self.sink.append_block(f, "splice_link");
        let done_bb = self.sink.append_block(f, "done");

        let cont = self.sink.fn_param(f, 0);
        let root = self.sink.fn_param(f, 1);

        self.sink.position_at_end(entry);
        let null_p = self.sink.const_null(self.t.ptr_ty);
        let c_slot = self.sink.build_alloca(self.t.ptr_ty, "c_slot");
        let p_slot = self.sink.build_alloca(self.t.ptr_ty, "p_slot");
        let old_tail_p = self.cont_field(cont, F_EV_TAIL, "old_tail_p");
        let old_tail = self
            .sink
            .build_load_aligned(self.t.ptr_ty, old_tail_p, 8, "old_tail");
        let saved_ev_p = self.cont_field(cont, F_SAVED_EV_HEAD, "saved_ev_p");
        let saved_ev = self
            .sink
            .build_load_aligned(self.t.ptr_ty, saved_ev_p, 8, "saved_ev");
        let root_ev_p = self.ctx_field(root, C_EV_HEAD, "root_ev_p");
        let new_outer = self
            .sink
            .build_load_aligned(self.t.ptr_ty, root_ev_p, 8, "new_outer");

        let ra_p = self.cont_field(cont, F_RESUME_ACTIVE, "ra_p");
        let ra = self.sink.build_load_aligned(self.t.ptr_ty, ra_p, 8, "ra");
        let has_ra = self.sink.build_icmp(LlvmCmpPred::Ne, ra, null_p, "has_ra");
        let start_c = self.sink.build_select(has_ra, ra, cont, "start_c");
        self.sink.build_store_aligned(start_c, c_slot, 8);
        self.sink.build_br(walk_bb);

        self.sink.position_at_end(walk_bb);
        let cur_c = self
            .sink
            .build_load_aligned(self.t.ptr_ty, c_slot, 8, "cur_c");
        let c_nn = self.sink.build_icmp(LlvmCmpPred::Ne, cur_c, null_p, "c_nn");
        self.sink.build_cond_br(c_nn, walk_body_bb, check_ev_bb);

        self.sink.position_at_end(walk_body_bb);
        let inner_ctx = self.cont_field(cur_c, F_INNER_CTX, "inner_ctx");
        let ic_root_p = self.ctx_field(inner_ctx, C_ROOT, "ic_root_p");
        self.sink.build_store_aligned(root, ic_root_p, 8);
        let cet_p = self.cont_field(cur_c, F_EV_TAIL, "cet_p");
        let cet = self.sink.build_load_aligned(self.t.ptr_ty, cet_p, 8, "cet");
        let cet_eq = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, cet, old_tail, "cet_eq");
        let cet_new = self.sink.build_select(cet_eq, new_outer, cet, "cet_new");
        self.sink.build_store_aligned(cet_new, cet_p, 8);
        let cse_p = self.cont_field(cur_c, F_SAVED_EV_HEAD, "cse_p");
        let cse = self.sink.build_load_aligned(self.t.ptr_ty, cse_p, 8, "cse");
        let cse_eq = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, cse, old_tail, "cse_eq");
        let cse_new = self.sink.build_select(cse_eq, new_outer, cse, "cse_new");
        self.sink.build_store_aligned(cse_new, cse_p, 8);
        let at_cont = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, cur_c, cont, "at_cont");
        let par_p = self.cont_field(cur_c, F_PARENT, "par_p");
        let par = self.sink.build_load_aligned(self.t.ptr_ty, par_p, 8, "par");
        let next_c = self.sink.build_select(at_cont, null_p, par, "next_c");
        self.sink.build_store_aligned(next_c, c_slot, 8);
        self.sink.build_br(walk_bb);

        self.sink.position_at_end(check_ev_bb);
        let ev_diff = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, saved_ev, old_tail, "ev_diff");
        let ev_nn = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, saved_ev, null_p, "ev_nn");
        let need_splice = self.sink.build_and(ev_diff, ev_nn, "need_splice");
        self.sink.build_store_aligned(saved_ev, p_slot, 8);
        self.sink
            .build_cond_br(need_splice, splice_loop_bb, done_bb);

        self.sink.position_at_end(splice_loop_bb);
        let p = self.sink.build_load_aligned(self.t.ptr_ty, p_slot, 8, "p");
        let pp_p = self.ev_field(p, E_PREV, "pp_p");
        let pp = self.sink.build_load_aligned(self.t.ptr_ty, pp_p, 8, "pp");
        let pp_null = self.sink.build_icmp(LlvmCmpPred::Eq, pp, null_p, "pp_null");
        let pp_tail = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, pp, old_tail, "pp_tail");
        let pp_stop = self.sink.build_or(pp_null, pp_tail, "pp_stop");
        self.sink
            .build_cond_br(pp_stop, splice_link_bb, splice_step_bb);

        self.sink.position_at_end(splice_step_bb);
        self.sink.build_store_aligned(pp, p_slot, 8);
        self.sink.build_br(splice_loop_bb);

        self.sink.position_at_end(splice_link_bb);
        self.sink.build_store_aligned(new_outer, pp_p, 8);
        self.sink.build_store_aligned(saved_ev, root_ev_p, 8);
        self.sink.build_br(done_bb);

        self.sink.position_at_end(done_bb);
        // OSDCU: O(1) re-attach `[cont->saved_drop_head .. &cont->boundary_node]` onto `root->drop_head`!
        let root_dh_p = self.ctx_field(root, C_DROP_HEAD, "root_dh_p");
        let cur_root_dh = self
            .sink
            .build_load_aligned(self.t.ptr_ty, root_dh_p, 8, "cur_root_dh");
        let bnode = self.cont_field(cont, F_BOUNDARY_NODE, "bnode");
        let bprev_p = self.drop_field(bnode, D_PREV, "bprev_p");
        self.sink.build_store_aligned(cur_root_dh, bprev_p, 8);
        let sdh_p = self.cont_field(cont, F_SAVED_DROP_HEAD, "sdh_p");
        let saved_dh = self
            .sink
            .build_load_aligned(self.t.ptr_ty, sdh_p, 8, "saved_dh");
        self.sink.build_store_aligned(saved_dh, root_dh_p, 8);
        self.sink.build_ret_void();
    }

    // ── 4. Continuation Entry, Handler Ownership & Suspend ───────────────────

    fn emit_cont_entry(&mut self) {
        let f = self.fns.cont_entry;
        let entry = self.sink.append_block(f, "entry");
        let self_abort_bb = self.sink.append_block(f, "self_abort");
        let check_anc_abort_bb = self.sink.append_block(f, "check_anc_abort");
        let anc_abort_bb = self.sink.append_block(f, "anc_abort");
        let check_ctrl_bb = self.sink.append_block(f, "check_ctrl");
        let mark_done_bb = self.sink.append_block(f, "mark_done");
        let mark_unwind_bb = self.sink.append_block(f, "mark_unwind");
        let finish_bb = self.sink.append_block(f, "finish_switch");

        let cont = self.sink.fn_param(f, 0);

        self.sink.position_at_end(entry);
        let ef_p = self.cont_field(cont, F_ENTRY_FN, "ef_p");
        let entry_fn = self.sink.build_load_aligned(self.t.ptr_ty, ef_p, 8, "ef");
        let ee_p = self.cont_field(cont, F_ENTRY_ENV, "ee_p");
        let entry_env = self.sink.build_load_aligned(self.t.ptr_ty, ee_p, 8, "ee");
        let bs_p = self.cont_field(cont, F_B_STORAGE, "bs_p");
        let b_storage = self.sink.build_load_aligned(self.t.ptr_ty, bs_p, 8, "bs");
        let inner_ctx = self.cont_field(cont, F_INNER_CTX, "inner_ctx");

        let ctrl = self.sink.build_indirect_call(
            entry_fn,
            &[entry_env, b_storage, inner_ctx],
            self.t.ptr_ty,
            "ctrl",
        );

        let root_p = self.ctx_field(inner_ctx, C_ROOT, "root_p");
        let root = self
            .sink
            .build_load_aligned(self.t.ptr_ty, root_p, 8, "root");
        let ab_p = self.ctx_field(root, C_ABORT_PENDING, "ab_p");

        let status_p = self.cont_field(cont, F_STATUS, "status_p");
        let cur_status = self
            .sink
            .build_load_aligned(self.t.i32_ty, status_p, 4, "cur_status");
        let st_abort = self.sink.const_int(self.t.i32_ty, STATUS_ABORTING, false);
        let is_self_abort =
            self.sink
                .build_icmp(LlvmCmpPred::Eq, cur_status, st_abort, "is_self_ab");
        self.sink
            .build_cond_br(is_self_abort, self_abort_bb, check_anc_abort_bb);

        self.sink.position_at_end(self_abort_bb);
        let zero8 = self.sink.const_int(self.t.i8_ty, 0, false);
        self.sink.build_store_aligned(zero8, ab_p, 1);
        self.sink.build_br(finish_bb);

        self.sink.position_at_end(check_anc_abort_bb);
        let ab_flag = self
            .sink
            .build_load_aligned(self.t.i8_ty, ab_p, 1, "ab_flag");
        let is_anc_abort = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, ab_flag, zero8, "is_anc_ab");
        self.sink
            .build_cond_br(is_anc_abort, anc_abort_bb, check_ctrl_bb);

        self.sink.position_at_end(anc_abort_bb);
        self.sink.build_store_aligned(st_abort, status_p, 4);
        let ctrl_p_anc = self.cont_field(cont, F_CTRL, "ctrl_p_anc");
        let fail_ctrl = self.failure_ctrl_ptr();
        self.sink.build_store_aligned(fail_ctrl, ctrl_p_anc, 8);
        self.sink.build_br(finish_bb);

        self.sink.position_at_end(check_ctrl_bb);
        let null_p = self.sink.const_null(self.t.ptr_ty);
        let ok = self.sink.build_icmp(LlvmCmpPred::Eq, ctrl, null_p, "ok");
        self.sink.build_cond_br(ok, mark_done_bb, mark_unwind_bb);

        self.sink.position_at_end(mark_done_bb);
        let st_done = self.sink.const_int(self.t.i32_ty, STATUS_COMPLETED, false);
        self.sink.build_store_aligned(st_done, status_p, 4);
        let ctrl_p0 = self.cont_field(cont, F_CTRL, "ctrl_p0");
        self.sink.build_store_aligned(null_p, ctrl_p0, 8);
        self.sink.build_br(finish_bb);

        self.sink.position_at_end(mark_unwind_bb);
        let st_unwind = self
            .sink
            .const_int(self.t.i32_ty, STATUS_UNWIND_PANIC, false);
        self.sink.build_store_aligned(st_unwind, status_p, 4);
        let ctrl_p1 = self.cont_field(cont, F_CTRL, "ctrl_p1");
        self.sink.build_store_aligned(ctrl, ctrl_p1, 8);
        self.sink.build_br(finish_bb);

        self.sink.position_at_end(finish_bb);
        // OSDCU: pop `cont->boundary_node` from `root->drop_head` on normal continuation exit!
        let bnode = self.cont_field(cont, F_BOUNDARY_NODE, "bnode");
        let bprev_p = self.drop_field(bnode, D_PREV, "bprev_p");
        let bprev = self
            .sink
            .build_load_aligned(self.t.ptr_ty, bprev_p, 8, "bprev");
        let dh_p = self.ctx_field(root, C_DROP_HEAD, "dh_p");
        self.sink.build_store_aligned(bprev, dh_p, 8);
        let parent_p = self.cont_field(cont, F_PARENT, "parent_p");
        let parent = self
            .sink
            .build_load_aligned(self.t.ptr_ty, parent_p, 8, "parent");
        let act_p = self.ctx_field(root, C_ACTIVE_CONT, "act_p");
        self.sink.build_store_aligned(parent, act_p, 8);
        let ev_tail_p = self.cont_field(cont, F_EV_TAIL, "ev_tail_p");
        let ev_tail = self
            .sink
            .build_load_aligned(self.t.ptr_ty, ev_tail_p, 8, "ev_tail");
        let ev_head_p = self.ctx_field(root, C_EV_HEAD, "ev_head_p");
        self.sink.build_store_aligned(ev_tail, ev_head_p, 8);
        let sp_p = self.cont_field(cont, F_SAVED_SP, "sp_p");
        let csp_p = self.cont_field(cont, F_CALLER_SP, "csp_p");
        let caller_sp = self.sink.build_load_aligned(self.t.ptr_ty, csp_p, 8, "csp");
        let _ = self.sink.build_call(
            self.ext.ctx_switch_fn,
            &[sp_p, caller_sp, null_p],
            self.t.ptr_ty,
            "sw",
        );
        self.sink.build_trap();
        self.sink.build_unreachable();
    }

    fn emit_owns_handler(&mut self) {
        let f = self.fns.owns_handler;
        let entry = self.sink.append_block(f, "entry");
        let loop_bb = self.sink.append_block(f, "loop");
        let check_bb = self.sink.append_block(f, "check");
        let check_env_bb = self.sink.append_block(f, "check_env");
        let next_bb = self.sink.append_block(f, "next");
        let found_bb = self.sink.append_block(f, "found");
        let not_found_bb = self.sink.append_block(f, "not_found");

        let cont = self.sink.fn_param(f, 0);
        let hf = self.sink.fn_param(f, 1);
        let he = self.sink.fn_param(f, 2);

        self.sink.position_at_end(entry);
        let i_slot = self.sink.build_alloca(self.t.i64_ty, "i_slot");
        let zero64 = self.sink.const_int(self.t.i64_ty, 0, false);
        self.sink.build_store_aligned(zero64, i_slot, 8);
        let n_p = self.cont_field(cont, F_OWN_COUNT, "n_p");
        let n = self.sink.build_load_aligned(self.t.i64_ty, n_p, 8, "n");
        let arr_p = self.cont_field(cont, F_OWN_HANDLERS, "arr_p");
        let arr = self.sink.build_load_aligned(self.t.ptr_ty, arr_p, 8, "arr");
        self.sink.build_br(loop_bb);

        self.sink.position_at_end(loop_bb);
        let i = self.sink.build_load_aligned(self.t.i64_ty, i_slot, 8, "i");
        let done = self.sink.build_icmp(LlvmCmpPred::Uge, i, n, "done");
        self.sink.build_cond_br(done, not_found_bb, check_bb);

        self.sink.position_at_end(check_bb);
        let slot = self.sink.build_gep(self.t.pair_ty, arr, &[i], "slot");
        let fn_p = self.sink.build_struct_gep(self.t.pair_ty, slot, 0, "fn_p");
        let fn_val = self
            .sink
            .build_load_aligned(self.t.ptr_ty, fn_p, 8, "fn_val");
        let fn_eq = self.sink.build_icmp(LlvmCmpPred::Eq, fn_val, hf, "fn_eq");
        self.sink.build_cond_br(fn_eq, check_env_bb, next_bb);

        self.sink.position_at_end(check_env_bb);
        let env_p = self.sink.build_struct_gep(self.t.pair_ty, slot, 1, "env_p");
        let env_val = self
            .sink
            .build_load_aligned(self.t.ptr_ty, env_p, 8, "env_val");
        let env_eq = self.sink.build_icmp(LlvmCmpPred::Eq, env_val, he, "env_eq");
        self.sink.build_cond_br(env_eq, found_bb, next_bb);

        self.sink.position_at_end(next_bb);
        let one64 = self.sink.const_int(self.t.i64_ty, 1, false);
        let next_i = self.sink.build_int_binop(IntegerOp::Add, i, one64, "ni");
        self.sink.build_store_aligned(next_i, i_slot, 8);
        self.sink.build_br(loop_bb);

        self.sink.position_at_end(found_bb);
        let t1 = self.sink.const_int(self.t.i1_ty, 1, false);
        self.sink.build_ret(t1);

        self.sink.position_at_end(not_found_bb);
        let f0 = self.sink.const_int(self.t.i1_ty, 0, false);
        self.sink.build_ret(f0);
    }

    fn emit_cont_suspend(&mut self) {
        // flurry_cont_suspend(ptr %ctx, ptr %hdl_fn, ptr %hdl_env, ptr %args, ptr %y_ptr, i64 %y_bytes) -> i8
        let f = self.fns.cont_suspend;
        let entry = self.sink.append_block(f, "entry");
        let no_cont_bb = self.sink.append_block(f, "no_cont");
        let check_raw_bb = self.sink.append_block(f, "check_raw");
        let find_loop_bb = self.sink.append_block(f, "find_loop");
        let check_owner_bb = self.sink.append_block(f, "check_owner");
        let step_parent_bb = self.sink.append_block(f, "step_parent");
        let save_bb = self.sink.append_block(f, "save");

        let caller_ctx = self.sink.fn_param(f, 0);
        let handler_fn = self.sink.fn_param(f, 1);
        let handler_env = self.sink.fn_param(f, 2);
        let args_ptr = self.sink.fn_param(f, 3);
        let y_ptr = self.sink.fn_param(f, 4);
        let y_bytes = self.sink.fn_param(f, 5);

        self.sink.position_at_end(entry);
        let cur_slot = self.sink.build_alloca(self.t.ptr_ty, "cur_slot");
        let root = self
            .sink
            .build_call(self.fns.ctx_root, &[caller_ctx], self.t.ptr_ty, "root");
        let act_p = self.ctx_field(root, C_ACTIVE_CONT, "act_p");
        let active = self
            .sink
            .build_load_aligned(self.t.ptr_ty, act_p, 8, "active");
        let null_p = self.sink.const_null(self.t.ptr_ty);
        let has_active = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, active, null_p, "has_active");
        self.sink
            .build_cond_br(has_active, check_raw_bb, no_cont_bb);

        self.sink.position_at_end(no_cont_bb);
        self.sink.build_trap();
        self.sink.build_unreachable();

        self.sink.position_at_end(check_raw_bb);
        self.sink.build_store_aligned(active, cur_slot, 8);
        let raw_n_p = self.cont_field(active, F_OWN_COUNT, "raw_n_p");
        let raw_n = self
            .sink
            .build_load_aligned(self.t.i64_ty, raw_n_p, 8, "raw_n");
        let zero64 = self.sink.const_int(self.t.i64_ty, 0, false);
        let is_raw = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, raw_n, zero64, "is_raw");
        self.sink.build_cond_br(is_raw, save_bb, find_loop_bb);

        self.sink.position_at_end(find_loop_bb);
        let cur = self
            .sink
            .build_load_aligned(self.t.ptr_ty, cur_slot, 8, "cur");
        let cur_nn = self.sink.build_icmp(LlvmCmpPred::Ne, cur, null_p, "cur_nn");
        self.sink.build_cond_br(cur_nn, check_owner_bb, no_cont_bb);

        self.sink.position_at_end(check_owner_bb);
        let cur_n_p = self.cont_field(cur, F_OWN_COUNT, "cur_n_p");
        let cur_n = self
            .sink
            .build_load_aligned(self.t.i64_ty, cur_n_p, 8, "cur_n");
        let cur_is_raw = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, cur_n, zero64, "cur_is_raw");
        let check_owns_bb = self.sink.append_block(f, "check_owns");
        self.sink.build_cond_br(cur_is_raw, save_bb, check_owns_bb);

        self.sink.position_at_end(check_owns_bb);
        let owns = self.sink.build_call(
            self.fns.owns_handler,
            &[cur, handler_fn, handler_env],
            self.t.i1_ty,
            "owns",
        );
        self.sink.build_cond_br(owns, save_bb, step_parent_bb);

        self.sink.position_at_end(step_parent_bb);
        let cp_p = self.cont_field(cur, F_PARENT, "cp_p");
        let cp = self.sink.build_load_aligned(self.t.ptr_ty, cp_p, 8, "cp");
        self.sink.build_store_aligned(cp, cur_slot, 8);
        self.sink.build_br(find_loop_bb);

        self.sink.position_at_end(save_bb);
        let cont = self
            .sink
            .build_load_aligned(self.t.ptr_ty, cur_slot, 8, "cont");
        let cd_p = self.ctx_field(root, C_C_FRAME_DEPTH, "cd_p");
        let cur_c = self
            .sink
            .build_load_aligned(self.t.i64_ty, cd_p, 8, "cur_c");
        let start_c_p = self.cont_field(cont, F_START_C_DEPTH, "start_c_p");
        let start_c = self
            .sink
            .build_load_aligned(self.t.i64_ty, start_c_p, 8, "start_c");
        let crossed = self
            .sink
            .build_icmp(LlvmCmpPred::Ugt, cur_c, start_c, "crossed");
        // A resumed computation can leave C before suspending again. Only
        // the current saved segment determines whether it may be abandoned.
        let cf_p = self.cont_field(cont, F_CROSSED_C, "cf_p");
        let one8 = self.sink.const_int(self.t.i8_ty, 1, false);
        let no_c = self.sink.const_int(self.t.i8_ty, 0, false);
        let crossing = self
            .sink
            .build_select(crossed, one8, no_c, "saved_crossing");
        self.sink.build_store_aligned(crossing, cf_p, 1);
        let status_p = self.cont_field(cont, F_STATUS, "status_p");
        let st_susp = self.sink.const_int(self.t.i32_ty, STATUS_SUSPENDED, false);
        self.sink.build_store_aligned(st_susp, status_p, 4);
        let hf_p = self.cont_field(cont, F_HANDLER_FN, "hf_p");
        self.sink.build_store_aligned(handler_fn, hf_p, 8);
        let he_p = self.cont_field(cont, F_HANDLER_ENV, "he_p");
        self.sink.build_store_aligned(handler_env, he_p, 8);
        let ap_p = self.cont_field(cont, F_ARGS_PTR, "ap_p");
        self.sink.build_store_aligned(args_ptr, ap_p, 8);
        let rp_p = self.cont_field(cont, F_Y_PTR, "rp_p");
        self.sink.build_store_aligned(y_ptr, rp_p, 8);
        let yb_p = self.cont_field(cont, F_Y_BYTES, "yb_p");
        self.sink.build_store_aligned(y_bytes, yb_p, 8);
        let ra_p = self.cont_field(cont, F_RESUME_ACTIVE, "ra_p");
        self.sink.build_store_aligned(active, ra_p, 8);
        // Detach inner evidence sub-chain `[root->ev_head .. cont->ev_tail)` cleanly!
        let ev_head_p = self.ctx_field(root, C_EV_HEAD, "ev_head_p");
        let cur_ev = self
            .sink
            .build_load_aligned(self.t.ptr_ty, ev_head_p, 8, "cur_ev");
        let saved_ev_p = self.cont_field(cont, F_SAVED_EV_HEAD, "saved_ev_p");
        self.sink.build_store_aligned(cur_ev, saved_ev_p, 8);
        let ev_tail_p = self.cont_field(cont, F_EV_TAIL, "ev_tail_p");
        let ev_tail = self
            .sink
            .build_load_aligned(self.t.ptr_ty, ev_tail_p, 8, "ev_tail");
        self.sink.build_store_aligned(ev_tail, ev_head_p, 8);
        // OSDCU: detach `[root->drop_head .. &cont->boundary_node]` into `cont->saved_drop_head`!
        let dh_p = self.ctx_field(root, C_DROP_HEAD, "dh_p");
        let cur_dh = self
            .sink
            .build_load_aligned(self.t.ptr_ty, dh_p, 8, "cur_dh");
        let sdh_p = self.cont_field(cont, F_SAVED_DROP_HEAD, "sdh_p");
        self.sink.build_store_aligned(cur_dh, sdh_p, 8);
        let bnode = self.cont_field(cont, F_BOUNDARY_NODE, "bnode");
        let bprev_p = self.drop_field(bnode, D_PREV, "bprev_p");
        let bprev = self
            .sink
            .build_load_aligned(self.t.ptr_ty, bprev_p, 8, "bprev");
        self.sink.build_store_aligned(bprev, dh_p, 8);
        self.sink.build_store_aligned(null_p, bprev_p, 8);
        let parent_p = self.cont_field(cont, F_PARENT, "parent_p");
        let parent = self
            .sink
            .build_load_aligned(self.t.ptr_ty, parent_p, 8, "parent");
        self.sink.build_store_aligned(parent, act_p, 8);
        let sp_p = self.cont_field(cont, F_SAVED_SP, "sp_p");
        let csp_p = self.cont_field(cont, F_CALLER_SP, "csp_p");
        let caller_sp = self.sink.build_load_aligned(self.t.ptr_ty, csp_p, 8, "csp");
        let _ = self.sink.build_call(
            self.ext.ctx_switch_fn,
            &[sp_p, caller_sp, null_p],
            self.t.ptr_ty,
            "sw",
        );

        // Resumed! Re-resolve `root` from `caller_ctx` because we may have resumed on a NEW root ctx!
        let new_root =
            self.sink
                .build_call(self.fns.ctx_root, &[caller_ctx], self.t.ptr_ty, "new_root");
        let new_status = self
            .sink
            .build_load_aligned(self.t.i32_ty, status_p, 4, "new_st");
        let st_abort = self.sink.const_int(self.t.i32_ty, STATUS_ABORTING, false);
        let st_is_ab = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, new_status, st_abort, "st_ab");
        let new_ab_p = self.ctx_field(new_root, C_ABORT_PENDING, "new_ab_p");
        let ab_flag = self
            .sink
            .build_load_aligned(self.t.i8_ty, new_ab_p, 1, "ab_flag");
        let zero8 = self.sink.const_int(self.t.i8_ty, 0, false);
        let ctx_is_ab = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, ab_flag, zero8, "ctx_ab");
        let aborting = self.sink.build_or(st_is_ab, ctx_is_ab, "aborting");
        let res = self.sink.build_select(aborting, one8, zero8, "res");
        self.sink.build_ret(res);
    }

    // ── 5. Free & Dispatch Loop (Zero TLS) ───────────────────────────────────

    /// A null acquisition entry identifies the Flurry four-word vtable.
    /// Plain C pools retain their existing three words and callback signatures.
    fn branch_slot_pool(
        &mut self,
        f: LlvmFnId,
        pool: LlvmValId,
    ) -> (fcu_iir::LlvmBlockId, fcu_iir::LlvmBlockId) {
        let raw = self.sink.append_block(f, "raw_pool");
        let custom = self.sink.append_block(f, "inspect_pool");
        let slot = self.sink.append_block(f, "slot_pool");
        let null = self.sink.const_null(self.t.ptr_ty);
        let has_pool = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, pool, null, "has_pool");
        self.sink.build_cond_br(has_pool, custom, raw);
        self.sink.position_at_end(custom);
        let first = self
            .sink
            .build_load_aligned(self.t.ptr_ty, pool, 8, "first");
        let extended = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, first, null, "extended");
        self.sink.build_cond_br(extended, slot, raw);
        (raw, slot)
    }

    fn pool_word(&mut self, pool: LlvmValId, word: u64) -> LlvmValId {
        let idx = self.sink.const_int(self.t.i64_ty, word, false);
        let p = self
            .sink
            .build_gep(self.t.ptr_ty, pool, &[idx], "pool_word");
        self.sink
            .build_load_aligned(self.t.ptr_ty, p, 8, "callback_word")
    }

    fn release_acquired_stack(
        &mut self,
        f: LlvmFnId,
        root: LlvmValId,
        receipt_ptr: LlvmValId,
        pool: LlvmValId,
        base: LlvmValId,
        bytes: LlvmValId,
    ) {
        let (raw, slot) = self.branch_slot_pool(f, pool);
        let released = self.sink.append_block(f, "released");
        self.sink.position_at_end(raw);
        self.sink.build_call(
            self.fns.stack_release_ctx,
            &[root, pool, base, bytes],
            self.t.void_ty,
            "",
        );
        self.sink.build_br(released);
        self.sink.position_at_end(slot);
        let callback = self.pool_word(pool, 1);
        let ctx = self.pool_word(pool, 2);
        self.sink.build_indirect_call(
            callback,
            &[ctx, base, bytes, receipt_ptr],
            self.t.void_ty,
            "",
        );
        self.sink.build_br(released);
        self.sink.position_at_end(released);
    }

    fn emit_cont_free(&mut self) {
        // flurry_cont_free(ptr %cont, ptr %root_ctx)
        let f = self.fns.cont_free;
        let entry = self.sink.append_block(f, "entry");
        let free_b_bb = self.sink.append_block(f, "free_b");
        let check_cont_bb = self.sink.append_block(f, "check_cont");
        let free_cont_bb = self.sink.append_block(f, "free_cont");
        let done_bb = self.sink.append_block(f, "done");

        let cont = self.sink.fn_param(f, 0);
        let root_ctx = self.sink.fn_param(f, 1);

        self.sink.position_at_end(entry);
        let receipt_arr_ty = self.sink.define_type(LlvmTypeDesc::Array {
            elem: self.t.i64_ty,
            len: 3,
        });
        let tmp_receipt = self.sink.build_alloca(receipt_arr_ty, "tmp_receipt");
        let base_p = self.cont_field(cont, F_STACK_BASE, "base_p");
        let base = self
            .sink
            .build_load_aligned(self.t.ptr_ty, base_p, 8, "base");
        let bytes_p = self.cont_field(cont, F_STACK_BYTES, "bytes_p");
        let bytes = self
            .sink
            .build_load_aligned(self.t.i64_ty, bytes_p, 8, "bytes");
        let pool_p = self.cont_field(cont, F_POOL, "pool_p");
        let pool = self
            .sink
            .build_load_aligned(self.t.ptr_ty, pool_p, 8, "pool");
        let b_p = self.cont_field(cont, F_B_STORAGE, "b_p");
        let b_buf = self.sink.build_load_aligned(self.t.ptr_ty, b_p, 8, "b_buf");
        // Snapshot the 3-word pool receipt onto S0 before returning the stack slot,
        // because embedded `%flurry.cont` lives inside `[base .. base + bytes)`.
        let cont_receipt = self.cont_field(cont, F_POOL_RECEIPT, "cont_receipt");
        let c24 = self.sink.const_int(self.t.i64_ty, 24, false);
        self.sink.build_memcpy(tmp_receipt, cont_receipt, c24);

        let base_i = self.sink.build_ptr_to_int(base, self.t.i64_ty, "base_i");
        let end_i = self
            .sink
            .build_int_binop(IntegerOp::Add, base_i, bytes, "end_i");
        let cont_i = self.sink.build_ptr_to_int(cont, self.t.i64_ty, "cont_i");
        let cont_ge = self
            .sink
            .build_icmp(LlvmCmpPred::Uge, cont_i, base_i, "cont_ge");
        let cont_lt = self
            .sink
            .build_icmp(LlvmCmpPred::Ult, cont_i, end_i, "cont_lt");
        let cont_embedded = self.sink.build_and(cont_ge, cont_lt, "cont_emb");

        let null_p = self.sink.const_null(self.t.ptr_ty);
        let has_b = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, b_buf, null_p, "has_b");
        let b_i = self.sink.build_ptr_to_int(b_buf, self.t.i64_ty, "b_i");
        let b_ge = self.sink.build_icmp(LlvmCmpPred::Uge, b_i, base_i, "b_ge");
        let b_lt = self.sink.build_icmp(LlvmCmpPred::Ult, b_i, end_i, "b_lt");
        let b_embedded = self.sink.build_and(b_ge, b_lt, "b_emb");
        let false1 = self.sink.const_int(self.t.i1_ty, 0, false);
        let b_heap = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, b_embedded, false1, "b_heap");
        let need_free_b = self.sink.build_and(has_b, b_heap, "need_free_b");
        let need_free_cont =
            self.sink
                .build_icmp(LlvmCmpPred::Eq, cont_embedded, false1, "need_free_cont");

        // Copy pool vtable onto S0 too if `pool` points inside embedded `cont`.
        let tmp_pool = self.sink.build_alloca(self.t.pool_ty, "tmp_pool");
        let has_pool = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, pool, null_p, "has_pool_cp");
        let cp_pool_bb = self.sink.append_block(f, "cp_pool");
        let rel_bb = self.sink.append_block(f, "do_release");
        self.sink.build_cond_br(has_pool, cp_pool_bb, rel_bb);
        self.sink.position_at_end(cp_pool_bb);
        let pv = self.sink.build_load_aligned(self.t.pool_ty, pool, 8, "pv");
        self.sink.build_store_aligned(pv, tmp_pool, 8);
        self.sink.build_br(rel_bb);
        self.sink.position_at_end(rel_bb);
        let safe_pool = self
            .sink
            .build_select(has_pool, tmp_pool, null_p, "safe_pool");

        self.release_acquired_stack(f, root_ctx, tmp_receipt, safe_pool, base, bytes);
        self.sink
            .build_cond_br(need_free_b, free_b_bb, check_cont_bb);

        self.sink.position_at_end(free_b_bb);
        let _ = self
            .sink
            .build_call(self.ext.free_fn, &[b_buf], self.t.void_ty, "");
        self.sink.build_br(check_cont_bb);

        self.sink.position_at_end(check_cont_bb);
        self.sink
            .build_cond_br(need_free_cont, free_cont_bb, done_bb);

        self.sink.position_at_end(free_cont_bb);
        let _ = self
            .sink
            .build_call(self.ext.free_fn, &[cont], self.t.void_ty, "");
        self.sink.build_br(done_bb);

        self.sink.position_at_end(done_bb);
        self.sink.build_ret_void();
    }

    /// Execute a normal, context-free `fastcc void(ptr)` destructor synchronously
    /// on S0. Only the active stack may hand off to its immediate caller. Each
    /// intermediate dispatch loop forwards the same request one level outward.
    fn emit_drop_on_root(&mut self) {
        let f = self.fns.drop_on_root;
        let entry = self.sink.append_block(f, "entry");
        let check = self.sink.append_block(f, "check_active");
        let direct = self.sink.append_block(f, "root_drop");
        let handoff = self.sink.append_block(f, "handoff");
        let ctx = self.sink.fn_param(f, 0);
        let glue = self.sink.fn_param(f, 1);
        let slot = self.sink.fn_param(f, 2);
        self.sink.position_at_end(entry);
        let null = self.sink.const_null(self.t.ptr_ty);
        let root = self
            .sink
            .build_call(self.fns.ctx_root, &[ctx], self.t.ptr_ty, "root");
        let has_ctx = self.sink.build_icmp(LlvmCmpPred::Ne, root, null, "has_ctx");
        self.sink.build_cond_br(has_ctx, check, direct);

        self.sink.position_at_end(check);
        let active_p = self.ctx_field(root, C_ACTIVE_CONT, "active_p");
        let active = self
            .sink
            .build_load_aligned(self.t.ptr_ty, active_p, 8, "active");
        let on_cont = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, active, null, "on_cont");
        self.sink.build_cond_br(on_cont, handoff, direct);

        self.sink.position_at_end(direct);
        self.sink.build_indirect_call_with_cc(
            glue,
            CallConv::FlurryFast,
            &[slot],
            self.t.void_ty,
            "",
        );
        self.sink.build_ret_void();

        self.sink.position_at_end(handoff);
        let glue_p = self.cont_field(active, F_SYNC_GLUE, "glue_p");
        let slot_p = self.cont_field(active, F_SYNC_SLOT, "slot_p");
        self.sink.build_store_aligned(glue, glue_p, 8);
        self.sink.build_store_aligned(slot, slot_p, 8);
        let status_p = self.cont_field(active, F_STATUS, "status_p");
        let prev_status = self
            .sink
            .build_load_aligned(self.t.i32_ty, status_p, 4, "prev_status");
        let request = self.sink.const_int(self.t.i32_ty, STATUS_SYNC_DROP, false);
        self.sink.build_store_aligned(request, status_p, 4);
        let parent_p = self.cont_field(active, F_PARENT, "parent_p");
        let parent = self
            .sink
            .build_load_aligned(self.t.ptr_ty, parent_p, 8, "parent");
        self.sink.build_store_aligned(parent, active_p, 8);
        let sp_p = self.cont_field(active, F_SAVED_SP, "sp_p");
        let csp_p = self.cont_field(active, F_CALLER_SP, "csp_p");
        let caller_sp = self
            .sink
            .build_load_aligned(self.t.ptr_ty, csp_p, 8, "caller_sp");
        self.sink.build_call(
            self.ext.ctx_switch_fn,
            &[sp_p, caller_sp, null],
            self.t.ptr_ty,
            "handoff_switch",
        );

        // The caller returned directly to this frame. No user continuation
        // was consumed, and neither evidence nor the Drop chain was detached.
        self.sink.build_store_aligned(active, active_p, 8);
        self.sink.build_store_aligned(prev_status, status_p, 4);
        self.sink.build_store_aligned(null, glue_p, 8);
        self.sink.build_store_aligned(null, slot_p, 8);
        self.sink.build_ret_void();
    }

    fn emit_dispatch_loop(&mut self) {
        // flurry_cont_dispatch_loop(ptr %cont, ptr %out_b_ptr, ptr %caller_ctx) -> ptr
        // A handler may itself suspend its parent stack, e.g. to forward a
        // request. Keep the rebindable caller context across every switch
        // and resolve its root only when we need the current root's fields.
        let f = self.fns.dispatch_loop;
        let entry = self.sink.append_block(f, "entry");
        let loop_bb = self.sink.append_block(f, "loop_head");
        let sync_drop_bb = self.sink.append_block(f, "sync_drop");
        let check_suspended_bb = self.sink.append_block(f, "check_suspended");
        let dispatch_bb = self.sink.append_block(f, "dispatch");
        let resume_bb = self.sink.append_block(f, "resume_cont");
        let trap_bb = self.sink.append_block(f, "unexpected_ctrl");
        let do_switch_bb = self.sink.append_block(f, "do_switch");
        let arm_done_bb = self.sink.append_block(f, "arm_done");
        let finished_bb = self.sink.append_block(f, "finished");
        let panic_unwind_bb = self.sink.append_block(f, "panic_unwind");
        let copy_b_bb = self.sink.append_block(f, "copy_b");
        let memcpy_b_bb = self.sink.append_block(f, "memcpy_b");
        let cleanup_bb = self.sink.append_block(f, "cleanup_cont");

        let cont = self.sink.fn_param(f, 0);
        let out_b_ptr = self.sink.fn_param(f, 1);
        let caller_ctx = self.sink.fn_param(f, 2);

        self.sink.position_at_end(entry);
        let resumed_slot = self.sink.build_alloca(self.t.i8_ty, "resumed_slot");
        let status_p = self.cont_field(cont, F_STATUS, "status_p");
        self.sink.build_br(loop_bb);

        self.sink.position_at_end(loop_bb);
        let status = self
            .sink
            .build_load_aligned(self.t.i32_ty, status_p, 4, "status");
        let request = self.sink.const_int(self.t.i32_ty, STATUS_SYNC_DROP, false);
        let is_drop = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, status, request, "is_drop");
        self.sink
            .build_cond_br(is_drop, sync_drop_bb, check_suspended_bb);

        self.sink.position_at_end(sync_drop_bb);
        let glue_p = self.cont_field(cont, F_SYNC_GLUE, "glue_p");
        let slot_p = self.cont_field(cont, F_SYNC_SLOT, "slot_p");
        let glue = self
            .sink
            .build_load_aligned(self.t.ptr_ty, glue_p, 8, "glue");
        let slot = self
            .sink
            .build_load_aligned(self.t.ptr_ty, slot_p, 8, "slot");
        // A resumed outer continuation may have rebound the inner context
        // to a different root since this dispatch loop was first entered.
        let inner_ctx = self.cont_field(cont, F_INNER_CTX, "inner_ctx");
        self.sink.build_call(
            self.fns.drop_on_root,
            &[inner_ctx, glue, slot],
            self.t.void_ty,
            "",
        );
        let csp_p = self.cont_field(cont, F_CALLER_SP, "drop_csp_p");
        let sp_p = self.cont_field(cont, F_SAVED_SP, "drop_sp_p");
        let sp = self
            .sink
            .build_load_aligned(self.t.ptr_ty, sp_p, 8, "drop_sp");
        let null = self.sink.const_null(self.t.ptr_ty);
        self.sink.build_call(
            self.ext.ctx_switch_fn,
            &[csp_p, sp, null],
            self.t.ptr_ty,
            "drop_switch",
        );
        self.sink.build_br(loop_bb);

        self.sink.position_at_end(check_suspended_bb);
        let st_susp = self.sink.const_int(self.t.i32_ty, STATUS_SUSPENDED, false);
        let is_susp = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, status, st_susp, "is_susp");
        self.sink.build_cond_br(is_susp, dispatch_bb, finished_bb);

        self.sink.position_at_end(dispatch_bb);
        let hf_p = self.cont_field(cont, F_HANDLER_FN, "hf_p");
        let hf = self.sink.build_load_aligned(self.t.ptr_ty, hf_p, 8, "hf");
        let he_p = self.cont_field(cont, F_HANDLER_ENV, "he_p");
        let he = self.sink.build_load_aligned(self.t.ptr_ty, he_p, 8, "he");
        let ap_p = self.cont_field(cont, F_ARGS_PTR, "ap_p");
        let ap = self.sink.build_load_aligned(self.t.ptr_ty, ap_p, 8, "ap");
        let rp_p = self.cont_field(cont, F_Y_PTR, "rp_p");
        let rp = self.sink.build_load_aligned(self.t.ptr_ty, rp_p, 8, "rp");
        let zero8 = self.sink.const_int(self.t.i8_ty, 0, false);
        self.sink.build_store_aligned(zero8, resumed_slot, 1);

        let h_ctrl = self.sink.build_indirect_call(
            hf,
            &[he, ap, cont, rp, out_b_ptr, resumed_slot, caller_ctx],
            self.t.ptr_ty,
            "h_ctrl",
        );
        let resumed = self
            .sink
            .build_load_aligned(self.t.i8_ty, resumed_slot, 1, "resumed");
        let did_resume = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, resumed, zero8, "did_resume");
        self.sink.build_cond_br(did_resume, resume_bb, arm_done_bb);

        self.sink.position_at_end(resume_bb);
        let null_p = self.sink.const_null(self.t.ptr_ty);
        let h_ok = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, h_ctrl, null_p, "h_ok");
        self.sink.build_cond_br(h_ok, do_switch_bb, trap_bb);

        self.sink.position_at_end(trap_bb);
        self.sink.build_trap();
        self.sink.build_unreachable();

        self.sink.position_at_end(do_switch_bb);
        let root_ctx = self.sink.build_call(
            self.fns.ctx_root,
            &[caller_ctx],
            self.t.ptr_ty,
            "resume_root",
        );
        let st_run = self.sink.const_int(self.t.i32_ty, STATUS_RUNNING, false);
        self.sink.build_store_aligned(st_run, status_p, 4);
        let _ = self
            .sink
            .build_call(self.fns.rebind_cont, &[cont, root_ctx], self.t.void_ty, "");
        let act_p = self.ctx_field(root_ctx, C_ACTIVE_CONT, "act_p");
        let prev_active = self
            .sink
            .build_load_aligned(self.t.ptr_ty, act_p, 8, "prev_act");
        let parent_p = self.cont_field(cont, F_PARENT, "parent_p");
        self.sink.build_store_aligned(prev_active, parent_p, 8);
        let ra_p = self.cont_field(cont, F_RESUME_ACTIVE, "ra_p");
        let ra = self.sink.build_load_aligned(self.t.ptr_ty, ra_p, 8, "ra");
        let has_ra = self.sink.build_icmp(LlvmCmpPred::Ne, ra, null_p, "has_ra");
        let next_active = self.sink.build_select(has_ra, ra, cont, "next_active");
        self.sink.build_store_aligned(next_active, act_p, 8);
        let csp_p = self.cont_field(cont, F_CALLER_SP, "csp_p");
        let sp_p = self.cont_field(cont, F_SAVED_SP, "sp_p");
        let sp = self.sink.build_load_aligned(self.t.ptr_ty, sp_p, 8, "sp");
        let _ = self.sink.build_call(
            self.ext.ctx_switch_fn,
            &[csp_p, sp, null_p],
            self.t.ptr_ty,
            "sw",
        );
        self.sink.build_br(loop_bb);

        self.sink.position_at_end(arm_done_bb);
        self.sink.build_ret(h_ctrl);

        self.sink.position_at_end(finished_bb);
        let root_ctx = self.sink.build_call(
            self.fns.ctx_root,
            &[caller_ctx],
            self.t.ptr_ty,
            "finish_root",
        );
        let ctrl_p = self.cont_field(cont, F_CTRL, "ctrl_p");
        let ctrl = self
            .sink
            .build_load_aligned(self.t.ptr_ty, ctrl_p, 8, "ctrl");
        let st_panic = self
            .sink
            .const_int(self.t.i32_ty, STATUS_UNWIND_PANIC, false);
        let is_panic = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, status, st_panic, "is_panic");
        let ok = self.sink.build_icmp(LlvmCmpPred::Eq, ctrl, null_p, "ok");
        self.sink
            .build_cond_br(is_panic, panic_unwind_bb, copy_b_bb);

        self.sink.position_at_end(panic_unwind_bb);
        // OSDCU Path B: run New Abort drop-chain unwinding on outer stack S0 while S is frozen!
        let sdh_p = self.cont_field(cont, F_SAVED_DROP_HEAD, "sdh_p");
        let saved_dh = self
            .sink
            .build_load_aligned(self.t.ptr_ty, sdh_p, 8, "saved_dh");
        let bnode = self.cont_field(cont, F_BOUNDARY_NODE, "bnode");
        let _ = self.sink.build_call(
            self.fns.osdc_unwind,
            &[root_ctx, saved_dh, bnode],
            self.t.void_ty,
            "",
        );
        let sf_p = self.ctx_field(root_ctx, C_STATE_FLAGS, "sf_p");
        let sf_cur = self
            .sink
            .build_load_aligned(self.t.i32_ty, sf_p, 4, "sf_cur");
        let clear_ab = self.sink.const_int(
            self.t.i32_ty,
            (!(STATE_UNWINDING_ABORT as u32)) as u64,
            false,
        );
        let sf_next = self.sink.build_and(sf_cur, clear_ab, "sf_next");
        self.sink.build_store_aligned(sf_next, sf_p, 4);
        self.sink.build_br(cleanup_bb);

        self.sink.position_at_end(copy_b_bb);
        let bb_p = self.cont_field(cont, F_B_BYTES, "bb_p");
        let b_bytes = self
            .sink
            .build_load_aligned(self.t.i64_ty, bb_p, 8, "b_bytes");
        let zero64 = self.sink.const_int(self.t.i64_ty, 0, false);
        let has_bytes = self
            .sink
            .build_icmp(LlvmCmpPred::Ugt, b_bytes, zero64, "has_bytes");
        let has_out = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, out_b_ptr, null_p, "has_out");
        let do_copy0 = self.sink.build_and(ok, has_bytes, "do_copy0");
        let do_copy = self.sink.build_and(do_copy0, has_out, "do_copy");
        self.sink.build_cond_br(do_copy, memcpy_b_bb, cleanup_bb);

        self.sink.position_at_end(memcpy_b_bb);
        let b_buf_p = self.cont_field(cont, F_B_STORAGE, "b_buf_p");
        let b_buf = self
            .sink
            .build_load_aligned(self.t.ptr_ty, b_buf_p, 8, "b_buf");
        self.sink.build_memcpy(out_b_ptr, b_buf, b_bytes);
        self.sink.build_br(cleanup_bb);

        self.sink.position_at_end(cleanup_bb);
        let _ = self
            .sink
            .build_call(self.fns.cont_free, &[cont, root_ctx], self.t.void_ty, "");
        self.sink.build_ret(ctrl);
    }

    // ── 6. Boundary Runner (`flurry_cap_run_*`, Zero TLS) ────────────────────

    fn emit_cap_run_sized(&mut self) {
        let f = self.fns.cap_run_sized;
        let entry = self.sink.append_block(f, "entry");
        let oom_stack_bb = self.sink.append_block(f, "oom_stack");
        let check_layout_bb = self.sink.append_block(f, "check_layout");
        let embed_bb = self.sink.append_block(f, "embed_meta");
        let heap_bb = self.sink.append_block(f, "heap_meta");
        let heap_check_b_bb = self.sink.append_block(f, "heap_check_b");
        let heap_alloc_b_bb = self.sink.append_block(f, "heap_alloc_b");
        let heap_no_b_bb = self.sink.append_block(f, "heap_no_b");
        let frame_bb = self.sink.append_block(f, "init_frame");
        let oom_free_stack_bb = self.sink.append_block(f, "oom_free_stack");
        let oom_free_b_bb = self.sink.append_block(f, "oom_free_b");
        let oom_free_cont_bb = self.sink.append_block(f, "oom_free_cont");
        let oom_ret_bb = self.sink.append_block(f, "oom_ret");
        let setup_bb = self.sink.append_block(f, "setup");

        let entry_fn = self.sink.fn_param(f, 0);
        let entry_env = self.sink.fn_param(f, 1);
        let out_b_ptr = self.sink.fn_param(f, 2);
        let b_bytes = self.sink.fn_param(f, 3);
        let own_handlers = self.sink.fn_param(f, 4);
        let own_count = self.sink.fn_param(f, 5);
        let caller_ctx = self.sink.fn_param(f, 6);
        let requested_stack_bytes = self.sink.fn_param(f, 7);

        self.sink.position_at_end(entry);
        let actual_bytes_slot = self.sink.build_alloca(self.t.i64_ty, "actual_bytes_slot");
        let receipt_arr_ty = self.sink.define_type(LlvmTypeDesc::Array {
            elem: self.t.i64_ty,
            len: 3,
        });
        let tmp_receipt = self.sink.build_alloca(receipt_arr_ty, "tmp_receipt");
        let cont_slot = self.sink.build_alloca(self.t.ptr_ty, "cont_slot");
        let b_storage_slot = self.sink.build_alloca(self.t.ptr_ty, "b_storage_slot");
        let frame_bytes_slot = self.sink.build_alloca(self.t.i64_ty, "frame_bytes_slot");
        let heap_allocated_slot = self.sink.build_alloca(self.t.i1_ty, "heap_alloc_slot");
        let null_p = self.sink.const_null(self.t.ptr_ty);
        let zero64 = self.sink.const_int(self.t.i64_ty, 0, false);
        let false1 = self.sink.const_int(self.t.i1_ty, 0, false);
        let true1 = self.sink.const_int(self.t.i1_ty, 1, false);
        self.sink.build_store_aligned(null_p, cont_slot, 8);
        self.sink.build_store_aligned(null_p, b_storage_slot, 8);
        self.sink
            .build_store_aligned(false1, heap_allocated_slot, 1);
        self.sink.build_store_aligned(zero64, actual_bytes_slot, 8);

        // Acquire the continuation stack slot FIRST so `%flurry.cont` and `F_B_STORAGE`
        // can be embedded directly at the top of the slot with zero `malloc`/`free`!
        let root = self
            .sink
            .build_call(self.fns.ctx_root, &[caller_ctx], self.t.ptr_ty, "root");
        let pool_field_p = self.ctx_field(root, C_STACK_POOL, "pool_fp");
        let pool = self
            .sink
            .build_load_aligned(self.t.ptr_ty, pool_field_p, 8, "pool");
        let (raw, slot) = self.branch_slot_pool(f, pool);
        let acquired = self.sink.append_block(f, "acquired");
        self.sink.position_at_end(slot);
        let callback = self.pool_word(pool, 3);
        let ctx = self.pool_word(pool, 2);
        let slot_base = self.sink.build_indirect_call(
            callback,
            &[ctx, requested_stack_bytes, actual_bytes_slot, tmp_receipt],
            self.t.ptr_ty,
            "slot_base",
        );
        self.sink.build_br(acquired);
        self.sink.position_at_end(raw);
        let raw_base = self.sink.build_call(
            self.fns.stack_acquire_ctx,
            &[root, pool, requested_stack_bytes, actual_bytes_slot],
            self.t.ptr_ty,
            "base",
        );
        self.sink.build_br(acquired);
        self.sink.position_at_end(acquired);
        let base = self.sink.build_phi(
            self.t.ptr_ty,
            &[(raw_base, raw), (slot_base, slot)],
            "acquired_base",
        );
        let base_ok = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, base, null_p, "base_ok");
        self.sink
            .build_cond_br(base_ok, check_layout_bb, oom_stack_bb);

        self.sink.position_at_end(oom_stack_bb);
        let fail0 = self.failure_ctrl_ptr();
        self.sink.build_ret(fail0);

        self.sink.position_at_end(check_layout_bb);
        let actual_bytes =
            self.sink
                .build_load_aligned(self.t.i64_ty, actual_bytes_slot, 8, "actual_bytes");
        let (top_i, enough) = self.stack_window(base, actual_bytes, requested_stack_bytes);
        let choose_meta_bb = self.sink.append_block(f, "choose_meta");
        self.sink
            .build_cond_br(enough, choose_meta_bb, oom_free_stack_bb);

        self.sink.position_at_end(choose_meta_bb);
        let c15 = self.sink.const_int(self.t.i64_ty, 15, false);
        let mask16 = self.sink.const_int(self.t.i64_ty, (-16i64) as u64, true);
        let cont_sz = self.sink.build_sizeof(self.t.cont_ty, "cont_sz");
        let cont_sz_p15 = self
            .sink
            .build_int_binop(IntegerOp::Add, cont_sz, c15, "cont_p15");
        let cont_sz_al = self.sink.build_and(cont_sz_p15, mask16, "cont_al");
        let b_p15 = self
            .sink
            .build_int_binop(IntegerOp::Add, b_bytes, c15, "b_p15");
        let b_sz_al = self.sink.build_and(b_p15, mask16, "b_al");
        let meta_bytes =
            self.sink
                .build_int_binop(IntegerOp::Add, cont_sz_al, b_sz_al, "meta_bytes");
        let base_i = self.sink.build_ptr_to_int(base, self.t.i64_ty, "base_i");
        let usable_total =
            self.sink
                .build_int_binop(IntegerOp::Subtract, top_i, base_i, "usable_total");
        let min_stk = self.sink.const_int(self.t.i64_ty, 256, false);
        let req_gt_min = self.sink.build_icmp(
            LlvmCmpPred::Ugt,
            requested_stack_bytes,
            min_stk,
            "req_gt_min",
        );
        let min_needed_stk =
            self.sink
                .build_select(req_gt_min, requested_stack_bytes, min_stk, "min_needed_stk");
        let total_needed =
            self.sink
                .build_int_binop(IntegerOp::Add, meta_bytes, min_needed_stk, "total_needed");
        let no_wrap = self
            .sink
            .build_icmp(LlvmCmpPred::Uge, total_needed, meta_bytes, "no_wrap");
        let fits_embed =
            self.sink
                .build_icmp(LlvmCmpPred::Uge, usable_total, total_needed, "fits_embed");
        let can_embed = self.sink.build_and(no_wrap, fits_embed, "can_embed");
        self.sink.build_cond_br(can_embed, embed_bb, heap_bb);

        // Fast path: embed `%flurry.cont` and `F_B_STORAGE` directly at the top of the stack slot!
        self.sink.position_at_end(embed_bb);
        let emb_cont_i =
            self.sink
                .build_int_binop(IntegerOp::Subtract, top_i, cont_sz_al, "emb_cont_i");
        let emb_cont = self
            .sink
            .build_int_to_ptr(emb_cont_i, self.t.ptr_ty, "emb_cont");
        let emb_b_i = self
            .sink
            .build_int_binop(IntegerOp::Subtract, top_i, meta_bytes, "emb_b_i");
        let emb_b_raw = self
            .sink
            .build_int_to_ptr(emb_b_i, self.t.ptr_ty, "emb_b_raw");
        let b_nz_e = self
            .sink
            .build_icmp(LlvmCmpPred::Ugt, b_bytes, zero64, "b_nz_e");
        let emb_b = self.sink.build_select(b_nz_e, emb_b_raw, null_p, "emb_b");
        let emb_frame_bytes =
            self.sink
                .build_int_binop(IntegerOp::Subtract, usable_total, meta_bytes, "emb_frame_b");
        self.sink.build_store_aligned(emb_cont, cont_slot, 8);
        self.sink.build_store_aligned(emb_b, b_storage_slot, 8);
        self.sink
            .build_store_aligned(emb_frame_bytes, frame_bytes_slot, 8);
        self.sink
            .build_store_aligned(false1, heap_allocated_slot, 1);
        self.sink.build_br(frame_bb);

        // Fallback path: stack slot is too tight for embedded metadata; use heap `malloc`.
        self.sink.position_at_end(heap_bb);
        let heap_cont =
            self.sink
                .build_call(self.ext.malloc_fn, &[cont_sz], self.t.ptr_ty, "heap_cont");
        self.sink.build_store_aligned(heap_cont, cont_slot, 8);
        self.sink
            .build_store_aligned(actual_bytes, frame_bytes_slot, 8);
        self.sink.build_store_aligned(true1, heap_allocated_slot, 1);
        let hcont_ok = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, heap_cont, null_p, "hcont_ok");
        self.sink
            .build_cond_br(hcont_ok, heap_check_b_bb, oom_free_stack_bb);

        self.sink.position_at_end(heap_check_b_bb);
        let b_nz = self
            .sink
            .build_icmp(LlvmCmpPred::Ugt, b_bytes, zero64, "b_nz");
        self.sink.build_cond_br(b_nz, heap_alloc_b_bb, heap_no_b_bb);

        self.sink.position_at_end(heap_alloc_b_bb);
        let b_mem = self
            .sink
            .build_call(self.ext.malloc_fn, &[b_bytes], self.t.ptr_ty, "b_mem");
        self.sink.build_store_aligned(b_mem, b_storage_slot, 8);
        let b_ok = self.sink.build_icmp(LlvmCmpPred::Ne, b_mem, null_p, "b_ok");
        self.sink.build_cond_br(b_ok, frame_bb, oom_free_stack_bb);

        self.sink.position_at_end(heap_no_b_bb);
        self.sink.build_store_aligned(null_p, b_storage_slot, 8);
        self.sink.build_br(frame_bb);

        self.sink.position_at_end(frame_bb);
        let frame_bytes =
            self.sink
                .build_load_aligned(self.t.i64_ty, frame_bytes_slot, 8, "frame_bytes");
        let cont_entry_ptr = self.sink.fn_ptr_val(self.fns.cont_entry);
        let init_sp = self.sink.build_call(
            self.fns.init_frame,
            &[base, frame_bytes, cont_entry_ptr],
            self.t.ptr_ty,
            "init_sp",
        );
        let initialized = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, init_sp, null_p, "initialized");
        self.sink
            .build_cond_br(initialized, setup_bb, oom_free_stack_bb);

        self.sink.position_at_end(oom_free_stack_bb);
        let oom_bytes = self
            .sink
            .build_load_aligned(self.t.i64_ty, actual_bytes_slot, 8, "oom_b");
        self.release_acquired_stack(f, root, tmp_receipt, pool, base, oom_bytes);
        let was_heap =
            self.sink
                .build_load_aligned(self.t.i1_ty, heap_allocated_slot, 1, "was_heap");
        self.sink.build_cond_br(was_heap, oom_free_b_bb, oom_ret_bb);

        self.sink.position_at_end(oom_free_b_bb);
        let oom_b = self
            .sink
            .build_load_aligned(self.t.ptr_ty, b_storage_slot, 8, "oom_b_ptr");
        let oom_b_nn = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, oom_b, null_p, "oom_b_nn");
        let do_free_b_bb = self.sink.append_block(f, "do_oom_free_b");
        self.sink
            .build_cond_br(oom_b_nn, do_free_b_bb, oom_free_cont_bb);
        self.sink.position_at_end(do_free_b_bb);
        let _ = self
            .sink
            .build_call(self.ext.free_fn, &[oom_b], self.t.void_ty, "");
        self.sink.build_br(oom_free_cont_bb);

        self.sink.position_at_end(oom_free_cont_bb);
        let oom_c = self
            .sink
            .build_load_aligned(self.t.ptr_ty, cont_slot, 8, "oom_c_ptr");
        let oom_c_nn = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, oom_c, null_p, "oom_c_nn");
        let do_free_c_bb = self.sink.append_block(f, "do_oom_free_c");
        self.sink.build_cond_br(oom_c_nn, do_free_c_bb, oom_ret_bb);
        self.sink.position_at_end(do_free_c_bb);
        let _ = self
            .sink
            .build_call(self.ext.free_fn, &[oom_c], self.t.void_ty, "");
        self.sink.build_br(oom_ret_bb);

        self.sink.position_at_end(oom_ret_bb);
        let fail2 = self.failure_ctrl_ptr();
        self.sink.build_ret(fail2);

        self.sink.position_at_end(setup_bb);
        let cont = self
            .sink
            .build_load_aligned(self.t.ptr_ty, cont_slot, 8, "cont");
        let b_storage = self
            .sink
            .build_load_aligned(self.t.ptr_ty, b_storage_slot, 8, "b_storage");
        let cont_receipt_dst = self.cont_field(cont, F_POOL_RECEIPT, "cont_receipt_dst");
        let c24 = self.sink.const_int(self.t.i64_ty, 24, false);
        self.sink.build_memcpy(cont_receipt_dst, tmp_receipt, c24);
        let sp_p = self.cont_field(cont, F_SAVED_SP, "sp_p");
        self.sink.build_store_aligned(init_sp, sp_p, 8);
        let base_p = self.cont_field(cont, F_STACK_BASE, "base_p");
        self.sink.build_store_aligned(base, base_p, 8);
        let bytes_p = self.cont_field(cont, F_STACK_BYTES, "bytes_p");
        self.sink.build_store_aligned(actual_bytes, bytes_p, 8);
        let pool_p = self.cont_field(cont, F_POOL, "pool_p");
        let has_custom_pool = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, pool, null_p, "has_cpool");
        let copy_pool_bb = self.sink.append_block(f, "copy_pool_vt");
        let no_pool_bb = self.sink.append_block(f, "no_pool_vt");
        let pool_done_bb = self.sink.append_block(f, "pool_vt_done");
        self.sink
            .build_cond_br(has_custom_pool, copy_pool_bb, no_pool_bb);

        self.sink.position_at_end(copy_pool_bb);
        // Copy `{ acquire, release, ctx }` by value into `cont->pool_vtable` so escaped
        // continuations never retain a dangling pointer to a caller's stack-allocated vtable!
        let vt_dst = self.cont_field(cont, F_POOL_VTABLE, "vt_dst");
        let vt_val = self
            .sink
            .build_load_aligned(self.t.pool_ty, pool, 8, "vt_val");
        self.sink.build_store_aligned(vt_val, vt_dst, 8);
        self.sink.build_store_aligned(vt_dst, pool_p, 8);
        self.sink.build_br(pool_done_bb);

        self.sink.position_at_end(no_pool_bb);
        self.sink.build_store_aligned(null_p, pool_p, 8);
        self.sink.build_br(pool_done_bb);

        self.sink.position_at_end(pool_done_bb);
        let status_p = self.cont_field(cont, F_STATUS, "status_p");
        let st_run = self.sink.const_int(self.t.i32_ty, STATUS_RUNNING, false);
        self.sink.build_store_aligned(st_run, status_p, 4);
        let b_p = self.cont_field(cont, F_B_STORAGE, "b_p");
        self.sink.build_store_aligned(b_storage, b_p, 8);
        let bb_p = self.cont_field(cont, F_B_BYTES, "bb_p");
        self.sink.build_store_aligned(b_bytes, bb_p, 8);
        let ctrl_p = self.cont_field(cont, F_CTRL, "ctrl_p");
        self.sink.build_store_aligned(null_p, ctrl_p, 8);
        let ef_p = self.cont_field(cont, F_ENTRY_FN, "ef_p");
        self.sink.build_store_aligned(entry_fn, ef_p, 8);
        let ee_p = self.cont_field(cont, F_ENTRY_ENV, "ee_p");
        self.sink.build_store_aligned(entry_env, ee_p, 8);
        let cf_p = self.cont_field(cont, F_CROSSED_C, "cf_p");
        let zero8 = self.sink.const_int(self.t.i8_ty, 0, false);
        self.sink.build_store_aligned(zero8, cf_p, 1);
        let cd_field_p = self.ctx_field(root, C_C_FRAME_DEPTH, "cd_fp");
        let c_depth = self
            .sink
            .build_load_aligned(self.t.i64_ty, cd_field_p, 8, "c_depth");
        let cd_p = self.cont_field(cont, F_START_C_DEPTH, "cd_p");
        self.sink.build_store_aligned(c_depth, cd_p, 8);
        let tid_i = self.sink.build_ptr_to_int(root, self.t.i64_ty, "tid_i");
        let tid_p = self.cont_field(cont, F_ORIGIN_TID, "tid_p");
        self.sink.build_store_aligned(tid_i, tid_p, 8);
        let inner_ctx = self.cont_field(cont, F_INNER_CTX, "inner_ctx");
        let _ = self
            .sink
            .build_call(self.fns.ctx_init, &[inner_ctx, pool], self.t.void_ty, "");
        let ic_root_p = self.ctx_field(inner_ctx, C_ROOT, "ic_root_p");
        self.sink.build_store_aligned(root, ic_root_p, 8);
        let or_p = self.cont_field(cont, F_ORIGIN_ROOT, "or_p");
        self.sink.build_store_aligned(root, or_p, 8);
        let ev_head_p = self.ctx_field(root, C_EV_HEAD, "ev_head_p");
        let cur_ev = self
            .sink
            .build_load_aligned(self.t.ptr_ty, ev_head_p, 8, "cur_ev");
        let ev_tail_p = self.cont_field(cont, F_EV_TAIL, "ev_tail_p");
        self.sink.build_store_aligned(cur_ev, ev_tail_p, 8);
        let saved_ev_p = self.cont_field(cont, F_SAVED_EV_HEAD, "saved_ev_p");
        self.sink.build_store_aligned(cur_ev, saved_ev_p, 8);
        let oh_p = self.cont_field(cont, F_OWN_HANDLERS, "oh_p");
        self.sink.build_store_aligned(own_handlers, oh_p, 8);
        let oc_p = self.cont_field(cont, F_OWN_COUNT, "oc_p");
        self.sink.build_store_aligned(own_count, oc_p, 8);
        let ra_p = self.cont_field(cont, F_RESUME_ACTIVE, "ra_p");
        self.sink.build_store_aligned(cont, ra_p, 8);
        let act_p = self.ctx_field(root, C_ACTIVE_CONT, "act_p");
        let prev_active = self
            .sink
            .build_load_aligned(self.t.ptr_ty, act_p, 8, "prev_act");
        let parent_p = self.cont_field(cont, F_PARENT, "parent_p");
        self.sink.build_store_aligned(prev_active, parent_p, 8);
        self.sink.build_store_aligned(cont, act_p, 8);
        // OSDCU: initialize `cont->boundary_node` sentinel and push onto `root->drop_head`!
        let dh_p = self.ctx_field(root, C_DROP_HEAD, "dh_p");
        let prev_dh = self
            .sink
            .build_load_aligned(self.t.ptr_ty, dh_p, 8, "prev_dh");
        let bnode = self.cont_field(cont, F_BOUNDARY_NODE, "bnode");
        let bd0 = self.drop_field(bnode, D_PREV, "bd_prev");
        self.sink.build_store_aligned(prev_dh, bd0, 8);
        let bd1 = self.drop_field(bnode, D_THUNK, "bd_thunk");
        self.sink.build_store_aligned(null_p, bd1, 8);
        let bd2 = self.drop_field(bnode, D_FRAME_PTR, "bd_cont");
        self.sink.build_store_aligned(cont, bd2, 8);
        let z32 = self.sink.const_int(self.t.i32_ty, 0, false);
        let bd3 = self.drop_field(bnode, D_LIVE_STATE, "bd_ls");
        self.sink.build_store_aligned(z32, bd3, 4);
        let k_bnd = self
            .sink
            .const_int(self.t.i32_ty, DROP_KIND_BOUNDARY, false);
        let bd4 = self.drop_field(bnode, D_KIND_FLAGS, "bd_kind");
        self.sink.build_store_aligned(k_bnd, bd4, 4);
        self.sink.build_store_aligned(bnode, dh_p, 8);
        let sdh_p = self.cont_field(cont, F_SAVED_DROP_HEAD, "sdh_p");
        self.sink.build_store_aligned(bnode, sdh_p, 8);

        let csp_p = self.cont_field(cont, F_CALLER_SP, "csp_p");
        let _ = self.sink.build_call(
            self.ext.ctx_switch_fn,
            &[csp_p, init_sp, cont],
            self.t.ptr_ty,
            "sw",
        );
        let ctrl = self.sink.build_call(
            self.fns.dispatch_loop,
            &[cont, out_b_ptr, caller_ctx],
            self.t.ptr_ty,
            "ctrl",
        );
        self.sink.build_ret(ctrl);
    }

    fn emit_cap_run_wrappers(&mut self) {
        // flurry_cap_run_with_handlers -> active pool default stack size
        {
            let f = self.fns.cap_run_with_handlers;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let p0 = self.sink.fn_param(f, 0);
            let p1 = self.sink.fn_param(f, 1);
            let p2 = self.sink.fn_param(f, 2);
            let p3 = self.sink.fn_param(f, 3);
            let p4 = self.sink.fn_param(f, 4);
            let p5 = self.sink.fn_param(f, 5);
            let p6 = self.sink.fn_param(f, 6);
            let sz = self.sink.const_int(self.t.i64_ty, 0, false);
            let ctrl = self.sink.build_call(
                self.fns.cap_run_sized,
                &[p0, p1, p2, p3, p4, p5, p6, sz],
                self.t.ptr_ty,
                "ctrl",
            );
            self.sink.build_ret(ctrl);
        }
        // flurry_cap_run_bounded_with_handlers -> bounded 64 KiB stack
        {
            let f = self.fns.cap_run_bounded;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let p0 = self.sink.fn_param(f, 0);
            let p1 = self.sink.fn_param(f, 1);
            let p2 = self.sink.fn_param(f, 2);
            let p3 = self.sink.fn_param(f, 3);
            let p4 = self.sink.fn_param(f, 4);
            let p5 = self.sink.fn_param(f, 5);
            let p6 = self.sink.fn_param(f, 6);
            let sz = self
                .sink
                .const_int(self.t.i64_ty, BOUNDED_STACK_BYTES, false);
            let ctrl = self.sink.build_call(
                self.fns.cap_run_sized,
                &[p0, p1, p2, p3, p4, p5, p6, sz],
                self.t.ptr_ty,
                "ctrl",
            );
            self.sink.build_ret(ctrl);
        }
        // flurry_cap_run(entry_fn, entry_env, out_b, b_bytes, legacy_task):
        // Stack-allocates a local Zero-TLS `%flurry.ctx` initialized with `legacy_task.pool`!
        {
            let f = self.fns.cap_run;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let p0 = self.sink.fn_param(f, 0);
            let p1 = self.sink.fn_param(f, 1);
            let p2 = self.sink.fn_param(f, 2);
            let p3 = self.sink.fn_param(f, 3);
            let legacy_task = self.sink.fn_param(f, 4);
            let local_ctx = self.sink.build_alloca(self.t.ctx_ty, "local_ctx");
            let pool =
                self.sink
                    .build_call(self.fns.task_pool, &[legacy_task], self.t.ptr_ty, "pool");
            let _ = self
                .sink
                .build_call(self.fns.ctx_init, &[local_ctx, pool], self.t.void_ty, "");
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let zero64 = self.sink.const_int(self.t.i64_ty, 0, false);
            let ctrl = self.sink.build_call(
                self.fns.cap_run_with_handlers,
                &[p0, p1, p2, p3, null_p, zero64, local_ctx],
                self.t.ptr_ty,
                "ctrl",
            );
            let _ = self
                .sink
                .build_call(self.fns.ctx_destroy, &[local_ctx], self.t.void_ty, "");
            self.sink.build_ret(ctrl);
        }
    }

    // ── 7. Explicit One-Shot Resume & Abort (Zero TLS) ───────────────────────

    fn emit_resume_raw(&mut self) {
        let f = self.fns.resume_raw;
        let entry = self.sink.append_block(f, "entry");
        let check_status_bb = self.sink.append_block(f, "check_status");
        let bad_bb = self.sink.append_block(f, "bad");
        let copy_y_bb = self.sink.append_block(f, "copy_y");
        let do_copy_y_bb = self.sink.append_block(f, "do_copy_y");
        let memcpy_y_bb = self.sink.append_block(f, "memcpy_y");
        let switch_in_bb = self.sink.append_block(f, "switch_in");
        let init_fb_bb = self.sink.append_block(f, "init_fb");
        let resolve_ctx_bb = self.sink.append_block(f, "resolve_ctx");
        let run_resume_bb = self.sink.append_block(f, "run_resume");
        let destroy_fb_bb = self.sink.append_block(f, "destroy_fb");
        let ret_bb = self.sink.append_block(f, "ret");

        let cont = self.sink.fn_param(f, 0);
        let arg_addr = self.sink.fn_param(f, 1);
        let out_addr = self.sink.fn_param(f, 2);
        let caller_ctx = self.sink.fn_param(f, 3);

        self.sink.position_at_end(entry);
        let fb_ctx = self.sink.build_alloca(self.t.ctx_ty, "fb_ctx");
        let root_slot = self.sink.build_alloca(self.t.ptr_ty, "root_slot");
        let ctrl_slot = self.sink.build_alloca(self.t.i64_ty, "ctrl_slot");
        let null_p = self.sink.const_null(self.t.ptr_ty);
        let nn = self.sink.build_icmp(LlvmCmpPred::Ne, cont, null_p, "nn");
        self.sink.build_cond_br(nn, check_status_bb, bad_bb);

        self.sink.position_at_end(check_status_bb);
        let status_p = self.cont_field(cont, F_STATUS, "status_p");
        let status = self
            .sink
            .build_load_aligned(self.t.i32_ty, status_p, 4, "status");
        let st_susp = self.sink.const_int(self.t.i32_ty, STATUS_SUSPENDED, false);
        let is_susp = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, status, st_susp, "is_susp");
        self.sink.build_cond_br(is_susp, copy_y_bb, bad_bb);

        self.sink.position_at_end(bad_bb);
        self.sink.build_trap();
        self.sink.build_unreachable();

        self.sink.position_at_end(copy_y_bb);
        let yb_p = self.cont_field(cont, F_Y_BYTES, "yb_p");
        let y_bytes = self
            .sink
            .build_load_aligned(self.t.i64_ty, yb_p, 8, "y_bytes");
        let zero64 = self.sink.const_int(self.t.i64_ty, 0, false);
        let has_y = self
            .sink
            .build_icmp(LlvmCmpPred::Ugt, y_bytes, zero64, "has_y");
        self.sink.build_cond_br(has_y, do_copy_y_bb, switch_in_bb);

        self.sink.position_at_end(do_copy_y_bb);
        let arg_ptr = self
            .sink
            .build_int_to_ptr(arg_addr, self.t.ptr_ty, "arg_ptr");
        let arg_ok = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, arg_ptr, null_p, "arg_ok");
        self.sink.build_cond_br(arg_ok, memcpy_y_bb, bad_bb);

        self.sink.position_at_end(memcpy_y_bb);
        let rp_p = self.cont_field(cont, F_Y_PTR, "rp_p");
        let rp = self.sink.build_load_aligned(self.t.ptr_ty, rp_p, 8, "rp");
        self.sink.build_memcpy(rp, arg_ptr, y_bytes);
        self.sink.build_br(switch_in_bb);

        self.sink.position_at_end(switch_in_bb);
        let has_ctx = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, caller_ctx, null_p, "has_ctx");
        self.sink.build_cond_br(has_ctx, resolve_ctx_bb, init_fb_bb);

        self.sink.position_at_end(init_fb_bb);
        let _ = self
            .sink
            .build_call(self.fns.ctx_init, &[fb_ctx, null_p], self.t.void_ty, "");
        self.sink.build_store_aligned(fb_ctx, root_slot, 8);
        self.sink.build_br(run_resume_bb);

        self.sink.position_at_end(resolve_ctx_bb);
        let resolved_root =
            self.sink
                .build_call(self.fns.ctx_root, &[caller_ctx], self.t.ptr_ty, "root");
        self.sink.build_store_aligned(resolved_root, root_slot, 8);
        self.sink.build_br(run_resume_bb);

        self.sink.position_at_end(run_resume_bb);
        let root = self
            .sink
            .build_load_aligned(self.t.ptr_ty, root_slot, 8, "root");
        let st_run = self.sink.const_int(self.t.i32_ty, STATUS_RUNNING, false);
        self.sink.build_store_aligned(st_run, status_p, 4);
        // An escaped continuation resumed via `resume_raw` has left its original
        // handler stack frame, so its old `F_OWN_HANDLERS` slice is no longer live.
        // Mark it as a raw-resumed boundary (`own_count = 0`) so any unhandled
        // capturing effect suspends directly back to this `resume_raw` dispatch loop.
        let oh_p = self.cont_field(cont, F_OWN_HANDLERS, "oh_p");
        self.sink.build_store_aligned(null_p, oh_p, 8);
        let oc_p = self.cont_field(cont, F_OWN_COUNT, "oc_p");
        self.sink.build_store_aligned(zero64, oc_p, 8);
        let _ = self
            .sink
            .build_call(self.fns.rebind_cont, &[cont, root], self.t.void_ty, "");
        let act_p = self.ctx_field(root, C_ACTIVE_CONT, "act_p");
        let prev_active = self
            .sink
            .build_load_aligned(self.t.ptr_ty, act_p, 8, "prev_act");
        let parent_p = self.cont_field(cont, F_PARENT, "parent_p");
        self.sink.build_store_aligned(prev_active, parent_p, 8);
        let ra_p = self.cont_field(cont, F_RESUME_ACTIVE, "ra_p");
        let ra = self.sink.build_load_aligned(self.t.ptr_ty, ra_p, 8, "ra");
        let has_ra = self.sink.build_icmp(LlvmCmpPred::Ne, ra, null_p, "has_ra");
        let next_active = self.sink.build_select(has_ra, ra, cont, "next_active");
        self.sink.build_store_aligned(next_active, act_p, 8);
        let csp_p = self.cont_field(cont, F_CALLER_SP, "csp_p");
        let sp_p = self.cont_field(cont, F_SAVED_SP, "sp_p");
        let sp = self.sink.build_load_aligned(self.t.ptr_ty, sp_p, 8, "sp");
        let _ = self.sink.build_call(
            self.ext.ctx_switch_fn,
            &[csp_p, sp, null_p],
            self.t.ptr_ty,
            "sw",
        );
        let out_ptr = self
            .sink
            .build_int_to_ptr(out_addr, self.t.ptr_ty, "out_ptr");
        let dispatch_ctx = self
            .sink
            .build_select(has_ctx, caller_ctx, fb_ctx, "dispatch_ctx");
        let ctrl = self.sink.build_call(
            self.fns.dispatch_loop,
            &[cont, out_ptr, dispatch_ctx],
            self.t.ptr_ty,
            "ctrl",
        );
        let ctrl_i = self.sink.build_ptr_to_int(ctrl, self.t.i64_ty, "ctrl_i");
        self.sink.build_store_aligned(ctrl_i, ctrl_slot, 8);
        self.sink.build_cond_br(has_ctx, ret_bb, destroy_fb_bb);

        self.sink.position_at_end(destroy_fb_bb);
        let _ = self
            .sink
            .build_call(self.fns.ctx_destroy, &[fb_ctx], self.t.void_ty, "");
        self.sink.build_br(ret_bb);

        self.sink.position_at_end(ret_bb);
        let ret_v = self
            .sink
            .build_load_aligned(self.t.i64_ty, ctrl_slot, 8, "ret_v");
        self.sink.build_ret(ret_v);
    }

    fn emit_abort(&mut self) {
        let f = self.fns.abort;
        let entry = self.sink.append_block(f, "entry");
        let check_status_bb = self.sink.append_block(f, "check_status");
        let check_c_bb = self.sink.append_block(f, "check_c");
        let bad_bb = self.sink.append_block(f, "bad");
        let abort_ctx_bb = self.sink.append_block(f, "abort_ctx");
        let init_fb_bb = self.sink.append_block(f, "init_fb");
        let resolve_ctx_bb = self.sink.append_block(f, "resolve_ctx");
        let abort_switch_bb = self.sink.append_block(f, "abort_switch");
        let destroy_fb_bb = self.sink.append_block(f, "destroy_fb");
        let done_bb = self.sink.append_block(f, "done");

        let cont = self.sink.fn_param(f, 0);
        let caller_ctx = self.sink.fn_param(f, 1);

        self.sink.position_at_end(entry);
        let fb_ctx = self.sink.build_alloca(self.t.ctx_ty, "fb_ctx");
        let root_slot = self.sink.build_alloca(self.t.ptr_ty, "root_slot");
        let null_p = self.sink.const_null(self.t.ptr_ty);
        let is_null = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, cont, null_p, "is_null");
        self.sink.build_cond_br(is_null, done_bb, check_status_bb);

        self.sink.position_at_end(check_status_bb);
        let status_p = self.cont_field(cont, F_STATUS, "status_p");
        let status = self
            .sink
            .build_load_aligned(self.t.i32_ty, status_p, 4, "status");
        let st_susp = self.sink.const_int(self.t.i32_ty, STATUS_SUSPENDED, false);
        let is_susp = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, status, st_susp, "is_susp");
        self.sink.build_cond_br(is_susp, check_c_bb, bad_bb);

        self.sink.position_at_end(check_c_bb);
        let cf_p = self.cont_field(cont, F_CROSSED_C, "cf_p");
        let cf = self.sink.build_load_aligned(self.t.i8_ty, cf_p, 1, "cf");
        let zero8 = self.sink.const_int(self.t.i8_ty, 0, false);
        let crosses = self.sink.build_icmp(LlvmCmpPred::Ne, cf, zero8, "crosses");
        self.sink.build_cond_br(crosses, bad_bb, abort_ctx_bb);

        self.sink.position_at_end(bad_bb);
        self.sink.build_trap();
        self.sink.build_unreachable();

        self.sink.position_at_end(abort_ctx_bb);
        let has_ctx = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, caller_ctx, null_p, "has_ctx");
        self.sink.build_cond_br(has_ctx, resolve_ctx_bb, init_fb_bb);

        self.sink.position_at_end(init_fb_bb);
        let _ = self
            .sink
            .build_call(self.fns.ctx_init, &[fb_ctx, null_p], self.t.void_ty, "");
        self.sink.build_store_aligned(fb_ctx, root_slot, 8);
        self.sink.build_br(abort_switch_bb);

        self.sink.position_at_end(resolve_ctx_bb);
        let resolved_root =
            self.sink
                .build_call(self.fns.ctx_root, &[caller_ctx], self.t.ptr_ty, "root");
        self.sink.build_store_aligned(resolved_root, root_slot, 8);
        self.sink.build_br(abort_switch_bb);

        self.sink.position_at_end(abort_switch_bb);
        // OSDCU Path A (Proposal 0004 §3.4): ZERO stack switch into S!
        // Walk `cont->saved_drop_head .. &cont->boundary_node` directly on outer stack S0
        // under `STATE_UNWINDING_CANCEL` protection, then immediately release stack S!
        let root = self
            .sink
            .build_load_aligned(self.t.ptr_ty, root_slot, 8, "root");
        let st_abort = self.sink.const_int(self.t.i32_ty, STATUS_ABORTING, false);
        self.sink.build_store_aligned(st_abort, status_p, 4);
        let sf_p = self.ctx_field(root, C_STATE_FLAGS, "sf_p");
        let prev_flags = self
            .sink
            .build_load_aligned(self.t.i32_ty, sf_p, 4, "prev_flags");
        let cancel_bit = self
            .sink
            .const_int(self.t.i32_ty, STATE_UNWINDING_CANCEL, false);
        let next_flags = self.sink.build_or(prev_flags, cancel_bit, "next_flags");
        self.sink.build_store_aligned(next_flags, sf_p, 4);
        let sdh_p = self.cont_field(cont, F_SAVED_DROP_HEAD, "sdh_p");
        let saved_dh = self
            .sink
            .build_load_aligned(self.t.ptr_ty, sdh_p, 8, "saved_dh");
        let bnode = self.cont_field(cont, F_BOUNDARY_NODE, "bnode");
        let _ = self.sink.build_call(
            self.fns.osdc_unwind,
            &[root, saved_dh, bnode],
            self.t.void_ty,
            "",
        );
        self.sink.build_store_aligned(prev_flags, sf_p, 4);
        let _ = self
            .sink
            .build_call(self.fns.cont_free, &[cont, root], self.t.void_ty, "");
        self.sink.build_cond_br(has_ctx, done_bb, destroy_fb_bb);

        self.sink.position_at_end(destroy_fb_bb);
        let _ = self
            .sink
            .build_call(self.fns.ctx_destroy, &[fb_ctx], self.t.void_ty, "");
        self.sink.build_br(done_bb);

        self.sink.position_at_end(done_bb);
        self.sink.build_ret_void();
    }

    // ── 8. Inspection Queries ────────────────────────────────────────────────

    fn emit_queries(&mut self) {
        // flurry_cont_crosses_c_frame(ptr %cont) -> i1
        {
            let f = self.fns.crosses_c_frame;
            let entry = self.sink.append_block(f, "entry");
            let load_bb = self.sink.append_block(f, "load_flag");
            let ret_false_bb = self.sink.append_block(f, "ret_false");
            let cont = self.sink.fn_param(f, 0);
            self.sink.position_at_end(entry);
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let is_null = self
                .sink
                .build_icmp(LlvmCmpPred::Eq, cont, null_p, "is_null");
            self.sink.build_cond_br(is_null, ret_false_bb, load_bb);
            self.sink.position_at_end(load_bb);
            let cf_p = self.cont_field(cont, F_CROSSED_C, "cf_p");
            let cf = self.sink.build_load_aligned(self.t.i8_ty, cf_p, 1, "cf");
            let zero8 = self.sink.const_int(self.t.i8_ty, 0, false);
            let res = self.sink.build_icmp(LlvmCmpPred::Ne, cf, zero8, "res");
            self.sink.build_ret(res);
            self.sink.position_at_end(ret_false_bb);
            let f0 = self.sink.const_int(self.t.i1_ty, 0, false);
            self.sink.build_ret(f0);
        }
        // flurry_cont_origin_thread_id(ptr %cont) -> i64
        {
            let f = self.fns.origin_thread_id;
            let entry = self.sink.append_block(f, "entry");
            let load_bb = self.sink.append_block(f, "load_tid");
            let ret_zero_bb = self.sink.append_block(f, "ret_zero");
            let cont = self.sink.fn_param(f, 0);
            self.sink.position_at_end(entry);
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let is_null = self
                .sink
                .build_icmp(LlvmCmpPred::Eq, cont, null_p, "is_null");
            self.sink.build_cond_br(is_null, ret_zero_bb, load_bb);
            self.sink.position_at_end(load_bb);
            let tid_p = self.cont_field(cont, F_ORIGIN_TID, "tid_p");
            let tid = self.sink.build_load_aligned(self.t.i64_ty, tid_p, 8, "tid");
            self.sink.build_ret(tid);
            self.sink.position_at_end(ret_zero_bb);
            let z0 = self.sink.const_int(self.t.i64_ty, 0, false);
            self.sink.build_ret(z0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fcu_iir::RecordingLlvmSink;

    #[test]
    fn target_spec_selects_posix_and_win64_os_flags_and_asm() {
        let win64 = ContinuationTargetSpec::from_triple("x86_64-pc-windows-msvc").unwrap();
        assert_eq!(win64.arch, ContinuationTargetArch::X86_64);
        assert!(win64.is_windows);
        assert_eq!(win64.guard_bytes, 4096);
        assert!(win64.context_switch_asm().contains("movups %xmm6, 8(%rsp)"));
        assert!(
            win64
                .context_switch_asm()
                .contains("movups %xmm15, 152(%rsp)")
        );
        assert!(win64.context_switch_asm().contains("mov %rsp, (%rcx)"));
        assert!(win64.context_switch_asm().contains("mov %rax, %rcx"));
        assert!(!win64.context_switch_asm().contains(".type"));

        let win_arm64_err =
            ContinuationTargetSpec::from_triple("aarch64-pc-windows-msvc").unwrap_err();
        assert!(
            win_arm64_err.contains("Windows"),
            "unexpected error: {win_arm64_err}"
        );

        let linux_x64 = ContinuationTargetSpec::from_triple("x86_64-pc-linux-gnu").unwrap();
        assert_eq!(linux_x64.arch, ContinuationTargetArch::X86_64);
        assert!(!linux_x64.is_windows);
        assert_eq!(linux_x64.mmap_anon_flags, 34);
        assert_eq!(linux_x64.guard_bytes, 4096);
        assert!(linux_x64.context_switch_asm().contains("stmxcsr (%rsp)"));
        assert!(linux_x64.context_switch_asm().contains("fnstcw 4(%rsp)"));
        assert!(
            linux_x64
                .context_switch_asm()
                .contains(".globl flurry_ctx_switch")
        );

        let darwin_arm64 = ContinuationTargetSpec::from_triple("aarch64-apple-darwin").unwrap();
        assert_eq!(darwin_arm64.arch, ContinuationTargetArch::AArch64);
        assert!(!darwin_arm64.is_windows);
        assert_eq!(darwin_arm64.mmap_anon_flags, 4098);
        assert_eq!(darwin_arm64.guard_bytes, 16_384);
        assert!(darwin_arm64.context_switch_asm().contains("mrs x3, fpcr"));
        assert!(
            darwin_arm64
                .context_switch_asm()
                .contains(".globl _flurry_ctx_switch")
        );

        for ver_arm64 in ["aarch64-apple-darwin23", "arm64-apple-macos14.0"] {
            let spec = ContinuationTargetSpec::from_triple(ver_arm64).unwrap();
            assert_eq!(spec.arch, ContinuationTargetArch::AArch64);
            assert_eq!(spec.mmap_anon_flags, 4098);
            assert_eq!(spec.guard_bytes, 16_384);
        }

        for ver_x64 in [
            "x86_64-apple-darwin",
            "x86_64-apple-darwin22.6.0",
            "x86_64-apple-macosx13.5",
        ] {
            let spec = ContinuationTargetSpec::from_triple(ver_x64).unwrap();
            assert_eq!(spec.arch, ContinuationTargetArch::X86_64);
            assert_eq!(spec.mmap_anon_flags, 4098);
            assert_eq!(spec.guard_bytes, 4096);
        }
    }

    #[test]
    fn runtime_emits_win64_symbols_with_virtual_alloc_and_no_posix_externs() {
        let mut sink = RecordingLlvmSink::new();
        emit_continuation_runtime_into_sink(&mut sink, "x86_64-pc-windows-msvc").unwrap();
        assert!(sink.module_ended);
        assert_eq!(sink.module_inline_asm.len(), 1);
        assert!(sink.module_inline_asm[0].contains("movups %xmm15, 152(%rsp)"));
        assert!(sink.find_fn("VirtualAlloc").is_some());
        assert!(sink.find_fn("VirtualProtect").is_some());
        assert!(sink.find_fn("VirtualFree").is_some());
        assert!(sink.find_fn("mmap").is_none());
        assert!(sink.find_fn("mprotect").is_none());
        assert!(sink.find_fn("munmap").is_none());
        assert!(sink.find_fn("getpagesize").is_none());
    }

    #[test]
    fn runtime_emits_all_symbols_directly_into_llvm_builder_sink() {
        let mut sink = RecordingLlvmSink::new();
        emit_continuation_runtime_into_sink(&mut sink, "x86_64-pc-linux-gnu").unwrap();
        assert!(sink.module_ended);
        assert_eq!(sink.module_inline_asm.len(), 1);
        for required in [
            "flurry_task_init",
            "flurry_task_cancel",
            "flurry_task_poll",
            "flurry_task_pool",
            "flurry_ctx_init",
            "flurry_ctx_destroy",
            "flurry_ctx_root",
            "flurry_ev_push",
            "flurry_ev_pop",
            "flurry_ev_lookup",
            "flurry_ev_set_disabled",
            "flurry_ev_capture_slice",
            "flurry_ev_swap_ancestor",
            "flurry_cont_swap_pool",
            "flurry_cont_is_aborting",
            "flurry_ctx_set_direct_abort",
            "flurry_ctx_is_direct_aborting",
            "flurry_c_barrier_push",
            "flurry_c_barrier_pop",
            "flurry_osdc_unwind",
            "flurry_abort_enter",
            "flurry_cont_init_frame",
            "flurry_stack_acquire_ctx",
            "flurry_stack_acquire",
            "flurry_stack_release_ctx",
            "flurry_stack_release",
            "flurry_cont_rebind_root",
            "flurry_cont_entry",
            "flurry_cont_owns_handler",
            "flurry_cont_suspend",
            "flurry_cont_free",
            "flurry_cont_dispatch_loop",
            "flurry_cont_drop_on_root",
            "flurry_cap_run_with_handlers_sized",
            "flurry_cap_run_with_handlers",
            "flurry_cap_run_bounded_with_handlers",
            "flurry_cap_run",
            "flurry_cont_resume_raw",
            "flurry_cont_abort",
            "flurry_cont_crosses_c_frame",
            "flurry_cont_origin_thread_id",
        ] {
            let f = sink
                .find_fn(required)
                .unwrap_or_else(|| panic!("missing runtime symbol `{required}`"));
            assert!(
                !f.is_external,
                "runtime symbol `{required}` must be defined"
            );
            assert!(
                !f.blocks.is_empty(),
                "runtime symbol `{required}` must have basic blocks"
            );
        }
    }
}

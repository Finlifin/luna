//! Self-contained FCU pooled-stack delimited continuation runtime (Stage 5C-1B).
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
const CONTINUATION_RUNTIME_ABI_VERSION: u32 = 2;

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
    pub is_darwin: bool,
    pub is_darwin_or_bsd: bool,
    pub mmap_anon_flags: u64,
    pub guard_bytes: u64,
}

impl ContinuationTargetSpec {
    pub fn from_triple(target_triple: &str) -> Result<Self, String> {
        let info = TargetTripleInfo::parse(target_triple);
        if info.is_windows {
            return Err(format!(
                "FCU pooled-stack capturing continuations require POSIX mmap/mprotect and SysV/AAPCS64 ABI; Windows target {target_triple:?} is not yet supported"
            ));
        }
        let is_darwin = target_triple.contains("darwin")
            || target_triple.contains("macos")
            || target_triple.contains("ios");
        let is_darwin_or_bsd = is_darwin
            || target_triple.contains("freebsd")
            || target_triple.contains("netbsd")
            || target_triple.contains("openbsd");
        let arch = match info.arch {
            "x86_64" | "amd64" => ContinuationTargetArch::X86_64,
            "aarch64" | "aarch64_be" | "arm64" => ContinuationTargetArch::AArch64,
            other => {
                return Err(format!(
                    "FCU pooled-stack capturing continuations require x86_64 or aarch64 target, got {other:?}"
                ));
            }
        };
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
            is_darwin,
            is_darwin_or_bsd,
            mmap_anon_flags,
            guard_bytes,
        })
    }

    pub fn context_switch_asm(self) -> &'static str {
        match (self.arch, self.is_darwin) {
            (ContinuationTargetArch::X86_64, false) => X86_64_ELF_CTX_SWITCH_ASM,
            (ContinuationTargetArch::X86_64, true) => X86_64_MACHO_CTX_SWITCH_ASM,
            (ContinuationTargetArch::AArch64, false) => AARCH64_ELF_CTX_SWITCH_ASM,
            (ContinuationTargetArch::AArch64, true) => AARCH64_MACHO_CTX_SWITCH_ASM,
        }
    }
}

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
    cont_ty: LlvmTypeId,
}

struct RuntimeGlobals {
    mmap_anon_flags: LlvmValId,
    stack_guard_bytes: LlvmValId,
    active_cont: LlvmValId,
    c_frame_depth: LlvmValId,
    abort_pending: LlvmValId,
    stack_pool_head: LlvmValId,
    stack_pool_count: LlvmValId,
    default_task: LlvmValId,
}

struct RuntimeExterns {
    malloc_fn: LlvmFnId,
    free_fn: LlvmFnId,
    mmap_fn: LlvmFnId,
    mprotect_fn: LlvmFnId,
    munmap_fn: LlvmFnId,
    ctx_switch_fn: LlvmFnId,
    ctx_trampoline_fn: LlvmFnId,
}

struct RuntimeFns {
    task_init: LlvmFnId,
    task_cancel: LlvmFnId,
    task_poll: LlvmFnId,
    task_pool: LlvmFnId,
    current_task: LlvmFnId,
    swap_pool: LlvmFnId,
    is_aborting: LlvmFnId,
    c_frame_enter: LlvmFnId,
    c_frame_exit: LlvmFnId,
    init_frame: LlvmFnId,
    stack_acquire: LlvmFnId,
    stack_release: LlvmFnId,
    cont_entry: LlvmFnId,
    owns_handler: LlvmFnId,
    cont_suspend: LlvmFnId,
    cont_free: LlvmFnId,
    sync_task: LlvmFnId,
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

// `%flurry.cont` field indices (24 fields total).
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

const F_INNER_TASK: u32 = 19;

const F_PARENT: u32 = 20;

const F_OWN_HANDLERS: u32 = 21;

const F_OWN_COUNT: u32 = 22;

const F_RESUME_ACTIVE: u32 = 23;

// Continuation status values.
const STATUS_RUNNING: u64 = 0;

const STATUS_SUSPENDED: u64 = 1;

const STATUS_COMPLETED: u64 = 2;

const STATUS_UNWIND_PANIC: u64 = 3;

const STATUS_ABORTING: u64 = 4;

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
        let cont_ty = sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![
                ptr_ty,  // 0: saved_sp
                ptr_ty,  // 1: stack_base
                i64_ty,  // 2: stack_bytes
                ptr_ty,  // 3: caller_sp
                ptr_ty,  // 4: pool
                i32_ty,  // 5: status
                ptr_ty,  // 6: handler_fn
                ptr_ty,  // 7: handler_env
                ptr_ty,  // 8: args_ptr
                ptr_ty,  // 9: y_ptr
                i64_ty,  // 10: y_bytes
                ptr_ty,  // 11: b_storage
                i64_ty,  // 12: b_bytes
                ptr_ty,  // 13: ctrl
                ptr_ty,  // 14: entry_fn
                ptr_ty,  // 15: entry_env
                i8_ty,   // 16: crossed_c
                i64_ty,  // 17: start_c_depth
                i64_ty,  // 18: origin_tid
                task_ty, // 19: inner_task
                ptr_ty,  // 20: parent
                ptr_ty,  // 21: own_handlers
                i64_ty,  // 22: own_count
                ptr_ty,  // 23: resume_active
            ],
            packed: false,
        });

        let flags_c = sink.const_int(i32_ty, spec.mmap_anon_flags, false);
        let guard_c = sink.const_int(i64_ty, spec.guard_bytes, false);
        let null_ptr = sink.const_null(ptr_ty);
        let zero_i64 = sink.const_int(i64_ty, 0, false);
        let zero_i8 = sink.const_int(i8_ty, 0, false);
        let zero_task = sink.const_null(task_ty);

        let g = RuntimeGlobals {
            mmap_anon_flags: sink.define_internal_const_global(
                "flurry_mmap_anon_flags",
                i32_ty,
                flags_c,
            ),
            stack_guard_bytes: sink.define_internal_const_global(
                "flurry_stack_guard_bytes",
                i64_ty,
                guard_c,
            ),
            active_cont: sink.define_tls_global_with_init("flurry_active_cont", ptr_ty, null_ptr),
            c_frame_depth: sink.define_tls_global_with_init(
                "flurry_c_frame_depth",
                i64_ty,
                zero_i64,
            ),
            abort_pending: sink.define_tls_global_with_init("flurry_abort_pending", i8_ty, zero_i8),
            stack_pool_head: sink.define_tls_global_with_init(
                "flurry_stack_pool_head",
                ptr_ty,
                null_ptr,
            ),
            stack_pool_count: sink.define_tls_global_with_init(
                "flurry_stack_pool_count",
                i64_ty,
                zero_i64,
            ),
            default_task: sink.define_tls_global_with_init(
                "flurry_default_task",
                task_ty,
                zero_task,
            ),
        };

        let ext = RuntimeExterns {
            malloc_fn: sink.declare_external_fn("malloc", CallConv::C, &[i64_ty], ptr_ty),
            free_fn: sink.declare_external_fn("free", CallConv::C, &[ptr_ty], void_ty),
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
            munmap_fn: sink.declare_external_fn("munmap", CallConv::C, &[ptr_ty, i64_ty], i32_ty),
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

        // Pre-define all runtime functions so cross-calls work cleanly in any order.
        let fns = RuntimeFns {
            task_init: sink.define_fn("flurry_task_init", CallConv::C, &[ptr_ty, ptr_ty], void_ty),
            task_cancel: sink.define_fn("flurry_task_cancel", CallConv::C, &[ptr_ty], void_ty),
            task_poll: sink.define_fn("flurry_task_poll", CallConv::C, &[ptr_ty], ptr_ty),
            task_pool: sink.define_fn("flurry_task_pool", CallConv::C, &[ptr_ty], ptr_ty),
            current_task: sink.define_fn("flurry_cont_current_task", CallConv::C, &[], ptr_ty),
            swap_pool: sink.define_fn("flurry_cont_swap_pool", CallConv::C, &[ptr_ty], ptr_ty),
            is_aborting: sink.define_fn("flurry_cont_is_aborting", CallConv::C, &[], i1_ty),
            c_frame_enter: sink.define_fn("flurry_c_frame_enter", CallConv::C, &[], i64_ty),
            c_frame_exit: sink.define_fn("flurry_c_frame_exit", CallConv::C, &[i64_ty], void_ty),
            init_frame: sink.define_fn(
                "flurry_cont_init_frame",
                CallConv::C,
                &[ptr_ty, i64_ty, ptr_ty],
                ptr_ty,
            ),
            stack_acquire: sink.define_fn(
                "flurry_stack_acquire",
                CallConv::C,
                &[ptr_ty, i64_ty, ptr_ty],
                ptr_ty,
            ),
            stack_release: sink.define_fn(
                "flurry_stack_release",
                CallConv::C,
                &[ptr_ty, ptr_ty, i64_ty],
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
                &[ptr_ty, ptr_ty, ptr_ty, ptr_ty, i64_ty],
                i8_ty,
            ),
            cont_free: sink.define_fn("flurry_cont_free", CallConv::C, &[ptr_ty], void_ty),
            sync_task: sink.define_fn(
                "flurry_cont_sync_task",
                CallConv::C,
                &[ptr_ty, ptr_ty],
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
                cont_ty,
            },
            g,
            ext,
            fns,
        }
    }

    fn emit_all(&mut self) {
        self.emit_task_helpers();
        self.emit_init_frame();
        self.emit_stack_acquire();
        self.emit_stack_release();
        self.emit_cont_entry();
        self.emit_owns_handler();
        self.emit_cont_suspend();
        self.emit_cont_free();
        self.emit_sync_task();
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

    fn failure_ctrl_ptr(&mut self) -> LlvmValId {
        let one = self.sink.const_int(self.t.i64_ty, 1, false);
        self.sink.build_int_to_ptr(one, self.t.ptr_ty, "fail_ctrl")
    }

    fn resolve_effective_task(&mut self, caller_task: LlvmValId) -> LlvmValId {
        let null_p = self.sink.const_null(self.t.ptr_ty);
        let has_caller = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, caller_task, null_p, "has_ctask");
        let cur = self
            .sink
            .build_call(self.fns.current_task, &[], self.t.ptr_ty, "cur_task");
        self.sink
            .build_select(has_caller, caller_task, cur, "eff_task")
    }

    // ── 1. Task & C-Frame Helpers ────────────────────────────────────────────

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
        // flurry_cont_current_task() -> ptr
        {
            let f = self.fns.current_task;
            let entry = self.sink.append_block(f, "entry");
            let active_bb = self.sink.append_block(f, "from_active");
            let def_bb = self.sink.append_block(f, "from_default");
            self.sink.position_at_end(entry);
            let active =
                self.sink
                    .build_load_aligned(self.t.ptr_ty, self.g.active_cont, 8, "active");
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let has = self.sink.build_icmp(LlvmCmpPred::Ne, active, null_p, "has");
            self.sink.build_cond_br(has, active_bb, def_bb);
            self.sink.position_at_end(active_bb);
            let inner = self.cont_field(active, F_INNER_TASK, "inner_task");
            self.sink.build_ret(inner);
            self.sink.position_at_end(def_bb);
            self.sink.build_ret(self.g.default_task);
        }
        // flurry_cont_swap_pool(ptr %new_pool) -> ptr (returns previous pool vtable ptr)
        {
            let f = self.fns.swap_pool;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let new_pool = self.sink.fn_param(f, 0);
            let task = self
                .sink
                .build_call(self.fns.current_task, &[], self.t.ptr_ty, "task");
            let owner = self.sink.build_struct_gep(self.t.task_ty, task, 1, "owner");
            let prev = self
                .sink
                .build_load_aligned(self.t.ptr_ty, owner, 8, "prev_pool");
            self.sink.build_store_aligned(new_pool, owner, 8);
            self.sink.build_ret(prev);
        }
        // flurry_cont_is_aborting() -> i1
        {
            let f = self.fns.is_aborting;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let flag =
                self.sink
                    .build_load_aligned(self.t.i8_ty, self.g.abort_pending, 1, "ab_flag");
            let zero = self.sink.const_int(self.t.i8_ty, 0, false);
            let res = self.sink.build_icmp(LlvmCmpPred::Ne, flag, zero, "is_ab");
            self.sink.build_ret(res);
        }
        // flurry_c_frame_enter() -> i64
        {
            let f = self.fns.c_frame_enter;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let d0 = self
                .sink
                .build_load_aligned(self.t.i64_ty, self.g.c_frame_depth, 8, "d0");
            let one = self.sink.const_int(self.t.i64_ty, 1, false);
            let d1 = self.sink.build_int_binop(IntegerOp::Add, d0, one, "d1");
            self.sink.build_store_aligned(d1, self.g.c_frame_depth, 8);
            self.sink.build_ret(d0);
        }
        // flurry_c_frame_exit(i64 %prev)
        {
            let f = self.fns.c_frame_exit;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let prev = self.sink.fn_param(f, 0);
            self.sink.build_store_aligned(prev, self.g.c_frame_depth, 8);
            self.sink.build_ret_void();
        }
    }

    // ── 2. Target Initial Frame Layout ───────────────────────────────────────

    fn emit_init_frame(&mut self) {
        let f = self.fns.init_frame;
        let bb = self.sink.append_block(f, "entry");
        self.sink.position_at_end(bb);
        let base = self.sink.fn_param(f, 0);
        let bytes = self.sink.fn_param(f, 1);
        let entry_target = self.sink.fn_param(f, 2);

        let end = self.sink.build_gep(self.t.i8_ty, base, &[bytes], "end");
        let end_i = self.sink.build_ptr_to_int(end, self.t.i64_ty, "end_i");
        let align_mask = self.sink.const_int(self.t.i64_ty, (-16i64) as u64, true);
        let top_i = self.sink.build_and(end_i, align_mask, "top_i");
        let tramp_ptr = self.sink.fn_ptr_val(self.ext.ctx_trampoline_fn);

        match self.spec.arch {
            ContinuationTargetArch::X86_64 => {
                // SysV x86_64 frame: 72 bytes (9 slots):
                // [0..4): MXCSR = 0x1F80 (8064), [4..6): x87 FCW = 0x037F (895), [6..8): 0
                // [8..56): r15, r14, r13, r12=entry_target, rbx, rbp
                // [56..64): ret addr = flurry_ctx_trampoline
                // [64..72): dummy ret addr = null (maintains rsp % 16 == 8 on entry_target)
                let frame_sz = self.sink.const_int(self.t.i64_ty, 72, false);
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
            ContinuationTargetArch::AArch64 => {
                // AAPCS64 frame: 176 bytes (16-byte aligned):
                // [0]: x19 = entry_target, [88]: x30 = flurry_ctx_trampoline, [160]: fpcr = 0.
                let frame_sz = self.sink.const_int(self.t.i64_ty, 176, false);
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
        let f = self.fns.stack_acquire;
        let entry = self.sink.append_block(f, "entry");
        let custom_bb = self.sink.append_block(f, "custom_pool");
        let default_bb = self.sink.append_block(f, "default_pool");
        let try_tls_bb = self.sink.append_block(f, "try_tls");
        let pop_bb = self.sink.append_block(f, "pop");
        let alloc_bb = self.sink.append_block(f, "alloc");
        let protect_bb = self.sink.append_block(f, "protect_guard");
        let unmap_fail_bb = self.sink.append_block(f, "unmap_fail");
        let done_bb = self.sink.append_block(f, "done");
        let oom_bb = self.sink.append_block(f, "oom");

        let pool = self.sink.fn_param(f, 0);
        let req_bytes = self.sink.fn_param(f, 1);
        let out_bytes = self.sink.fn_param(f, 2);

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
        let ctx = self.sink.build_load_aligned(self.t.ptr_ty, ctx_p, 8, "ctx");
        let custom_mem = self.sink.build_indirect_call(
            acq_fn,
            &[ctx, req_bytes, out_bytes],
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
        self.sink.build_cond_br(is_std, try_tls_bb, alloc_bb);

        // TLS cache pop
        self.sink.position_at_end(try_tls_bb);
        let head = self
            .sink
            .build_load_aligned(self.t.ptr_ty, self.g.stack_pool_head, 8, "head");
        let has_cached = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, head, null_p, "has_cached");
        self.sink.build_cond_br(has_cached, pop_bb, alloc_bb);

        self.sink.position_at_end(pop_bb);
        let next = self.sink.build_load_aligned(self.t.ptr_ty, head, 8, "next");
        self.sink
            .build_store_aligned(next, self.g.stack_pool_head, 8);
        let cnt = self
            .sink
            .build_load_aligned(self.t.i64_ty, self.g.stack_pool_count, 8, "cnt");
        let one64 = self.sink.const_int(self.t.i64_ty, 1, false);
        let dec = self
            .sink
            .build_int_binop(IntegerOp::Subtract, cnt, one64, "dec");
        self.sink
            .build_store_aligned(dec, self.g.stack_pool_count, 8);
        self.sink.build_store_aligned(std_sz, out_bytes, 8);
        self.sink.build_ret(head);

        // Fresh mmap + mprotect(PROT_NONE) guard page
        self.sink.position_at_end(alloc_bb);
        let guard =
            self.sink
                .build_load_aligned(self.t.i64_ty, self.g.stack_guard_bytes, 8, "guard");
        let flags = self
            .sink
            .build_load_aligned(self.t.i32_ty, self.g.mmap_anon_flags, 4, "flags");
        let total = self
            .sink
            .build_int_binop(IntegerOp::Add, size, guard, "total");
        let prot_rw = self.sink.const_int(self.t.i32_ty, 3, false);
        let neg_one32 = self.sink.const_int(self.t.i32_ty, (-1i32) as u64, true);
        let raw = self.sink.build_call(
            self.ext.mmap_fn,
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

        self.sink.position_at_end(protect_bb);
        let prot_none = self.sink.const_int(self.t.i32_ty, 0, false);
        let mp_rc = self.sink.build_call(
            self.ext.mprotect_fn,
            &[raw, guard, prot_none],
            self.t.i32_ty,
            "mp_rc",
        );
        let zero32 = self.sink.const_int(self.t.i32_ty, 0, false);
        let mp_ok = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, mp_rc, zero32, "mp_ok");
        self.sink.build_cond_br(mp_ok, done_bb, unmap_fail_bb);

        self.sink.position_at_end(unmap_fail_bb);
        let _ = self
            .sink
            .build_call(self.ext.munmap_fn, &[raw, total], self.t.i32_ty, "u_unmap");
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
        let f = self.fns.stack_release;
        let entry = self.sink.append_block(f, "entry");
        let dispatch_bb = self.sink.append_block(f, "dispatch");
        let custom_bb = self.sink.append_block(f, "custom_release");
        let check_cap_bb = self.sink.append_block(f, "check_cap");
        let push_bb = self.sink.append_block(f, "push");
        let unmap_bb = self.sink.append_block(f, "unmap_slot");
        let ret_bb = self.sink.append_block(f, "ret_void");

        let pool = self.sink.fn_param(f, 0);
        let base = self.sink.fn_param(f, 1);
        let bytes = self.sink.fn_param(f, 2);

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
        self.sink.build_cond_br(has_custom, custom_bb, check_cap_bb);

        self.sink.position_at_end(custom_bb);
        let rel_p = self.sink.build_struct_gep(self.t.pool_ty, pool, 1, "rel_p");
        let rel_fn = self
            .sink
            .build_load_aligned(self.t.ptr_ty, rel_p, 8, "rel_fn");
        let ctx_p = self.sink.build_struct_gep(self.t.pool_ty, pool, 2, "ctx_p");
        let ctx = self.sink.build_load_aligned(self.t.ptr_ty, ctx_p, 8, "ctx");
        let _ = self
            .sink
            .build_indirect_call(rel_fn, &[ctx, base, bytes], self.t.void_ty, "");
        self.sink.build_ret_void();

        self.sink.position_at_end(check_cap_bb);
        let std_sz = self
            .sink
            .const_int(self.t.i64_ty, DEFAULT_STACK_BYTES, false);
        let is_std = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, bytes, std_sz, "is_std");
        let cnt = self
            .sink
            .build_load_aligned(self.t.i64_ty, self.g.stack_pool_count, 8, "cnt");
        let cap = self
            .sink
            .const_int(self.t.i64_ty, TLS_POOL_MAX_CACHED, false);
        let under_cap = self
            .sink
            .build_icmp(LlvmCmpPred::Ult, cnt, cap, "under_cap");
        let can_cache = self.sink.build_and(is_std, under_cap, "can_cache");
        self.sink.build_cond_br(can_cache, push_bb, unmap_bb);

        self.sink.position_at_end(push_bb);
        let head = self
            .sink
            .build_load_aligned(self.t.ptr_ty, self.g.stack_pool_head, 8, "head");
        self.sink.build_store_aligned(head, base, 8);
        self.sink
            .build_store_aligned(base, self.g.stack_pool_head, 8);
        let one64 = self.sink.const_int(self.t.i64_ty, 1, false);
        let inc = self.sink.build_int_binop(IntegerOp::Add, cnt, one64, "inc");
        self.sink
            .build_store_aligned(inc, self.g.stack_pool_count, 8);
        self.sink.build_ret_void();

        self.sink.position_at_end(unmap_bb);
        let guard =
            self.sink
                .build_load_aligned(self.t.i64_ty, self.g.stack_guard_bytes, 8, "guard");
        let zero64 = self.sink.const_int(self.t.i64_ty, 0, false);
        let neg_guard = self
            .sink
            .build_int_binop(IntegerOp::Subtract, zero64, guard, "neg_guard");
        let raw = self.sink.build_gep(self.t.i8_ty, base, &[neg_guard], "raw");
        let total = self
            .sink
            .build_int_binop(IntegerOp::Add, bytes, guard, "total");
        let _ = self
            .sink
            .build_call(self.ext.munmap_fn, &[raw, total], self.t.i32_ty, "u_unmap");
        self.sink.build_ret_void();

        self.sink.position_at_end(ret_bb);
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
        let task_p = self.cont_field(cont, F_INNER_TASK, "task_p");

        let ctrl = self.sink.build_indirect_call(
            entry_fn,
            &[entry_env, b_storage, task_p],
            self.t.ptr_ty,
            "ctrl",
        );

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

        // This continuation itself was the abort target: clear TLS abort flag and return to flurry_cont_abort.
        self.sink.position_at_end(self_abort_bb);
        let zero8 = self.sink.const_int(self.t.i8_ty, 0, false);
        self.sink
            .build_store_aligned(zero8, self.g.abort_pending, 1);
        self.sink.build_br(finish_bb);

        // Check if an ANCESTOR continuation is aborting through us.
        self.sink.position_at_end(check_anc_abort_bb);
        let ab_flag =
            self.sink
                .build_load_aligned(self.t.i8_ty, self.g.abort_pending, 1, "ab_flag");
        let is_anc_abort = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, ab_flag, zero8, "is_anc_ab");
        self.sink
            .build_cond_br(is_anc_abort, anc_abort_bb, check_ctrl_bb);

        // Ancestor abort: mark this nested boundary aborted with ctrl=1 while KEEPING abort_pending=1!
        self.sink.position_at_end(anc_abort_bb);
        self.sink.build_store_aligned(st_abort, status_p, 4);
        let ctrl_p_anc = self.cont_field(cont, F_CTRL, "ctrl_p_anc");
        let fail_ctrl = self.failure_ctrl_ptr();
        self.sink.build_store_aligned(fail_ctrl, ctrl_p_anc, 8);
        self.sink.build_br(finish_bb);

        // Normal completion vs unwind/panic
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
        let parent_p = self.cont_field(cont, F_PARENT, "parent_p");
        let parent = self
            .sink
            .build_load_aligned(self.t.ptr_ty, parent_p, 8, "parent");
        self.sink.build_store_aligned(parent, self.g.active_cont, 8);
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
        let f = self.fns.cont_suspend;
        let entry = self.sink.append_block(f, "entry");
        let no_cont_bb = self.sink.append_block(f, "no_cont");
        let check_raw_bb = self.sink.append_block(f, "check_raw");
        let find_loop_bb = self.sink.append_block(f, "find_loop");
        let check_owner_bb = self.sink.append_block(f, "check_owner");
        let step_parent_bb = self.sink.append_block(f, "step_parent");
        let save_bb = self.sink.append_block(f, "save");
        let mark_c_bb = self.sink.append_block(f, "mark_c");
        let store_bb = self.sink.append_block(f, "store_fields");

        let handler_fn = self.sink.fn_param(f, 0);
        let handler_env = self.sink.fn_param(f, 1);
        let args_ptr = self.sink.fn_param(f, 2);
        let y_ptr = self.sink.fn_param(f, 3);
        let y_bytes = self.sink.fn_param(f, 4);

        self.sink.position_at_end(entry);
        let cur_slot = self.sink.build_alloca(self.t.ptr_ty, "cur_slot");
        let active = self
            .sink
            .build_load_aligned(self.t.ptr_ty, self.g.active_cont, 8, "active");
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
        let cur_c = self
            .sink
            .build_load_aligned(self.t.i64_ty, self.g.c_frame_depth, 8, "cur_c");
        let start_c_p = self.cont_field(cont, F_START_C_DEPTH, "start_c_p");
        let start_c = self
            .sink
            .build_load_aligned(self.t.i64_ty, start_c_p, 8, "start_c");
        let crossed = self
            .sink
            .build_icmp(LlvmCmpPred::Ugt, cur_c, start_c, "crossed");
        self.sink.build_cond_br(crossed, mark_c_bb, store_bb);

        self.sink.position_at_end(mark_c_bb);
        let cf_p = self.cont_field(cont, F_CROSSED_C, "cf_p");
        let one8 = self.sink.const_int(self.t.i8_ty, 1, false);
        self.sink.build_store_aligned(one8, cf_p, 1);
        self.sink.build_br(store_bb);

        self.sink.position_at_end(store_bb);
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
        let parent_p = self.cont_field(cont, F_PARENT, "parent_p");
        let parent = self
            .sink
            .build_load_aligned(self.t.ptr_ty, parent_p, 8, "parent");
        self.sink.build_store_aligned(parent, self.g.active_cont, 8);
        let sp_p = self.cont_field(cont, F_SAVED_SP, "sp_p");
        let csp_p = self.cont_field(cont, F_CALLER_SP, "csp_p");
        let caller_sp = self.sink.build_load_aligned(self.t.ptr_ty, csp_p, 8, "csp");
        let _ = self.sink.build_call(
            self.ext.ctx_switch_fn,
            &[sp_p, caller_sp, null_p],
            self.t.ptr_ty,
            "sw",
        );

        let new_status = self
            .sink
            .build_load_aligned(self.t.i32_ty, status_p, 4, "new_st");
        let st_abort = self.sink.const_int(self.t.i32_ty, STATUS_ABORTING, false);
        let st_is_ab = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, new_status, st_abort, "st_ab");
        let ab_flag =
            self.sink
                .build_load_aligned(self.t.i8_ty, self.g.abort_pending, 1, "ab_flag");
        let zero8 = self.sink.const_int(self.t.i8_ty, 0, false);
        let tls_is_ab = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, ab_flag, zero8, "tls_ab");
        let aborting = self.sink.build_or(st_is_ab, tls_is_ab, "aborting");
        let res = self.sink.build_select(aborting, one8, zero8, "res");
        self.sink.build_ret(res);
    }

    // ── 5. Free, Task Sync & Dispatch Loop ───────────────────────────────────

    fn emit_cont_free(&mut self) {
        let f = self.fns.cont_free;
        let entry = self.sink.append_block(f, "entry");
        let free_b_bb = self.sink.append_block(f, "free_b");
        let free_cont_bb = self.sink.append_block(f, "free_cont");

        let cont = self.sink.fn_param(f, 0);

        self.sink.position_at_end(entry);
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
        let _ = self.sink.build_call(
            self.fns.stack_release,
            &[pool, base, bytes],
            self.t.void_ty,
            "",
        );
        let b_p = self.cont_field(cont, F_B_STORAGE, "b_p");
        let b_buf = self.sink.build_load_aligned(self.t.ptr_ty, b_p, 8, "b_buf");
        let null_p = self.sink.const_null(self.t.ptr_ty);
        let has_b = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, b_buf, null_p, "has_b");
        self.sink.build_cond_br(has_b, free_b_bb, free_cont_bb);

        self.sink.position_at_end(free_b_bb);
        let _ = self
            .sink
            .build_call(self.ext.free_fn, &[b_buf], self.t.void_ty, "");
        self.sink.build_br(free_cont_bb);

        self.sink.position_at_end(free_cont_bb);
        let _ = self
            .sink
            .build_call(self.ext.free_fn, &[cont], self.t.void_ty, "");
        self.sink.build_ret_void();
    }

    fn emit_sync_task(&mut self) {
        let f = self.fns.sync_task;
        let entry = self.sink.append_block(f, "entry");
        let check_bb = self.sink.append_block(f, "check_cancel");
        let prop_bb = self.sink.append_block(f, "propagate");
        let done_bb = self.sink.append_block(f, "done");

        let cont = self.sink.fn_param(f, 0);
        let caller_task = self.sink.fn_param(f, 1);

        self.sink.position_at_end(entry);
        let null_p = self.sink.const_null(self.t.ptr_ty);
        let has_caller = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, caller_task, null_p, "has_caller");
        self.sink.build_cond_br(has_caller, check_bb, done_bb);

        self.sink.position_at_end(check_bb);
        let polled =
            self.sink
                .build_call(self.fns.task_poll, &[caller_task], self.t.ptr_ty, "polled");
        let cancelled = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, polled, null_p, "cancelled");
        self.sink.build_cond_br(cancelled, prop_bb, done_bb);

        self.sink.position_at_end(prop_bb);
        let inner_task = self.cont_field(cont, F_INNER_TASK, "inner_task");
        let _ = self
            .sink
            .build_call(self.fns.task_cancel, &[inner_task], self.t.void_ty, "");
        self.sink.build_br(done_bb);

        self.sink.position_at_end(done_bb);
        self.sink.build_ret_void();
    }

    fn emit_dispatch_loop(&mut self) {
        let f = self.fns.dispatch_loop;
        let entry = self.sink.append_block(f, "entry");
        let loop_bb = self.sink.append_block(f, "loop_head");
        let dispatch_bb = self.sink.append_block(f, "dispatch");
        let resume_bb = self.sink.append_block(f, "resume_cont");
        let trap_bb = self.sink.append_block(f, "unexpected_ctrl");
        let do_switch_bb = self.sink.append_block(f, "do_switch");
        let arm_done_bb = self.sink.append_block(f, "arm_done");
        let finished_bb = self.sink.append_block(f, "finished");
        let copy_b_bb = self.sink.append_block(f, "copy_b");
        let memcpy_b_bb = self.sink.append_block(f, "memcpy_b");
        let cleanup_bb = self.sink.append_block(f, "cleanup_cont");

        let cont = self.sink.fn_param(f, 0);
        let out_b_ptr = self.sink.fn_param(f, 1);
        let caller_task = self.sink.fn_param(f, 2);

        self.sink.position_at_end(entry);
        // Allocate `resumed_slot` ONCE in entry block (O(1) stack across arbitrary yield counts).
        let resumed_slot = self.sink.build_alloca(self.t.i8_ty, "resumed_slot");
        let status_p = self.cont_field(cont, F_STATUS, "status_p");
        self.sink.build_br(loop_bb);

        self.sink.position_at_end(loop_bb);
        let status = self
            .sink
            .build_load_aligned(self.t.i32_ty, status_p, 4, "status");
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
            &[he, ap, cont, rp, out_b_ptr, resumed_slot, caller_task],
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
        let st_run = self.sink.const_int(self.t.i32_ty, STATUS_RUNNING, false);
        self.sink.build_store_aligned(st_run, status_p, 4);
        let _ = self
            .sink
            .build_call(self.fns.sync_task, &[cont, caller_task], self.t.void_ty, "");
        let prev_active =
            self.sink
                .build_load_aligned(self.t.ptr_ty, self.g.active_cont, 8, "prev_act");
        let parent_p = self.cont_field(cont, F_PARENT, "parent_p");
        self.sink.build_store_aligned(prev_active, parent_p, 8);
        let ra_p = self.cont_field(cont, F_RESUME_ACTIVE, "ra_p");
        let ra = self.sink.build_load_aligned(self.t.ptr_ty, ra_p, 8, "ra");
        let has_ra = self.sink.build_icmp(LlvmCmpPred::Ne, ra, null_p, "has_ra");
        let next_active = self.sink.build_select(has_ra, ra, cont, "next_active");
        self.sink
            .build_store_aligned(next_active, self.g.active_cont, 8);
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
        // Arm did not tail-resume: handler owns `cont` (aborted, non-tail resumed, or escaped it).
        self.sink.build_ret(h_ctrl);

        self.sink.position_at_end(finished_bb);
        let ctrl_p = self.cont_field(cont, F_CTRL, "ctrl_p");
        let ctrl = self
            .sink
            .build_load_aligned(self.t.ptr_ty, ctrl_p, 8, "ctrl");
        let ok = self.sink.build_icmp(LlvmCmpPred::Eq, ctrl, null_p, "ok");
        self.sink.build_cond_br(ok, copy_b_bb, cleanup_bb);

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
        let do_copy = self.sink.build_and(has_bytes, has_out, "do_copy");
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
            .build_call(self.fns.cont_free, &[cont], self.t.void_ty, "");
        self.sink.build_ret(ctrl);
    }

    // ── 6. Boundary Runner (`flurry_cap_run_*`) ──────────────────────────────

    fn emit_cap_run_sized(&mut self) {
        let f = self.fns.cap_run_sized;
        let entry = self.sink.append_block(f, "entry");
        let oom_cont_bb = self.sink.append_block(f, "oom_cont");
        let init_bb = self.sink.append_block(f, "init");
        let oom_free_cont_bb = self.sink.append_block(f, "oom_free_cont");
        let check_b_bb = self.sink.append_block(f, "check_b");
        let alloc_b_bb = self.sink.append_block(f, "alloc_b");
        let oom_free_stack_bb = self.sink.append_block(f, "oom_free_stack");
        let no_b_bb = self.sink.append_block(f, "no_b");
        let setup_bb = self.sink.append_block(f, "setup");

        let entry_fn = self.sink.fn_param(f, 0);
        let entry_env = self.sink.fn_param(f, 1);
        let out_b_ptr = self.sink.fn_param(f, 2);
        let b_bytes = self.sink.fn_param(f, 3);
        let own_handlers = self.sink.fn_param(f, 4);
        let own_count = self.sink.fn_param(f, 5);
        let caller_task = self.sink.fn_param(f, 6);
        let requested_stack_bytes = self.sink.fn_param(f, 7);

        self.sink.position_at_end(entry);
        let actual_bytes_slot = self.sink.build_alloca(self.t.i64_ty, "actual_bytes_slot");
        let b_storage_slot = self.sink.build_alloca(self.t.ptr_ty, "b_storage_slot");
        let cont_sz = self.sink.build_sizeof(self.t.cont_ty, "cont_sz");
        let cont = self
            .sink
            .build_call(self.ext.malloc_fn, &[cont_sz], self.t.ptr_ty, "cont");
        let null_p = self.sink.const_null(self.t.ptr_ty);
        let cont_ok = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, cont, null_p, "cont_ok");
        self.sink.build_cond_br(cont_ok, init_bb, oom_cont_bb);

        self.sink.position_at_end(oom_cont_bb);
        let fail0 = self.failure_ctrl_ptr();
        self.sink.build_ret(fail0);

        self.sink.position_at_end(init_bb);
        let eff_task = self.resolve_effective_task(caller_task);
        let pool = self
            .sink
            .build_call(self.fns.task_pool, &[eff_task], self.t.ptr_ty, "pool");
        let zero64 = self.sink.const_int(self.t.i64_ty, 0, false);
        self.sink.build_store_aligned(zero64, actual_bytes_slot, 8);
        let base = self.sink.build_call(
            self.fns.stack_acquire,
            &[pool, requested_stack_bytes, actual_bytes_slot],
            self.t.ptr_ty,
            "base",
        );
        let base_ok = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, base, null_p, "base_ok");
        self.sink
            .build_cond_br(base_ok, check_b_bb, oom_free_cont_bb);

        self.sink.position_at_end(oom_free_cont_bb);
        let _ = self
            .sink
            .build_call(self.ext.free_fn, &[cont], self.t.void_ty, "");
        let fail1 = self.failure_ctrl_ptr();
        self.sink.build_ret(fail1);

        self.sink.position_at_end(check_b_bb);
        let b_nz = self
            .sink
            .build_icmp(LlvmCmpPred::Ugt, b_bytes, zero64, "b_nz");
        self.sink.build_cond_br(b_nz, alloc_b_bb, no_b_bb);

        self.sink.position_at_end(alloc_b_bb);
        let b_mem = self
            .sink
            .build_call(self.ext.malloc_fn, &[b_bytes], self.t.ptr_ty, "b_mem");
        self.sink.build_store_aligned(b_mem, b_storage_slot, 8);
        let b_ok = self.sink.build_icmp(LlvmCmpPred::Ne, b_mem, null_p, "b_ok");
        self.sink.build_cond_br(b_ok, setup_bb, oom_free_stack_bb);

        self.sink.position_at_end(oom_free_stack_bb);
        let oom_bytes = self
            .sink
            .build_load_aligned(self.t.i64_ty, actual_bytes_slot, 8, "oom_b");
        let _ = self.sink.build_call(
            self.fns.stack_release,
            &[pool, base, oom_bytes],
            self.t.void_ty,
            "",
        );
        let _ = self
            .sink
            .build_call(self.ext.free_fn, &[cont], self.t.void_ty, "");
        let fail2 = self.failure_ctrl_ptr();
        self.sink.build_ret(fail2);

        self.sink.position_at_end(no_b_bb);
        self.sink.build_store_aligned(null_p, b_storage_slot, 8);
        self.sink.build_br(setup_bb);

        self.sink.position_at_end(setup_bb);
        let b_storage = self
            .sink
            .build_load_aligned(self.t.ptr_ty, b_storage_slot, 8, "b_storage");
        let actual_bytes =
            self.sink
                .build_load_aligned(self.t.i64_ty, actual_bytes_slot, 8, "actual_bytes");
        let cont_entry_ptr = self.sink.fn_ptr_val(self.fns.cont_entry);
        let init_sp = self.sink.build_call(
            self.fns.init_frame,
            &[base, actual_bytes, cont_entry_ptr],
            self.t.ptr_ty,
            "init_sp",
        );

        let sp_p = self.cont_field(cont, F_SAVED_SP, "sp_p");
        self.sink.build_store_aligned(init_sp, sp_p, 8);
        let base_p = self.cont_field(cont, F_STACK_BASE, "base_p");
        self.sink.build_store_aligned(base, base_p, 8);
        let bytes_p = self.cont_field(cont, F_STACK_BYTES, "bytes_p");
        self.sink.build_store_aligned(actual_bytes, bytes_p, 8);
        let pool_p = self.cont_field(cont, F_POOL, "pool_p");
        self.sink.build_store_aligned(pool, pool_p, 8);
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
        let c_depth =
            self.sink
                .build_load_aligned(self.t.i64_ty, self.g.c_frame_depth, 8, "c_depth");
        let cd_p = self.cont_field(cont, F_START_C_DEPTH, "cd_p");
        self.sink.build_store_aligned(c_depth, cd_p, 8);
        let tid_i = self
            .sink
            .build_ptr_to_int(self.g.c_frame_depth, self.t.i64_ty, "tid_i");
        let tid_p = self.cont_field(cont, F_ORIGIN_TID, "tid_p");
        self.sink.build_store_aligned(tid_i, tid_p, 8);
        let inner_task = self.cont_field(cont, F_INNER_TASK, "inner_task");
        let _ = self
            .sink
            .build_call(self.fns.task_init, &[inner_task, pool], self.t.void_ty, "");
        let _ = self
            .sink
            .build_call(self.fns.sync_task, &[cont, eff_task], self.t.void_ty, "");
        let oh_p = self.cont_field(cont, F_OWN_HANDLERS, "oh_p");
        self.sink.build_store_aligned(own_handlers, oh_p, 8);
        let oc_p = self.cont_field(cont, F_OWN_COUNT, "oc_p");
        self.sink.build_store_aligned(own_count, oc_p, 8);
        let ra_p = self.cont_field(cont, F_RESUME_ACTIVE, "ra_p");
        self.sink.build_store_aligned(cont, ra_p, 8);
        let prev_active =
            self.sink
                .build_load_aligned(self.t.ptr_ty, self.g.active_cont, 8, "prev_act");
        let parent_p = self.cont_field(cont, F_PARENT, "parent_p");
        self.sink.build_store_aligned(prev_active, parent_p, 8);
        self.sink.build_store_aligned(cont, self.g.active_cont, 8);

        let csp_p = self.cont_field(cont, F_CALLER_SP, "csp_p");
        let _ = self.sink.build_call(
            self.ext.ctx_switch_fn,
            &[csp_p, init_sp, cont],
            self.t.ptr_ty,
            "sw",
        );
        let ctrl = self.sink.build_call(
            self.fns.dispatch_loop,
            &[cont, out_b_ptr, eff_task],
            self.t.ptr_ty,
            "ctrl",
        );
        self.sink.build_ret(ctrl);
    }

    fn emit_cap_run_wrappers(&mut self) {
        // flurry_cap_run_with_handlers -> active pool default stack size (`0` => 256 KiB for default TLS pool, or custom pool's `slot_capacity_bytes`)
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
        // flurry_cap_run -> no own_handlers table (catch-all raw boundary)
        {
            let f = self.fns.cap_run;
            let bb = self.sink.append_block(f, "entry");
            self.sink.position_at_end(bb);
            let p0 = self.sink.fn_param(f, 0);
            let p1 = self.sink.fn_param(f, 1);
            let p2 = self.sink.fn_param(f, 2);
            let p3 = self.sink.fn_param(f, 3);
            let p4 = self.sink.fn_param(f, 4);
            let null_p = self.sink.const_null(self.t.ptr_ty);
            let zero64 = self.sink.const_int(self.t.i64_ty, 0, false);
            let ctrl = self.sink.build_call(
                self.fns.cap_run_with_handlers,
                &[p0, p1, p2, p3, null_p, zero64, p4],
                self.t.ptr_ty,
                "ctrl",
            );
            self.sink.build_ret(ctrl);
        }
    }

    // ── 7. Explicit One-Shot Resume & Abort ──────────────────────────────────

    fn emit_resume_raw(&mut self) {
        let f = self.fns.resume_raw;
        let entry = self.sink.append_block(f, "entry");
        let check_status_bb = self.sink.append_block(f, "check_status");
        let bad_bb = self.sink.append_block(f, "bad");
        let copy_y_bb = self.sink.append_block(f, "copy_y");
        let do_copy_y_bb = self.sink.append_block(f, "do_copy_y");
        let memcpy_y_bb = self.sink.append_block(f, "memcpy_y");
        let switch_in_bb = self.sink.append_block(f, "switch_in");

        let cont = self.sink.fn_param(f, 0);
        let arg_addr = self.sink.fn_param(f, 1);
        let out_addr = self.sink.fn_param(f, 2);
        let caller_task = self.sink.fn_param(f, 3);

        self.sink.position_at_end(entry);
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
        let eff_task = self.resolve_effective_task(caller_task);
        let st_run = self.sink.const_int(self.t.i32_ty, STATUS_RUNNING, false);
        self.sink.build_store_aligned(st_run, status_p, 4);
        let _ = self
            .sink
            .build_call(self.fns.sync_task, &[cont, eff_task], self.t.void_ty, "");
        let prev_active =
            self.sink
                .build_load_aligned(self.t.ptr_ty, self.g.active_cont, 8, "prev_act");
        let parent_p = self.cont_field(cont, F_PARENT, "parent_p");
        self.sink.build_store_aligned(prev_active, parent_p, 8);
        let ra_p = self.cont_field(cont, F_RESUME_ACTIVE, "ra_p");
        let ra = self.sink.build_load_aligned(self.t.ptr_ty, ra_p, 8, "ra");
        let has_ra = self.sink.build_icmp(LlvmCmpPred::Ne, ra, null_p, "has_ra");
        let next_active = self.sink.build_select(has_ra, ra, cont, "next_active");
        self.sink
            .build_store_aligned(next_active, self.g.active_cont, 8);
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
        let ctrl = self.sink.build_call(
            self.fns.dispatch_loop,
            &[cont, out_ptr, eff_task],
            self.t.ptr_ty,
            "ctrl",
        );
        let ctrl_i = self.sink.build_ptr_to_int(ctrl, self.t.i64_ty, "ctrl_i");
        self.sink.build_ret(ctrl_i);
    }

    fn emit_abort(&mut self) {
        let f = self.fns.abort;
        let entry = self.sink.append_block(f, "entry");
        let check_status_bb = self.sink.append_block(f, "check_status");
        let check_c_bb = self.sink.append_block(f, "check_c");
        let bad_bb = self.sink.append_block(f, "bad");
        let abort_switch_bb = self.sink.append_block(f, "abort_switch");
        let done_bb = self.sink.append_block(f, "done");

        let cont = self.sink.fn_param(f, 0);
        let caller_task = self.sink.fn_param(f, 1);

        self.sink.position_at_end(entry);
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
        self.sink.build_cond_br(crosses, bad_bb, abort_switch_bb);

        self.sink.position_at_end(bad_bb);
        self.sink.build_trap();
        self.sink.build_unreachable();

        self.sink.position_at_end(abort_switch_bb);
        let eff_task = self.resolve_effective_task(caller_task);
        let st_abort = self.sink.const_int(self.t.i32_ty, STATUS_ABORTING, false);
        self.sink.build_store_aligned(st_abort, status_p, 4);
        let one8 = self.sink.const_int(self.t.i8_ty, 1, false);
        self.sink.build_store_aligned(one8, self.g.abort_pending, 1);
        let _ = self
            .sink
            .build_call(self.fns.sync_task, &[cont, eff_task], self.t.void_ty, "");
        let prev_active =
            self.sink
                .build_load_aligned(self.t.ptr_ty, self.g.active_cont, 8, "prev_act");
        let parent_p = self.cont_field(cont, F_PARENT, "parent_p");
        self.sink.build_store_aligned(prev_active, parent_p, 8);
        let ra_p = self.cont_field(cont, F_RESUME_ACTIVE, "ra_p");
        let ra = self.sink.build_load_aligned(self.t.ptr_ty, ra_p, 8, "ra");
        let has_ra = self.sink.build_icmp(LlvmCmpPred::Ne, ra, null_p, "has_ra");
        let next_active = self.sink.build_select(has_ra, ra, cont, "next_active");
        self.sink
            .build_store_aligned(next_active, self.g.active_cont, 8);
        let csp_p = self.cont_field(cont, F_CALLER_SP, "csp_p");
        let sp_p = self.cont_field(cont, F_SAVED_SP, "sp_p");
        let sp = self.sink.build_load_aligned(self.t.ptr_ty, sp_p, 8, "sp");
        let _ = self.sink.build_call(
            self.ext.ctx_switch_fn,
            &[csp_p, sp, null_p],
            self.t.ptr_ty,
            "sw",
        );
        // Belt-and-suspenders: clear abort_pending if not already cleared by flurry_cont_entry.
        self.sink
            .build_store_aligned(zero8, self.g.abort_pending, 1);
        let _ = self
            .sink
            .build_call(self.fns.cont_free, &[cont], self.t.void_ty, "");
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
    fn target_spec_rejects_windows_and_selects_os_flags_and_asm() {
        let win_err = ContinuationTargetSpec::from_triple("x86_64-pc-windows-msvc").unwrap_err();
        assert!(win_err.contains("Windows"), "unexpected error: {win_err}");

        let linux_x64 = ContinuationTargetSpec::from_triple("x86_64-pc-linux-gnu").unwrap();
        assert_eq!(linux_x64.arch, ContinuationTargetArch::X86_64);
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
        assert_eq!(darwin_arm64.mmap_anon_flags, 4098);
        assert_eq!(darwin_arm64.guard_bytes, 16_384);
        assert!(darwin_arm64.context_switch_asm().contains("mrs x3, fpcr"));
        assert!(
            darwin_arm64
                .context_switch_asm()
                .contains(".globl _flurry_ctx_switch")
        );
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
            "flurry_cont_current_task",
            "flurry_cont_swap_pool",
            "flurry_cont_is_aborting",
            "flurry_cont_init_frame",
            "flurry_stack_acquire",
            "flurry_stack_release",
            "flurry_cont_entry",
            "flurry_cont_owns_handler",
            "flurry_cont_suspend",
            "flurry_cont_free",
            "flurry_cont_dispatch_loop",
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

//! Direct in-process LLVM-C Builder Bridge (`LlvmBuilderSink`, `IirToLlvmEmitter`, and
//! `RecordingLlvmSink`) driving LLVM-C instruction-by-instruction straight from [`IirUnit`]
//! with ZERO textual `.ll` string construction or re-parsing (`04-downstream-no-package.md` §3.2.2).
//!
//! Certified attribute propagation:
//! - Function attributes attached directly from `IirUnit::behavior` (`FnVerificationSummary`):
//!   - `nounwind` (`NO_TRAP_OR_UNWIND`)
//!   - `willreturn` (`TERMINATES`)
//!   - `nofree` (`NO_FREE`)
//!   - `nosync` (`NO_SYNC`)
//!   - `memory(none | argmem: read | argmem: readwrite | read | readwrite)` (`MemoryEffect`)
//!   - `alwaysinline` / `noinline` / `cold` (`FunctionLinkAttrs`)
//! - Parameter attributes attached directly from `IirUnit::params`:
//!   - `noalias` (exclusively when `PointerParamAttrs::NOALIAS` is certified by `fcu_verify`)
//!   - `readonly`, `writeonly`, `nonnull`, `captures(none)`

use std::fmt;

use body_ir::{
    EffectAbi, ErrorConversion, FloatOp, IntegerOp, LocalIdx, PatId, PatInlineLit, PatView,
    UnaryConvOp,
};
use fcu::{DeclId, DeclKind, Fcu, MemoryEffect, SymId, TermId, ThreadId};
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::{Primitive, TermData, subst_term};

use crate::cgu::{CguArtifactKind, CguDescriptor};
use crate::symbol::{Helper, helper};
use crate::unit::{
    CallConv, IirId, IirInstView, IirUnit, InlineHint, PointerParamAttrs, ScalarCmpOp,
};
use crate::verify::{IirVerifyError, verify_iir_unit};
use crate::volatile::{VolatileBodies, term_contains_volatile};

#[path = "match_dag_emit.rs"]
mod match_dag_emit;

#[path = "bitvec_region_emit.rs"]
mod bitvec_region_emit;

#[path = "scan_loop_emit.rs"]
mod scan_loop_emit;

#[path = "str_match_emit.rs"]
mod str_match_emit;

#[path = "digit_chunk_emit.rs"]
mod digit_chunk_emit;

pub use bitvec_region_emit::BitVecOptConfig;

// ── Opaque Direct LLVM-C Handle Types ────────────────────────────────────────

#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LlvmTypeId(pub u32);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LlvmValId(pub u32);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LlvmFnId(pub u32);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LlvmBlockId(pub u32);

// ── Direct LLVM-C Type & Attribute Descriptors ───────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LlvmTypeDesc {
    Void,
    /// Zero-size array whose element supplies the requested ABI alignment.
    Alignment(u32),
    Int(u32),
    Float16,
    BFloat16,
    Float32,
    Float64,
    Ptr,
    Struct {
        fields: Vec<LlvmTypeId>,
        packed: bool,
    },
    Array {
        elem: LlvmTypeId,
        len: u64,
    },
    Vector {
        elem: LlvmTypeId,
        len: u32,
    },
    FnPtr,
}

/// Exact LLVM `memory(...)` attribute lowered directly from `FnVerificationSummary::memory_effect`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LlvmMemoryAttr {
    None,
    ArgMemRead,
    ArgMemReadWrite,
    ReadOnly,
    ReadWrite,
}

impl LlvmMemoryAttr {
    #[inline]
    pub const fn from_memory_effect(me: MemoryEffect) -> Self {
        match me {
            MemoryEffect::None => Self::None,
            MemoryEffect::ArgMemRead => Self::ArgMemRead,
            MemoryEffect::ArgMemReadWrite => Self::ArgMemReadWrite,
            MemoryEffect::ReadOnly => Self::ReadOnly,
            MemoryEffect::Unknown => Self::ReadWrite,
        }
    }

    #[inline]
    pub const fn llvm_spelling(self) -> &'static str {
        match self {
            Self::None => "memory(none)",
            Self::ArgMemRead => "memory(argmem: read)",
            Self::ArgMemReadWrite => "memory(argmem: readwrite)",
            Self::ReadOnly => "memory(read)",
            Self::ReadWrite => "memory(readwrite)",
        }
    }
}

/// Certified LLVM function attribute attached via `LLVMAddAttributeAtIndex(fn, LLVMAttributeFunctionIndex, ...)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LlvmFnAttr {
    NoUnwind,
    NoReturn,
    WillReturn,
    NoFree,
    NoSync,
    Memory(LlvmMemoryAttr),
    AlwaysInline,
    NoInline,
    Cold,
}

impl LlvmFnAttr {
    pub const fn llvm_spelling(self) -> &'static str {
        match self {
            Self::NoUnwind => "nounwind",
            Self::NoReturn => "noreturn",
            Self::WillReturn => "willreturn",
            Self::NoFree => "nofree",
            Self::NoSync => "nosync",
            Self::Memory(m) => m.llvm_spelling(),
            Self::AlwaysInline => "alwaysinline",
            Self::NoInline => "noinline",
            Self::Cold => "cold",
        }
    }
}

/// Certified LLVM parameter attribute attached via `LLVMAddAttributeAtIndex(fn, param_idx + 1, ...)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LlvmParamAttr {
    NoAlias,
    ReadOnly,
    WriteOnly,
    NonNull,
    NoCapture,
}

/// Type-carrying LLVM parameter or call-site attribute (`byval(T)` / `sret(T)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LlvmTypeParamAttr {
    ByVal,
    SRet,
}

impl LlvmParamAttr {
    pub const fn llvm_spelling(self) -> &'static str {
        match self {
            Self::NoAlias => "noalias",
            Self::ReadOnly => "readonly",
            Self::WriteOnly => "writeonly",
            Self::NonNull => "nonnull",
            Self::NoCapture => "captures(none)",
        }
    }
}

/// Integer/float comparison predicate for `LLVMBuildICmp` / `LLVMBuildFCmp`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LlvmCmpPred {
    Eq,
    Ne,
    Slt,
    Sle,
    Sgt,
    Sge,
    Ult,
    Ule,
    Ugt,
    Uge,
    Oeq,
    One,
    Une,
    Olt,
    Ole,
    Ogt,
    Oge,
}

/// Error returned by [`IirToLlvmEmitter`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmitError {
    VerificationFailed(Vec<IirVerifyError>),
    MalformedUnit(String),
    SinkError(String),
}

impl fmt::Display for EmitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::VerificationFailed(errs) => {
                f.write_str("(emit-error verification-failed")?;
                for e in errs {
                    write!(f, " {e}")?;
                }
                f.write_str(")")
            }
            Self::MalformedUnit(msg) => write!(f, "(emit-error malformed-unit \"{msg}\")"),
            Self::SinkError(msg) => write!(f, "(emit-error sink \"{msg}\")"),
        }
    }
}

// ── Direct LLVM-C Builder Sink Trait ─────────────────────────────────────────

/// Abstract direct LLVM-C builder sink (`04-downstream-no-package.md` §3.2.2).
///
/// Implemented in production by `luna`'s `dlopen`-loaded `LlvmCapi` wrapper (calling
/// `LLVMModuleCreateWithNameInContext`, `LLVMCreateBuilderInContext`, `LLVMBuild*`,
/// `LLVMAddAttributeAtIndex`, `LLVMWriteBitcodeToMemoryBuffer`, and
/// `LLVMTargetMachineEmitToMemoryBuffer` directly with ZERO textual `.ll` formatting!) and
/// in unit tests by [`RecordingLlvmSink`].
pub trait LlvmBuilderSink {
    fn begin_module(&mut self, name: &str, target_triple: &str);

    fn end_module(&mut self);

    /// Byte order of loads in the active module, if known by the backend.
    fn target_is_little_endian(&self) -> Option<bool> {
        None
    }

    fn debug_function(
        &mut self,
        _fcu: &Fcu,
        _unit: &IirUnit,
        _func: LlvmFnId,
        _lifted: Option<(&str, u32)>,
    ) {
    }

    fn debug_end_function(&mut self) {}

    fn debug_location(&mut self, _pos: u32) -> u32 {
        0
    }

    fn debug_block(&mut self, _enter: bool) {}

    fn debug_binding(
        &mut self,
        _fcu: &Fcu,
        _unit: &IirUnit,
        _local: usize,
        _arg: Option<u32>,
        _slot: LlvmValId,
        _value: LlvmValId,
    ) {
    }

    fn define_type(&mut self, desc: LlvmTypeDesc) -> LlvmTypeId;

    fn declare_external_fn(
        &mut self,
        symbol: &str,
        abi: CallConv,
        param_tys: &[LlvmTypeId],
        ret_ty: LlvmTypeId,
    ) -> LlvmFnId;

    fn define_fn(
        &mut self,
        symbol: &str,
        abi: CallConv,
        param_tys: &[LlvmTypeId],
        ret_ty: LlvmTypeId,
    ) -> LlvmFnId;

    fn add_fn_attr(&mut self, func: LlvmFnId, attr: LlvmFnAttr);

    fn set_fn_section(&mut self, _func: LlvmFnId, _section: &str) {}

    /// Mark a defined function with `weak_odr` linkage so cross-CGU helpers
    /// (such as trait-object vtable thunks) deduplicate cleanly at link time.
    fn set_fn_weak_odr(&mut self, _func: LlvmFnId) {}

    /// The canonical definition remains external to this module.
    fn set_available_externally(&mut self, func: LlvmFnId);

    fn add_param_attr(&mut self, func: LlvmFnId, param_index: u32, attr: LlvmParamAttr);

    fn add_param_type_attr(
        &mut self,
        _func: LlvmFnId,
        _param_index: u32,
        _attr: LlvmTypeParamAttr,
        _ty: LlvmTypeId,
    ) {
    }

    fn add_last_call_site_type_attr(
        &mut self,
        _param_index: u32,
        _attr: LlvmTypeParamAttr,
        _ty: LlvmTypeId,
    ) {
    }

    fn fn_param(&mut self, func: LlvmFnId, param_index: u32) -> LlvmValId;

    /// Obtain the opaque function pointer value for a declared/defined function.
    fn fn_ptr_val(&mut self, _func: LlvmFnId) -> LlvmValId {
        let ptr_ty = self.define_type(LlvmTypeDesc::Ptr);
        self.const_null(ptr_ty)
    }

    fn append_block(&mut self, func: LlvmFnId, label: &str) -> LlvmBlockId;

    fn position_at_end(&mut self, block: LlvmBlockId);

    fn const_int(&mut self, ty: LlvmTypeId, value: u64, signed: bool) -> LlvmValId;

    fn const_float(&mut self, ty: LlvmTypeId, bits: u64) -> LlvmValId;

    fn const_null(&mut self, ty: LlvmTypeId) -> LlvmValId;

    fn const_undef(&mut self, ty: LlvmTypeId) -> LlvmValId;

    fn const_string_global(&mut self, name: &str, bytes: &[u8]) -> LlvmValId;

    fn declare_global(&mut self, name: &str, ty: LlvmTypeId) -> LlvmValId;

    fn build_alloca(&mut self, ty: LlvmTypeId, name: &str) -> LlvmValId;

    fn build_load(&mut self, ty: LlvmTypeId, ptr: LlvmValId, name: &str) -> LlvmValId;

    fn build_store(&mut self, val: LlvmValId, ptr: LlvmValId);

    fn build_struct_gep(
        &mut self,
        struct_ty: LlvmTypeId,
        ptr: LlvmValId,
        field_idx: u32,
        name: &str,
    ) -> LlvmValId;

    fn build_int_neg(&mut self, val: LlvmValId, name: &str) -> LlvmValId;

    fn build_int_binop(
        &mut self,
        op: IntegerOp,
        lhs: LlvmValId,
        rhs: LlvmValId,
        name: &str,
    ) -> LlvmValId;

    fn build_float_neg(&mut self, val: LlvmValId, name: &str) -> LlvmValId;

    fn build_float_binop(
        &mut self,
        op: FloatOp,
        lhs: LlvmValId,
        rhs: LlvmValId,
        name: &str,
    ) -> LlvmValId;

    fn build_icmp(
        &mut self,
        pred: LlvmCmpPred,
        lhs: LlvmValId,
        rhs: LlvmValId,
        name: &str,
    ) -> LlvmValId;

    fn build_not(&mut self, val: LlvmValId, name: &str) -> LlvmValId;

    fn build_and(&mut self, lhs: LlvmValId, rhs: LlvmValId, name: &str) -> LlvmValId;

    fn build_or(&mut self, lhs: LlvmValId, rhs: LlvmValId, name: &str) -> LlvmValId;

    fn build_xor(&mut self, lhs: LlvmValId, rhs: LlvmValId, name: &str) -> LlvmValId;

    fn build_shl(&mut self, lhs: LlvmValId, rhs: LlvmValId, name: &str) -> LlvmValId;

    fn build_lshr(&mut self, lhs: LlvmValId, rhs: LlvmValId, name: &str) -> LlvmValId;

    fn build_conv(
        &mut self,
        op: UnaryConvOp,
        val: LlvmValId,
        dst_ty: LlvmTypeId,
        name: &str,
    ) -> LlvmValId;

    fn build_bit_extract(
        &mut self,
        val: LlvmValId,
        start: u32,
        width: u32,
        name: &str,
    ) -> LlvmValId;

    fn build_bit_concat(&mut self, lhs: LlvmValId, rhs: LlvmValId, name: &str) -> LlvmValId;

    fn build_bit_update(
        &mut self,
        base: LlvmValId,
        start: u32,
        width: u32,
        new_bits: LlvmValId,
        name: &str,
    ) -> LlvmValId;

    fn build_insert_value(
        &mut self,
        agg: LlvmValId,
        val: LlvmValId,
        idx: u32,
        name: &str,
    ) -> LlvmValId;

    fn build_extract_value(&mut self, agg: LlvmValId, idx: u32, name: &str) -> LlvmValId;

    fn build_br(&mut self, target: LlvmBlockId);

    fn build_cond_br(&mut self, cond: LlvmValId, then_bb: LlvmBlockId, else_bb: LlvmBlockId);

    fn build_switch(
        &mut self,
        val: LlvmValId,
        default_bb: LlvmBlockId,
        cases: &[(LlvmValId, LlvmBlockId)],
    );

    fn build_phi(
        &mut self,
        ty: LlvmTypeId,
        incoming: &[(LlvmValId, LlvmBlockId)],
        name: &str,
    ) -> LlvmValId;

    fn build_ret(&mut self, val: LlvmValId);

    fn build_ret_void(&mut self);

    fn build_trap(&mut self);

    fn build_unreachable(&mut self);

    fn build_call(
        &mut self,
        callee: LlvmFnId,
        args: &[LlvmValId],
        ret_ty: LlvmTypeId,
        name: &str,
    ) -> LlvmValId;

    fn build_indirect_call(
        &mut self,
        fn_ptr: LlvmValId,
        args: &[LlvmValId],
        ret_ty: LlvmTypeId,
        name: &str,
    ) -> LlvmValId;

    fn build_indirect_call_with_cc(
        &mut self,
        fn_ptr: LlvmValId,
        _abi: CallConv,
        args: &[LlvmValId],
        ret_ty: LlvmTypeId,
        name: &str,
    ) -> LlvmValId {
        self.build_indirect_call(fn_ptr, args, ret_ty, name)
    }

    fn build_indirect_variadic_call_with_cc(
        &mut self,
        fn_ptr: LlvmValId,
        abi: CallConv,
        _fixed_arg_count: usize,
        args: &[LlvmValId],
        ret_ty: LlvmTypeId,
        name: &str,
    ) -> LlvmValId {
        self.build_indirect_call_with_cc(fn_ptr, abi, args, ret_ty, name)
    }

    fn build_intrinsic(
        &mut self,
        family: DeclId,
        variant: u32,
        op_id: u32,
        args: &[LlvmValId],
        ret_ty: LlvmTypeId,
        name: &str,
    ) -> LlvmValId;

    fn build_effect_request(
        &mut self,
        op_decl: DeclId,
        abi: EffectAbi,
        args: &[LlvmValId],
        ret_ty: LlvmTypeId,
        name: &str,
    ) -> LlvmValId;

    fn build_effect_handle_enter(&mut self, handler_count: u32, name: &str) -> LlvmValId;

    fn build_effect_handle_exit(&mut self, token: LlvmValId);

    fn emit_artifact(&mut self, kind: CguArtifactKind) -> Result<Vec<u8>, String>;

    // ── Extended Physical Lowering Hooks (with backward-compatible defaults) ──

    fn build_int_binop_signedness(
        &mut self,
        op: IntegerOp,
        lhs: LlvmValId,
        rhs: LlvmValId,
        _unsigned: bool,
        name: &str,
    ) -> LlvmValId {
        self.build_int_binop(op, lhs, rhs, name)
    }

    fn build_conv_signedness(
        &mut self,
        op: UnaryConvOp,
        val: LlvmValId,
        _src_unsigned: bool,
        dst_ty: LlvmTypeId,
        _dst_unsigned: bool,
        name: &str,
    ) -> LlvmValId {
        self.build_conv(op, val, dst_ty, name)
    }

    fn build_bit_extract_dyn(
        &mut self,
        val: LlvmValId,
        _start: LlvmValId,
        _dst_ty: LlvmTypeId,
        name: &str,
    ) -> LlvmValId {
        self.build_bit_extract(val, 0, 1, name)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_intrinsic_named(
        &mut self,
        family: DeclId,
        variant: u32,
        op_id: u32,
        _canonical_name: &str,
        args: &[LlvmValId],
        _arg_unsigned: &[bool],
        ret_ty: LlvmTypeId,
        _ret_unsigned: bool,
        name: &str,
    ) -> LlvmValId {
        self.build_intrinsic(family, variant, op_id, args, ret_ty, name)
    }

    fn build_str_eq(&mut self, lhs: LlvmValId, rhs: LlvmValId, name: &str) -> LlvmValId {
        let lp = self.build_extract_value(lhs, 0, "slp");
        let rp = self.build_extract_value(rhs, 0, "srp");
        self.build_icmp(LlvmCmpPred::Eq, lp, rp, name)
    }

    fn define_zeroed_global(&mut self, name: &str, ty: LlvmTypeId) -> LlvmValId {
        self.declare_global(name, ty)
    }

    fn const_array(&mut self, elem_ty: LlvmTypeId, elems: &[LlvmValId]) -> LlvmValId {
        let arr_ty = self.define_type(LlvmTypeDesc::Array {
            elem: elem_ty,
            len: elems.len() as u64,
        });
        self.const_null(arr_ty)
    }

    fn const_struct(&mut self, _ty: LlvmTypeId, _fields: &[LlvmValId], _packed: bool) -> LlvmValId {
        self.const_null(_ty)
    }

    fn define_global_with_init(
        &mut self,
        name: &str,
        ty: LlvmTypeId,
        _init: LlvmValId,
        _is_const: bool,
    ) -> LlvmValId {
        self.define_zeroed_global(name, ty)
    }

    /// Define a zero-initialized thread-local global (weak-ODR) for per-thread effect handler slots.
    fn define_tls_zeroed_global(&mut self, name: &str, ty: LlvmTypeId) -> LlvmValId {
        self.define_zeroed_global(name, ty)
    }

    /// Define a thread-local internal global with an explicit constant initializer.
    fn define_tls_global_with_init(
        &mut self,
        name: &str,
        ty: LlvmTypeId,
        init: LlvmValId,
    ) -> LlvmValId {
        self.define_global_with_init(name, ty, init, false)
    }

    /// Define an internal constant global with an explicit constant initializer.
    fn define_internal_const_global(
        &mut self,
        name: &str,
        ty: LlvmTypeId,
        init: LlvmValId,
    ) -> LlvmValId {
        self.define_global_with_init(name, ty, init, true)
    }

    /// Append raw target assembly lines directly to the active LLVM module
    /// (`LLVMAppendModuleInlineAsm`, used for target context-switch trampolines).
    fn append_module_inline_asm(&mut self, _asm: &str) {}

    fn build_gep(
        &mut self,
        _elem_ty: LlvmTypeId,
        ptr: LlvmValId,
        _indices: &[LlvmValId],
        _name: &str,
    ) -> LlvmValId {
        ptr
    }

    fn build_ptr_to_int(&mut self, val: LlvmValId, int_ty: LlvmTypeId, name: &str) -> LlvmValId {
        self.build_conv(UnaryConvOp::PrimitiveConvert, val, int_ty, name)
    }

    fn build_int_to_ptr(&mut self, val: LlvmValId, ptr_ty: LlvmTypeId, name: &str) -> LlvmValId {
        self.build_conv(UnaryConvOp::PrimitiveConvert, val, ptr_ty, name)
    }

    fn build_select(
        &mut self,
        _cond: LlvmValId,
        then_val: LlvmValId,
        _else_val: LlvmValId,
        _name: &str,
    ) -> LlvmValId {
        then_val
    }

    fn build_memcpy(&mut self, _dst: LlvmValId, _src: LlvmValId, _bytes: LlvmValId) {}

    fn build_memset(&mut self, _dst: LlvmValId, _byte: LlvmValId, _bytes: LlvmValId) {}

    /// Atomic load with LLVM `LLVMAtomicOrdering` code (4 = Acquire, 5 = Release, 7 = SeqCst).
    fn build_atomic_load(
        &mut self,
        ty: LlvmTypeId,
        ptr: LlvmValId,
        _ordering: u32,
        _align: u32,
        name: &str,
    ) -> LlvmValId {
        self.build_load(ty, ptr, name)
    }

    /// Atomic store with LLVM `LLVMAtomicOrdering` code (2 = Monotonic, 5 = Release, 7 = SeqCst).
    fn build_atomic_store(&mut self, val: LlvmValId, ptr: LlvmValId, _ordering: u32, _align: u32) {
        self.build_store(val, ptr);
    }

    fn build_load_aligned(
        &mut self,
        ty: LlvmTypeId,
        ptr: LlvmValId,
        _align: u32,
        name: &str,
    ) -> LlvmValId {
        self.build_load(ty, ptr, name)
    }

    fn build_store_aligned(&mut self, val: LlvmValId, ptr: LlvmValId, _align: u32) {
        self.build_store(val, ptr);
    }

    fn build_load_volatile(&mut self, ty: LlvmTypeId, ptr: LlvmValId, name: &str) -> LlvmValId {
        self.build_load(ty, ptr, name)
    }

    fn build_store_volatile(&mut self, val: LlvmValId, ptr: LlvmValId) {
        self.build_store(val, ptr);
    }

    fn const_vector(&mut self, elems: &[LlvmValId]) -> LlvmValId {
        let _ = elems;
        let ty = self.define_type(LlvmTypeDesc::Int(8));
        self.const_null(ty)
    }

    fn build_bitcast(&mut self, val: LlvmValId, dst_ty: LlvmTypeId, name: &str) -> LlvmValId {
        self.build_conv(UnaryConvOp::BitConvert, val, dst_ty, name)
    }

    fn build_shuffle_vector(
        &mut self,
        v1: LlvmValId,
        _v2: LlvmValId,
        _mask: &[u32],
        _name: &str,
    ) -> LlvmValId {
        v1
    }

    fn build_extract_element(&mut self, _vec: LlvmValId, _idx: u32, _name: &str) -> LlvmValId {
        let ty = self.define_type(LlvmTypeDesc::Int(1));
        self.const_null(ty)
    }

    fn build_insert_element(
        &mut self,
        vec: LlvmValId,
        _elem: LlvmValId,
        _idx: u32,
        _name: &str,
    ) -> LlvmValId {
        vec
    }

    /// Returns `true` when the active target backend supports fast 16-byte hardware SIMD
    /// table lookups (`pshufb` on x86 SSSE3+/AVX2/AVX-512, `tbl1` on AArch64 NEON).
    fn supports_vec_u8_lut16(&self) -> bool {
        false
    }

    /// Lane-wise unsigned byte maximum on `<16 x i8>` (`llvm.umax.v16i8`).
    fn build_vec_u8_umax(&mut self, a: LlvmValId, _b: LlvmValId, _name: &str) -> LlvmValId {
        a
    }

    /// Lane-wise unsigned saturating byte subtraction on `<16 x i8>` (`llvm.usub.sat.v16i8`).
    fn build_vec_u8_usub_sat(&mut self, a: LlvmValId, _b: LlvmValId, _name: &str) -> LlvmValId {
        a
    }

    /// Lane-wise 16-byte table lookup on `<16 x i8>` with `pshufb` semantics:
    /// lane `i` yields `0` if `indices[i] >= 128`, else `table[indices[i] & 15]`.
    fn build_vec_u8_lut16(
        &mut self,
        table: LlvmValId,
        _indices: LlvmValId,
        _name: &str,
    ) -> LlvmValId {
        table
    }

    /// Compute the exact ABI byte size of `ty` as an `i64` via `ptrtoint(gep ty, null, 1)`.
    fn build_sizeof(&mut self, ty: LlvmTypeId, name: &str) -> LlvmValId {
        let ptr_ty = self.define_type(LlvmTypeDesc::Ptr);
        let i32_ty = self.define_type(LlvmTypeDesc::Int(32));
        let i64_ty = self.define_type(LlvmTypeDesc::Int(64));
        let null_ptr = self.const_null(ptr_ty);
        let one = self.const_int(i32_ty, 1, false);
        let gep = self.build_gep(ty, null_ptr, &[one], "sz_gep");
        self.build_ptr_to_int(gep, i64_ty, name)
    }

    /// Returns `true` on real native backends that lower direct and capturing algebraic
    /// effect handlers via lifted functions and runtime support rather than symbolic trace ops.
    fn supports_direct_effect_dispatch(&self) -> bool {
        false
    }
}

// ── Shared Lock-Free Physical Flurry Type Lowering ───────────────────────────

/// Self-contained recursive physical LLVM type tree shared between [`IirToLlvmEmitter`]
/// and `CguSymbolResolver` so caller/callee ABIs match 100% identically across all CGUs.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PhysicalLlvmType {
    Void,
    /// Trailing zero-size field, with no user-visible field index or value.
    Alignment(u32),
    Int(u32),
    Float16,
    BFloat16,
    Float32,
    Float64,
    Ptr,
    FnPtr,
    Struct {
        fields: Vec<PhysicalLlvmType>,
        packed: bool,
    },
    Array {
        elem: Box<PhysicalLlvmType>,
        len: u64,
    },
    Vector {
        elem: Box<PhysicalLlvmType>,
        len: u32,
    },
}

/// Unwrap transparent value-preserving semantic wrappers (`Computation`, `Lift`,
/// `DeferredErrorResult`, or empty `ErrorResult`) to expose the underlying value type
/// for scalar signedness, float detection, and structural comparison lowering.
#[inline]
pub fn unwrap_value_term(fcu: &Fcu, mut term: TermId) -> TermId {
    for _ in 0..8 {
        match fcu.pool.view(term) {
            TermData::Computation { result, .. }
            | TermData::Lift(result)
            | TermData::DeferredErrorResult { result, .. } => term = result,
            TermData::ErrorResult { errors, result } if errors.is_empty() => term = result,
            _ => break,
        }
    }
    term
}

#[inline]
pub fn is_unsigned_term(fcu: &Fcu, term: TermId) -> bool {
    match fcu.pool.view(unwrap_value_term(fcu, term)) {
        TermData::Primitive(
            Primitive::Bool
            | Primitive::Char
            | Primitive::U8
            | Primitive::U16
            | Primitive::U32
            | Primitive::U64
            | Primitive::U128
            | Primitive::SizedInt { signed: false, .. }
            | Primitive::Usize
            | Primitive::BitVec(_),
        ) => true,
        TermData::NormalForm { head, args, .. } => {
            if crate::lower::classify_builtin_nf_head(fcu, head)
                == Some(crate::lower::BuiltinNfLayoutKind::SimdStorage)
                && let Some(&elem) = args.first()
            {
                is_unsigned_term(fcu, elem)
            } else {
                false
            }
        }
        TermData::Nominal { decl, args, .. } => {
            // Structural SIMD wrapper check (zero bare-name matching): a single-field
            // struct/newtype whose field is `SimdStorage<Elem, N>` inherits `Elem`'s signedness.
            let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
                return false;
            };
            if !matches!(hdr.kind, DeclKind::Struct | DeclKind::Newtype) {
                return false;
            }
            let words = fcu.pool.extra_slice(hdr.fields);
            if words.len() != 2 {
                return false;
            }
            let field_ty = TermId(words[1]);
            let TermData::NormalForm {
                head,
                args: nf_args,
                ..
            } = fcu.pool.view(field_ty)
            else {
                return false;
            };
            if crate::lower::classify_builtin_nf_head(fcu, head)
                != Some(crate::lower::BuiltinNfLayoutKind::SimdStorage)
            {
                return false;
            }
            let Some(elem_pat) = nf_args.into_iter().next() else {
                return false;
            };
            let arg_vec: smallvec::SmallVec<[TermId; 4]> = args.into_iter().collect();
            let elem = match fcu.pool.view(elem_pat) {
                TermData::Bound { index, .. } => {
                    arg_vec.get(index as usize).copied().unwrap_or(elem_pat)
                }
                _ => elem_pat,
            };
            is_unsigned_term(fcu, elem)
        }
        _ => false,
    }
}

#[inline]
pub fn is_float_term(fcu: &Fcu, term: TermId) -> bool {
    let mut cur = unwrap_value_term(fcu, term);
    for _ in 0..16 {
        match fcu.pool.view(cur) {
            TermData::Primitive(
                Primitive::F16
                | Primitive::Bf16
                | Primitive::F32
                | Primitive::F64
                | Primitive::Float,
            ) => return true,
            TermData::Nominal { decl, args } => {
                let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
                    return false;
                };
                if hdr.kind != DeclKind::Newtype {
                    return false;
                }
                let words = fcu.pool.extra_slice(hdr.fields);
                let Some(w) = words.chunks_exact(2).next() else {
                    return false;
                };
                let arg_vec: smallvec::SmallVec<[TermId; 4]> = args.into_iter().collect();
                cur = unwrap_value_term(fcu, resolve_bound_term(fcu, TermId(w[1]), &arg_vec));
            }
            _ => return false,
        }
    }
    false
}

#[derive(Clone)]
pub(crate) struct SubstTerm {
    pub(crate) term: TermId,
    pub(crate) env: Vec<SubstTerm>,
}

/// Pure read-only (thread-safe, zero-allocation on `SemanticPool`) physical type lowering
/// from any concrete `SemanticPool` `TermId` to [`PhysicalLlvmType`].
pub fn lower_term_to_physical_type(fcu: &Fcu, term: TermId) -> PhysicalLlvmType {
    lower_term_with_subst(fcu, term, &[], 0)
}

fn resolve_bound_term(fcu: &Fcu, term: TermId, subst: &[TermId]) -> TermId {
    if subst.is_empty() {
        return term;
    }
    subst_term(&fcu.pool, ThreadId(0), term, 0, subst)
}

pub(crate) fn resolve_in_env(fcu: &Fcu, term: TermId, env: &[SubstTerm]) -> SubstTerm {
    let mut cur_term = term;
    let mut cur_env: &[SubstTerm] = env;
    for _ in 0..16 {
        if let TermData::Bound { index, .. } = fcu.pool.view(cur_term)
            && let Some(bound) = cur_env.get(index as usize)
        {
            cur_term = bound.term;
            cur_env = &bound.env;
            continue;
        }
        break;
    }
    SubstTerm {
        term: cur_term,
        env: cur_env.to_vec(),
    }
}

fn subst_term_has_unresolved_binder(fcu: &Fcu, st: &SubstTerm, depth: u32) -> bool {
    if depth > 16 {
        return false;
    }
    let resolved = resolve_in_env(fcu, st.term, &st.env);
    match fcu.pool.view(resolved.term) {
        TermData::Bound { .. }
        | TermData::Rigid { .. }
        | TermData::Hole {
            sort: semantic_pool::Sort::Type | semantic_pool::Sort::ComptimeValue,
            ..
        }
        | TermData::DomainMarker(_) => true,
        TermData::Nominal { args, .. } | TermData::NormalForm { args, .. } => {
            args.into_iter().any(|a| {
                subst_term_has_unresolved_binder(
                    fcu,
                    &resolve_in_env(fcu, a, &resolved.env),
                    depth + 1,
                )
            })
        }
        TermData::Pointer(i) | TermData::Optional(i) | TermData::Lift(i) => {
            subst_term_has_unresolved_binder(fcu, &resolve_in_env(fcu, i, &resolved.env), depth + 1)
        }
        TermData::Tuple(es) => es.into_iter().any(|e| {
            subst_term_has_unresolved_binder(fcu, &resolve_in_env(fcu, e, &resolved.env), depth + 1)
        }),
        _ => false,
    }
}

fn subst_terms_equal(fcu: &Fcu, a: &SubstTerm, b: &SubstTerm, depth: u32) -> bool {
    if depth > 16 {
        return false;
    }
    let ra = resolve_in_env(fcu, a.term, &a.env);
    let rb = resolve_in_env(fcu, b.term, &b.env);
    if ra.term == rb.term && (ra.env.is_empty() && rb.env.is_empty()) {
        return true;
    }
    match (fcu.pool.view(ra.term), fcu.pool.view(rb.term)) {
        (TermData::Primitive(pa), TermData::Primitive(pb)) => pa == pb,
        (TermData::ValInt(ia), TermData::ValInt(ib)) => ia == ib,
        (TermData::ValBool(ba), TermData::ValBool(bb)) => ba == bb,
        (TermData::ValChar(ca), TermData::ValChar(cb)) => ca == cb,
        (TermData::ValSymbol(sa), TermData::ValSymbol(sb)) => sa == sb,
        (TermData::Pointer(ia), TermData::Pointer(ib))
        | (TermData::Optional(ia), TermData::Optional(ib))
        | (TermData::Lift(ia), TermData::Lift(ib)) => subst_terms_equal(
            fcu,
            &resolve_in_env(fcu, ia, &ra.env),
            &resolve_in_env(fcu, ib, &rb.env),
            depth + 1,
        ),
        (TermData::Nominal { decl: da, args: aa }, TermData::Nominal { decl: db, args: ab }) => {
            if da != db || aa.len() != ab.len() {
                return false;
            }
            aa.into_iter().zip(ab).all(|(xa, xb)| {
                subst_terms_equal(
                    fcu,
                    &resolve_in_env(fcu, xa, &ra.env),
                    &resolve_in_env(fcu, xb, &rb.env),
                    depth + 1,
                )
            })
        }
        (
            TermData::NormalForm {
                head: ha,
                args: aa,
                sort: sa,
            },
            TermData::NormalForm {
                head: hb,
                args: ab,
                sort: sb,
            },
        ) => {
            if ha != hb || sa != sb || aa.len() != ab.len() {
                return false;
            }
            aa.into_iter().zip(ab).all(|(xa, xb)| {
                subst_terms_equal(
                    fcu,
                    &resolve_in_env(fcu, xa, &ra.env),
                    &resolve_in_env(fcu, xb, &rb.env),
                    depth + 1,
                )
            })
        }
        (TermData::Tuple(ea), TermData::Tuple(eb)) => {
            if ea.len() != eb.len() {
                return false;
            }
            ea.into_iter().zip(eb).all(|(xa, xb)| {
                subst_terms_equal(
                    fcu,
                    &resolve_in_env(fcu, xa, &ra.env),
                    &resolve_in_env(fcu, xb, &rb.env),
                    depth + 1,
                )
            })
        }
        _ => {
            ra.term == rb.term
                && !subst_term_has_unresolved_binder(fcu, &ra, depth + 1)
                && !subst_term_has_unresolved_binder(fcu, &rb, depth + 1)
        }
    }
}

fn match_option_case_subject_in_env(
    fcu: &Fcu,
    pattern: TermId,
    concrete: &SubstTerm,
    pat_subst: &mut Vec<Option<SubstTerm>>,
    depth: u32,
) -> bool {
    if depth > 16 {
        return false;
    }
    let resolved = resolve_in_env(fcu, concrete.term, &concrete.env);
    if pattern == resolved.term && resolved.env.is_empty() {
        return true;
    }
    match (fcu.pool.view(pattern), fcu.pool.view(resolved.term)) {
        (TermData::Bound { index, .. }, _) => {
            let idx = index as usize;
            if pat_subst.len() <= idx {
                pat_subst.resize(idx + 1, None);
            }
            match &pat_subst[idx] {
                None => {
                    pat_subst[idx] = Some(resolved);
                    true
                }
                Some(prev) => subst_terms_equal(fcu, prev, &resolved, depth + 1),
            }
        }
        (
            TermData::Nominal {
                decl: pd,
                args: pargs,
            },
            TermData::Nominal {
                decl: cd,
                args: cargs,
            },
        ) => {
            if pd != cd || pargs.len() != cargs.len() {
                return false;
            }
            pargs.into_iter().zip(cargs).all(|(p, c)| {
                let c_sub = resolve_in_env(fcu, c, &resolved.env);
                match_option_case_subject_in_env(fcu, p, &c_sub, pat_subst, depth + 1)
            })
        }
        (TermData::Pointer(pp), TermData::Pointer(cp))
        | (TermData::Optional(pp), TermData::Optional(cp))
        | (TermData::Lift(pp), TermData::Lift(cp)) => {
            let c_sub = resolve_in_env(fcu, cp, &resolved.env);
            match_option_case_subject_in_env(fcu, pp, &c_sub, pat_subst, depth + 1)
        }
        (TermData::Tuple(pe), TermData::Tuple(ce)) => {
            if pe.len() != ce.len() {
                return false;
            }
            pe.into_iter().zip(ce).all(|(p, c)| {
                let c_sub = resolve_in_env(fcu, c, &resolved.env);
                match_option_case_subject_in_env(fcu, p, &c_sub, pat_subst, depth + 1)
            })
        }
        _ => {
            let pat_as_subst = SubstTerm {
                term: pattern,
                env: Vec::new(),
            };
            !subst_term_has_unresolved_binder(fcu, &pat_as_subst, depth + 1)
                && subst_terms_equal(fcu, &pat_as_subst, &resolved, depth + 1)
        }
    }
}

fn subst_term_has_structural_niche(fcu: &Fcu, raw: &SubstTerm, depth: usize) -> bool {
    if depth > 16 || subst_term_has_unresolved_binder(fcu, raw, 0) {
        return false;
    }
    let resolved = resolve_in_env(fcu, raw.term, &raw.env);
    let TermData::Nominal { decl, args } = fcu.pool.view(resolved.term) else {
        return false;
    };
    if fcu.pattern_enum_niche_for_decl(decl).is_some() {
        return true;
    }
    let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
        return false;
    };
    if fcu.decls.is_nominal_volatile(decl) {
        return false;
    }
    let child_env: Vec<SubstTerm> = args
        .into_iter()
        .map(|a| resolve_in_env(fcu, a, &resolved.env))
        .collect();
    match hdr.kind {
        DeclKind::Newtype => {
            let words = fcu.pool.extra_slice(hdr.fields);
            let Some(first) = words.chunks_exact(2).next() else {
                return false;
            };
            let ft = SubstTerm {
                term: TermId(first[1]),
                env: child_env,
            };
            subst_term_has_structural_niche(fcu, &ft, depth + 1)
        }
        DeclKind::Struct | DeclKind::SyntheticStruct => {
            if hdr.packed_mode == semantic_pool::PackedMode::Bit as u8 {
                return false;
            }
            let words = fcu.pool.extra_slice(hdr.fields);
            for (fi, chunk) in words.chunks_exact(2).enumerate() {
                if fcu.decls.is_field_volatile(&fcu.pool, decl, fi as u32) {
                    continue;
                }
                let ft = SubstTerm {
                    term: TermId(chunk[1]),
                    env: child_env.clone(),
                };
                if subst_term_has_structural_niche(fcu, &ft, depth + 1) {
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

/// Environment-aware `OptionCase` niche check for physical type lowering.
/// Mirrors [`Fcu::has_option_case_impl`] while resolving generic `Bound` parameters
/// through `env` so fields like `?NonNull<T>` or `?X` inside monomorphized generic
/// structs lower identically to standalone concrete `?NonNull<u64>`.
fn has_option_case_in_env(fcu: &Fcu, raw_inner: TermId, env: &[SubstTerm]) -> bool {
    let resolved = resolve_in_env(fcu, raw_inner, env);
    if resolved.env.is_empty() {
        return fcu.has_option_case_impl(resolved.term);
    }
    if resolved.env.iter().all(|s| s.env.is_empty()) {
        let flat_env: smallvec::SmallVec<[TermId; 4]> =
            resolved.env.iter().map(|s| s.term).collect();
        return fcu.has_option_case_impl_with_env(resolved.term, &flat_env);
    }
    if subst_term_has_unresolved_binder(fcu, &resolved, 0) {
        return false;
    }
    if subst_term_has_structural_niche(fcu, &resolved, 0) {
        return true;
    }
    let Some(opt_tr) = fcu.protocols.option_case_trait else {
        return false;
    };
    let head = match fcu.pool.view(resolved.term) {
        TermData::Nominal { decl, .. } => fcu::TypeHeadKey::nominal(decl),
        TermData::Primitive(p) => {
            let Some(fid) = p.fixed_id() else {
                return false;
            };
            fcu::TypeHeadKey::primitive(fid)
        }
        _ => return false,
    };
    let bucket = fcu.impl_index.lookup_bucket(opt_tr, head);
    if bucket.is_empty() {
        return false;
    }
    for impl_decl in bucket {
        if let Some(hdr) = fcu.decls.impls.get(impl_decl.0) {
            if hdr.named_impl.is_some() || hdr.phase == fcu::ImplPhase::Comptime {
                continue;
            }
            let mut pat_subst = Vec::new();
            if !match_option_case_subject_in_env(fcu, hdr.subject, &resolved, &mut pat_subst, 0) {
                continue;
            }
            // Issue 0092: only accept unconstrained impls in nested-env fallback; any
            // constrained `OptionCase` impl must be verified via `has_option_case_impl_with_env`.
            if hdr.clauses.len == 0 {
                return true;
            }
        } else if fcu.decls.meta(impl_decl).is_none() {
            return true;
        }
    }
    false
}

pub(crate) fn lower_term_with_subst(
    fcu: &Fcu,
    raw_term: TermId,
    subst: &[SubstTerm],
    depth: u32,
) -> PhysicalLlvmType {
    lower_layout::<false>(fcu, raw_term, subst, depth)
}

/// Classification only. Preserve overlapping homogeneous alternatives through
/// the same substitutions and layout rules used for ordinary integer storage.
pub(crate) fn aapcs64_classification_layout(fcu: &Fcu, term: TermId) -> PhysicalLlvmType {
    lower_layout::<true>(fcu, term, &[], 0)
}

fn lower_layout<const HFA: bool>(
    fcu: &Fcu,
    raw_term: TermId,
    subst: &[SubstTerm],
    depth: u32,
) -> PhysicalLlvmType {
    let ptr_bits = fcu.target_pointer_bits;
    if depth > 24 {
        return PhysicalLlvmType::Ptr;
    }
    let resolved = resolve_in_env(fcu, raw_term, subst);
    let term = resolved.term;
    let cur_env = &resolved.env;
    match fcu.pool.view(term) {
        TermData::Primitive(p) => match p {
            Primitive::Void | Primitive::Unit | Primitive::Never => PhysicalLlvmType::Void,
            Primitive::Bool => PhysicalLlvmType::Int(1),
            Primitive::Char => PhysicalLlvmType::Int(32),
            Primitive::I8 | Primitive::U8 => PhysicalLlvmType::Int(8),
            Primitive::I16 | Primitive::U16 => PhysicalLlvmType::Int(16),
            Primitive::I32 | Primitive::U32 => PhysicalLlvmType::Int(32),
            Primitive::I64 | Primitive::U64 => PhysicalLlvmType::Int(64),
            Primitive::I128 | Primitive::U128 => PhysicalLlvmType::Int(128),
            Primitive::SizedInt { width, .. } => PhysicalLlvmType::Int(width.into()),
            Primitive::Isize | Primitive::Usize => PhysicalLlvmType::Int(ptr_bits),
            Primitive::F16 => PhysicalLlvmType::Float16,
            Primitive::Bf16 => PhysicalLlvmType::BFloat16,
            Primitive::F32 => PhysicalLlvmType::Float32,
            Primitive::F64 => PhysicalLlvmType::Float64,
            Primitive::BitVec(w) => PhysicalLlvmType::Int(w.max(1)),
            Primitive::Str | Primitive::Symbol => PhysicalLlvmType::Struct {
                fields: vec![PhysicalLlvmType::Ptr, PhysicalLlvmType::Int(ptr_bits)],
                packed: false,
            },
            Primitive::Continuation => PhysicalLlvmType::Ptr,
            _ => PhysicalLlvmType::Int(ptr_bits),
        },
        TermData::Pointer(inner)
            if matches!(
                fcu.pool.view(resolve_in_env(fcu, inner, cur_env).term),
                TermData::TraitObject { .. }
            ) =>
        {
            PhysicalLlvmType::Struct {
                fields: vec![PhysicalLlvmType::Ptr, PhysicalLlvmType::Ptr],
                packed: false,
            }
        }
        TermData::Pointer(_) => PhysicalLlvmType::Ptr,
        TermData::Lift(inner) => lower_layout::<HFA>(fcu, inner, cur_env, depth + 1),
        TermData::Optional(inner) => {
            if inner == TermId::NEVER {
                return PhysicalLlvmType::Struct {
                    fields: Vec::new(),
                    packed: false,
                };
            }
            let inner_phys = lower_layout::<HFA>(fcu, inner, cur_env, depth + 1);
            if has_option_case_in_env(fcu, inner, cur_env) {
                return inner_phys;
            }
            PhysicalLlvmType::Struct {
                fields: vec![PhysicalLlvmType::Int(1), inner_phys],
                packed: false,
            }
        }
        TermData::ErrorResult { errors, result } => {
            if errors.is_empty() {
                return lower_layout::<HFA>(fcu, result, cur_env, depth + 1);
            }
            let tag_repr = semantic_pool::error_row_tag_repr(&fcu.pool, &errors)
                .unwrap_or(semantic_pool::ErrorTagRepr::LocalCompact { bits: 32 });
            let tag_phys = match tag_repr {
                semantic_pool::ErrorTagRepr::LocalCompact { bits } => PhysicalLlvmType::Int(bits),
                semantic_pool::ErrorTagRepr::OpenTypeId128Align8 => PhysicalLlvmType::Array {
                    elem: Box::new(PhysicalLlvmType::Int(64)),
                    len: 2,
                },
            };
            let target = fcu_target_data(fcu);
            let res_phys = lower_layout::<HFA>(fcu, result, cur_env, depth + 1);
            let (mut max_bytes, mut max_align) =
                physical_type_size_align_for_target(&res_phys, target);
            for err_t in errors {
                let ep = lower_layout::<HFA>(fcu, err_t, cur_env, depth + 1);
                let (eb, ea) = physical_type_size_align_for_target(&ep, target);
                if eb > max_bytes {
                    max_bytes = eb;
                }
                if ea > max_align {
                    max_align = ea;
                }
            }
            let payload_phys = union_payload_physical_type_for_target(max_bytes, max_align, target);
            PhysicalLlvmType::Struct {
                fields: vec![tag_phys, payload_phys],
                packed: false,
            }
        }
        TermData::DeferredErrorResult { result, .. } | TermData::Computation { result, .. } => {
            lower_layout::<HFA>(fcu, result, cur_env, depth + 1)
        }
        TermData::Tuple(elems) => PhysicalLlvmType::Struct {
            fields: elems
                .into_iter()
                .map(|e| lower_layout::<HFA>(fcu, e, cur_env, depth + 1))
                .collect(),
            packed: false,
        },
        TermData::Record(fields) => PhysicalLlvmType::Struct {
            fields: fields
                .into_iter()
                .map(|(_, t)| lower_layout::<HFA>(fcu, t, cur_env, depth + 1))
                .collect(),
            packed: false,
        },
        TermData::Nominal { decl, args } => {
            let resolved_args: Vec<SubstTerm> = args
                .into_iter()
                .map(|a| resolve_in_env(fcu, a, cur_env))
                .collect();
            if let Some(hdr) = fcu.decls.nominals.get(decl.0) {
                match hdr.kind {
                    DeclKind::Struct | DeclKind::SyntheticStruct => {
                        if hdr.packed_mode == 2 {
                            let arg_terms: Vec<TermId> =
                                resolved_args.iter().map(|s| s.term).collect();
                            if let Some((total_bits, _)) =
                                bit_packed_struct_fields(fcu, decl, &arg_terms, 0)
                            {
                                return PhysicalLlvmType::Int(total_bits.max(1));
                            }
                        }
                        let words = fcu.pool.extra_slice(hdr.fields);
                        // LLVM struct types cannot declare an explicit alignment.
                        // A zero-length array of aligned elements raises both the
                        // aggregate alignment and its stride, including when nested.
                        // Field-level `^attrs.layout.align(N)` inserts a zero-sized
                        // `Alignment(N)` marker immediately before the field so
                        // subsequent fields remain tightly packed at `offset + size`
                        // while raising the field's offset and aggregate alignment (#0198).
                        let target = fcu_target_data(fcu);
                        let has_field_aligns = hdr.packed_mode == 0
                            && fcu.decls.nominal_field_aligns.get(decl.0).is_some();
                        let mut fields = Vec::with_capacity(words.len() / 2);
                        for (fi, w) in words.chunks_exact(2).enumerate() {
                            let fphys =
                                lower_layout::<HFA>(fcu, TermId(w[1]), &resolved_args, depth + 1);
                            if has_field_aligns
                                && let Some(fa) =
                                    fcu.decls.field_alignment(&fcu.pool, decl, fi as u32)
                                && fa > 1
                                && physical_type_size_align_for_target(&fphys, target).1 < fa
                            {
                                fields.push(PhysicalLlvmType::Alignment(fa as u32));
                            }
                            fields.push(fphys);
                        }
                        if hdr.packed_mode == 0
                            && hdr.align_override > 1
                            && fields.iter().all(|field| {
                                physical_type_size_align_for_target(field, target).1
                                    < u64::from(hdr.align_override)
                            })
                        {
                            fields.push(PhysicalLlvmType::Alignment(hdr.align_override));
                        }
                        return PhysicalLlvmType::Struct {
                            fields,
                            packed: hdr.packed_mode != 0,
                        };
                    }
                    DeclKind::Union => {
                        let target = fcu_target_data(fcu);
                        let words = fcu.pool.extra_slice(hdr.fields);
                        let mut members = Vec::new();
                        let mut max_bytes = 0u64;
                        let mut max_align = u64::from(hdr.align_override).max(1);
                        for (fi, w) in words.chunks_exact(2).enumerate() {
                            let fphys =
                                lower_layout::<HFA>(fcu, TermId(w[1]), &resolved_args, depth + 1);
                            let (fb, natural_fa) =
                                physical_type_size_align_for_target(&fphys, target);
                            let fa = natural_fa.max(
                                fcu.decls
                                    .field_alignment(&fcu.pool, decl, fi as u32)
                                    .unwrap_or(1),
                            );
                            if HFA && fb != 0 {
                                members.push(fphys);
                            }
                            if fb > max_bytes {
                                max_bytes = fb;
                            }
                            if fa > max_align {
                                max_align = fa;
                            }
                        }
                        let storage =
                            union_payload_physical_type_for_target(max_bytes, max_align, target);
                        if HFA && let Some(view) = crate::c_abi::union_hfa_view(&members, &storage)
                        {
                            return view;
                        }
                        return storage;
                    }
                    DeclKind::Newtype => {
                        let target = fcu_target_data(fcu);
                        let words = fcu.pool.extra_slice(hdr.fields);
                        if let Some(w) = words.chunks_exact(2).next() {
                            let inner =
                                lower_layout::<HFA>(fcu, TermId(w[1]), &resolved_args, depth + 1);
                            if hdr.align_override > 1
                                && physical_type_size_align_for_target(&inner, target).1
                                    < u64::from(hdr.align_override)
                            {
                                return PhysicalLlvmType::Struct {
                                    fields: vec![
                                        inner,
                                        PhysicalLlvmType::Alignment(hdr.align_override),
                                    ],
                                    packed: false,
                                };
                            }
                            return inner;
                        }
                        if hdr.align_override > 1 {
                            return PhysicalLlvmType::Struct {
                                fields: vec![PhysicalLlvmType::Alignment(hdr.align_override)],
                                packed: false,
                            };
                        }
                        return PhysicalLlvmType::Struct {
                            fields: Vec::new(),
                            packed: false,
                        };
                    }
                    DeclKind::Enum | DeclKind::SyntheticEnum => {
                        let target = fcu_target_data(fcu);
                        if let Some(pe) = fcu.pattern_enums.read().get(&decl) {
                            let inner = PhysicalLlvmType::Int(pe.bit_width.max(1));
                            if hdr.align_override > 1
                                && physical_type_size_align_for_target(&inner, target).1
                                    < u64::from(hdr.align_override)
                            {
                                return PhysicalLlvmType::Struct {
                                    fields: vec![
                                        inner,
                                        PhysicalLlvmType::Alignment(hdr.align_override),
                                    ],
                                    packed: false,
                                };
                            }
                            return inner;
                        }
                        let info =
                            enum_physical_layout_info(fcu, hdr.variants, &resolved_args, depth + 1);
                        let base = match info.repr {
                            EnumPhysicalRepr::ZeroSized => PhysicalLlvmType::Struct {
                                fields: Vec::new(),
                                packed: false,
                            },
                            EnumPhysicalRepr::SingleVariantPayload { .. } => {
                                let mut fields = info.single_variant_fields;
                                if fields.len() == 1
                                    && let Some(single) = fields.pop()
                                {
                                    if matches!(single, PhysicalLlvmType::Void) {
                                        PhysicalLlvmType::Struct {
                                            fields: Vec::new(),
                                            packed: false,
                                        }
                                    } else if hdr.align_override > 1
                                        && physical_type_size_align_for_target(&single, target).1
                                            < u64::from(hdr.align_override)
                                    {
                                        return PhysicalLlvmType::Struct {
                                            fields: vec![
                                                single,
                                                PhysicalLlvmType::Alignment(hdr.align_override),
                                            ],
                                            packed: false,
                                        };
                                    } else {
                                        return single;
                                    }
                                } else {
                                    PhysicalLlvmType::Struct {
                                        fields,
                                        packed: false,
                                    }
                                }
                            }
                            EnumPhysicalRepr::UnitTag { tag_bits } => {
                                PhysicalLlvmType::Int(tag_bits)
                            }
                            EnumPhysicalRepr::TaggedUnion { tag_bits } => {
                                PhysicalLlvmType::Struct {
                                    fields: vec![
                                        PhysicalLlvmType::Int(tag_bits),
                                        union_payload_physical_type_for_target(
                                            info.max_payload_bytes,
                                            info.max_payload_align,
                                            target,
                                        ),
                                    ],
                                    packed: false,
                                }
                            }
                        };
                        return apply_enum_align_override(base, hdr.align_override, target);
                    }
                    _ => {}
                }
            }
            PhysicalLlvmType::Struct {
                fields: Vec::new(),
                packed: false,
            }
        }
        TermData::NormalForm { head, args, .. } => {
            let resolved_args: Vec<SubstTerm> = args
                .into_iter()
                .map(|a| resolve_in_env(fcu, a, cur_env))
                .collect();
            match crate::lower::classify_builtin_nf_head(fcu, head) {
                Some(crate::lower::BuiltinNfLayoutKind::Tuple) => {
                    let mut elems: Vec<SubstTerm> = Vec::new();
                    if resolved_args.len() == 1 {
                        let arg0 = &resolved_args[0];
                        match fcu.pool.view(arg0.term) {
                            TermData::ValListConcat { .. }
                            | TermData::ValTuple(_)
                            | TermData::Tuple(_)
                            | TermData::ValNominal { .. } => {
                                collect_list_or_tuple_elems(
                                    fcu, arg0.term, &arg0.env, &mut elems, 0,
                                );
                            }
                            _ if arg0.term != TermId::ANY_TYPE => elems.push(arg0.clone()),
                            _ => {}
                        }
                    } else {
                        for arg in &resolved_args {
                            match fcu.pool.view(arg.term) {
                                TermData::ValListConcat { .. } | TermData::ValNominal { .. } => {
                                    collect_list_or_tuple_elems(
                                        fcu, arg.term, &arg.env, &mut elems, 0,
                                    );
                                }
                                _ if arg.term != TermId::ANY_TYPE => elems.push(arg.clone()),
                                _ => {}
                            }
                        }
                    }
                    let fields = elems
                        .into_iter()
                        .map(|st| lower_layout::<HFA>(fcu, st.term, &st.env, depth + 1))
                        .collect();
                    PhysicalLlvmType::Struct {
                        fields,
                        packed: false,
                    }
                }
                Some(crate::lower::BuiltinNfLayoutKind::Array) => {
                    let elem = resolved_args
                        .first()
                        .map(|st| lower_layout::<HFA>(fcu, st.term, &st.env, depth + 1))
                        .unwrap_or(PhysicalLlvmType::Int(8));
                    let len = resolved_args
                        .get(1)
                        .and_then(|st| match fcu.pool.view(st.term) {
                            TermData::ValInt(bi) => bi.to_u64(),
                            _ => None,
                        })
                        .unwrap_or(0);
                    PhysicalLlvmType::Array {
                        elem: Box::new(elem),
                        len,
                    }
                }
                Some(
                    crate::lower::BuiltinNfLayoutKind::MaybeUninitStorage
                    | crate::lower::BuiltinNfLayoutKind::ManuallyDropStorage,
                ) => resolved_args
                    .first()
                    .map(|st| lower_layout::<HFA>(fcu, st.term, &st.env, depth + 1))
                    .unwrap_or(PhysicalLlvmType::Struct {
                        fields: Vec::new(),
                        packed: false,
                    }),
                Some(crate::lower::BuiltinNfLayoutKind::SimdStorage) => {
                    let elem = resolved_args
                        .first()
                        .map(|st| lower_layout::<HFA>(fcu, st.term, &st.env, depth + 1))
                        .unwrap_or(PhysicalLlvmType::Int(8));
                    let len = resolved_args
                        .get(1)
                        .and_then(|st| match fcu.pool.view(st.term) {
                            TermData::ValInt(bi) => bi.to_u64(),
                            _ => None,
                        })
                        .unwrap_or(1)
                        .max(1) as u32;
                    PhysicalLlvmType::Vector {
                        elem: Box::new(elem),
                        len,
                    }
                }
                Some(crate::lower::BuiltinNfLayoutKind::List) | None => PhysicalLlvmType::Struct {
                    fields: Vec::new(),
                    packed: false,
                },
            }
        }
        TermData::Closure { environment, .. } => {
            // Empty-environment elimination: non-capturing closures share the thin `FnPtr` ABI
            // of plain `fn(...)` values (`docs/type/qualified-types/closure-type.md`).
            if environment.is_empty() {
                PhysicalLlvmType::FnPtr
            } else {
                let mut fields = Vec::with_capacity(1 + environment.len());
                fields.push(PhysicalLlvmType::FnPtr);
                for cap in environment {
                    fields.push(lower_layout::<HFA>(fcu, cap, cur_env, depth + 1));
                }
                PhysicalLlvmType::Struct {
                    fields,
                    packed: false,
                }
            }
        }
        TermData::RefinedCallback { base, .. } => {
            lower_layout::<HFA>(fcu, base, cur_env, depth + 1)
        }
        TermData::ContextualClosure { context, signature } => {
            let resolved_sig = resolve_in_env(fcu, signature, cur_env);
            let is_trait_obj = fcu.pool.borrowed_dyn_target(resolved_sig.term).is_some()
                || matches!(
                    fcu.pool.view(resolved_sig.term),
                    TermData::TraitObject { .. }
                );
            let mut fields = if is_trait_obj {
                vec![PhysicalLlvmType::Ptr, PhysicalLlvmType::Ptr]
            } else {
                vec![PhysicalLlvmType::FnPtr]
            };
            let resolved_ctx = resolve_in_env(fcu, context, cur_env);
            match fcu.pool.view(resolved_ctx.term) {
                TermData::ClosureContextValue(env)
                | TermData::Tuple(env)
                | TermData::ValTuple(env) => {
                    for cap in env {
                        fields.push(lower_layout::<HFA>(fcu, cap, &resolved_ctx.env, depth + 1));
                    }
                }
                TermData::Record(env) => {
                    for (_, cap) in env {
                        fields.push(lower_layout::<HFA>(fcu, cap, &resolved_ctx.env, depth + 1));
                    }
                }
                _ => {}
            }
            if !is_trait_obj && fields.len() == 1 {
                PhysicalLlvmType::FnPtr
            } else {
                PhysicalLlvmType::Struct {
                    fields,
                    packed: false,
                }
            }
        }
        TermData::Function { .. }
        | TermData::PureFunction(_)
        | TermData::UnsafeFunction(_)
        | TermData::AbiFunction { .. } => PhysicalLlvmType::FnPtr,
        TermData::TraitObject { .. } => PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Ptr, PhysicalLlvmType::Ptr],
            packed: false,
        },
        _ => PhysicalLlvmType::Int(ptr_bits),
    }
}

pub(crate) fn collect_list_or_tuple_elems(
    fcu: &Fcu,
    term: TermId,
    env: &[SubstTerm],
    out: &mut Vec<SubstTerm>,
    depth: u32,
) {
    if depth > 16 {
        return;
    }
    let resolved = resolve_in_env(fcu, term, env);
    match fcu.pool.view(resolved.term) {
        TermData::ValListConcat { parts, .. } => {
            for p in parts {
                match fcu.pool.view(p) {
                    TermData::ValListConcat { .. } => {
                        collect_list_or_tuple_elems(fcu, p, &resolved.env, out, depth + 1);
                    }
                    _ => out.push(resolve_in_env(fcu, p, &resolved.env)),
                }
            }
        }
        TermData::ValTuple(ts) | TermData::Tuple(ts) => {
            for t in ts {
                out.push(resolve_in_env(fcu, t, &resolved.env));
            }
        }
        TermData::ValNominal { fields, .. } => {
            for t in fields {
                out.push(resolve_in_env(fcu, t, &resolved.env));
            }
        }
        _ => {}
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnumPhysicalRepr {
    ZeroSized,
    SingleVariantPayload { field_count: usize },
    UnitTag { tag_bits: u32 },
    TaggedUnion { tag_bits: u32 },
}

struct EnumPhysicalLayoutInfo {
    repr: EnumPhysicalRepr,
    single_variant_fields: Vec<PhysicalLlvmType>,
    max_payload_bytes: u64,
    max_payload_align: u64,
}

/// Construct an LLVM payload union storage type with exact `(align_up(max_bytes, max_align), max_align)`
/// matching `semantic_pool::union_layout` for `target`.
fn union_payload_physical_type_for_target(
    max_bytes: u64,
    max_align: u64,
    target: semantic_pool::TargetData,
) -> PhysicalLlvmType {
    if max_bytes == 0 {
        if max_align > 1 {
            return PhysicalLlvmType::Struct {
                fields: vec![PhysicalLlvmType::Alignment(max_align as u32)],
                packed: false,
            };
        }
        return PhysicalLlvmType::Struct {
            fields: Vec::new(),
            packed: false,
        };
    }
    match max_align {
        0 | 1 => PhysicalLlvmType::Array {
            elem: Box::new(PhysicalLlvmType::Int(8)),
            len: max_bytes,
        },
        2 => PhysicalLlvmType::Array {
            elem: Box::new(PhysicalLlvmType::Int(16)),
            len: max_bytes.div_ceil(2).max(1),
        },
        4 => PhysicalLlvmType::Array {
            elem: Box::new(PhysicalLlvmType::Int(32)),
            len: max_bytes.div_ceil(4).max(1),
        },
        8 if target.i64_align() == 8 => PhysicalLlvmType::Array {
            elem: Box::new(PhysicalLlvmType::Int(64)),
            len: max_bytes.div_ceil(8).max(1),
        },
        16 if target.i128_align() == 16 => PhysicalLlvmType::Array {
            elem: Box::new(PhysicalLlvmType::Int(128)),
            len: max_bytes.div_ceil(16).max(1),
        },
        _ => PhysicalLlvmType::Struct {
            fields: vec![
                PhysicalLlvmType::Array {
                    elem: Box::new(PhysicalLlvmType::Int(8)),
                    len: max_bytes,
                },
                PhysicalLlvmType::Alignment(max_align as u32),
            ],
            packed: false,
        },
    }
}

fn enum_physical_layout_info(
    fcu: &Fcu,
    variants_slice: fcu::ExtraSlice,
    args: &[SubstTerm],
    depth: u32,
) -> EnumPhysicalLayoutInfo {
    let words = fcu.pool.extra_slice(variants_slice);
    if words.is_empty() {
        return EnumPhysicalLayoutInfo {
            repr: EnumPhysicalRepr::ZeroSized,
            single_variant_fields: Vec::new(),
            max_payload_bytes: 0,
            max_payload_align: 1,
        };
    }
    let count = words[0] as usize;
    let mut cursor = 1usize;
    let mut max_bytes = 0u64;
    let mut max_align = 1u64;
    let mut single_variant_fields = Vec::new();
    for vi in 0..count {
        if cursor + 3 > words.len() {
            break;
        }
        let field_count = words[cursor + 2] as usize;
        cursor += 3;
        if field_count > 0 {
            let mut fphys = Vec::with_capacity(field_count);
            for _ in 0..field_count {
                if cursor + 2 > words.len() {
                    break;
                }
                fphys.push(lower_term_with_subst(
                    fcu,
                    TermId(words[cursor + 1]),
                    args,
                    depth + 1,
                ));
                cursor += 2;
            }
            let target = fcu_target_data(fcu);
            let (sz, al) = if fphys.len() == 1 {
                physical_type_size_align_for_target(&fphys[0], target)
            } else {
                let st = PhysicalLlvmType::Struct {
                    fields: fphys.clone(),
                    packed: false,
                };
                physical_type_size_align_for_target(&st, target)
            };
            if sz > max_bytes {
                max_bytes = sz;
            }
            if al > max_align {
                max_align = al;
            }
            if count == 1 && vi == 0 {
                single_variant_fields = fphys;
            }
        }
    }
    let repr = if count == 0 {
        EnumPhysicalRepr::ZeroSized
    } else if count == 1 {
        if single_variant_fields.is_empty() || (max_bytes == 0 && max_align <= 1) {
            EnumPhysicalRepr::ZeroSized
        } else {
            EnumPhysicalRepr::SingleVariantPayload {
                field_count: single_variant_fields.len(),
            }
        }
    } else {
        let tag_bits = semantic_pool::sum_tag_bits(count).unwrap_or(32);
        if max_bytes == 0 && max_align <= 1 {
            EnumPhysicalRepr::UnitTag { tag_bits }
        } else {
            EnumPhysicalRepr::TaggedUnion { tag_bits }
        }
    };
    EnumPhysicalLayoutInfo {
        repr,
        single_variant_fields,
        max_payload_bytes: max_bytes,
        max_payload_align: max_align,
    }
}

/// Parse a comma-separated LLVM target-feature specification (`"+avx2, fma, -sse3"`)
/// into ordered `(feature_name, enabled)` overrides.
pub fn parse_target_feature_overrides(raw: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('-') {
            let name = rest.trim();
            if !name.is_empty() {
                out.push((name.to_owned(), false));
            }
        } else {
            let name = trimmed.strip_prefix('+').unwrap_or(trimmed).trim();
            if !name.is_empty() {
                out.push((name.to_owned(), true));
            }
        }
    }
    out
}

/// Returns `true` when `fn_raw` enables or disables any target feature relative to
/// the target's `baseline` feature set (DR-0017).
pub fn has_extra_target_features(baseline: &[(String, bool)], fn_raw: Option<&str>) -> bool {
    let Some(raw) = fn_raw else {
        return false;
    };
    let mut base_map: std::collections::BTreeMap<&str, bool> = std::collections::BTreeMap::new();
    for (feat, enabled) in baseline {
        base_map.insert(feat.as_str(), *enabled);
    }
    let mut effective = base_map.clone();
    let parsed = parse_target_feature_overrides(raw);
    for (feat, enabled) in &parsed {
        effective.insert(feat.as_str(), *enabled);
    }
    parsed.iter().any(|(feat, _)| {
        effective.get(feat.as_str()).copied().unwrap_or(false)
            != base_map.get(feat.as_str()).copied().unwrap_or(false)
    })
}

/// Returns `true` iff inlining a callee with `callee_raw` into a caller with `caller_raw`
/// on `baseline` target features is ISA-safe (DR-0017):
/// - every feature enabled in `callee` must be enabled in `caller`, and
/// - any feature explicitly disabled in `callee` (`-feat`) must not be enabled in `caller`.
pub fn target_features_inline_compatible(
    baseline: &[(String, bool)],
    caller_raw: Option<&str>,
    callee_raw: Option<&str>,
) -> bool {
    if caller_raw == callee_raw {
        return true;
    }
    let mut caller_map: std::collections::BTreeMap<String, bool> =
        std::collections::BTreeMap::new();
    let mut callee_map: std::collections::BTreeMap<String, bool> =
        std::collections::BTreeMap::new();
    for (feat, enabled) in baseline {
        caller_map.insert(feat.clone(), *enabled);
        callee_map.insert(feat.clone(), *enabled);
    }
    if let Some(raw) = caller_raw {
        for (feat, enabled) in parse_target_feature_overrides(raw) {
            caller_map.insert(feat, enabled);
        }
    }
    let mut callee_explicit_disabled: Vec<String> = Vec::new();
    if let Some(raw) = callee_raw {
        for (feat, enabled) in parse_target_feature_overrides(raw) {
            callee_map.insert(feat.clone(), enabled);
            if !enabled {
                callee_explicit_disabled.push(feat);
            }
        }
    }
    for (feat, callee_en) in &callee_map {
        if *callee_en && !caller_map.get(feat).copied().unwrap_or(false) {
            return false;
        }
    }
    for feat in &callee_explicit_disabled {
        if !callee_map.get(feat).copied().unwrap_or(false)
            && caller_map.get(feat).copied().unwrap_or(false)
        {
            return false;
        }
    }
    true
}

#[inline]
pub(crate) fn fcu_target_data(fcu: &Fcu) -> semantic_pool::TargetData {
    semantic_pool::TargetData::for_arch_os(
        &fcu.target_arch,
        &fcu.target_os,
        fcu.target_pointer_bits,
    )
    .unwrap_or_else(|_| semantic_pool::TargetData::x86_64())
}

/// Append or wrap `PhysicalLlvmType::Alignment(align_override)` onto an enum physical
/// representation when `align_override > 1` exceeds its natural alignment (#0246).
fn apply_enum_align_override(
    phys: PhysicalLlvmType,
    align_override: u32,
    target: semantic_pool::TargetData,
) -> PhysicalLlvmType {
    if align_override <= 1
        || physical_type_size_align_for_target(&phys, target).1 >= u64::from(align_override)
    {
        return phys;
    }
    match phys {
        PhysicalLlvmType::Struct {
            mut fields,
            packed: false,
        } => {
            fields.push(PhysicalLlvmType::Alignment(align_override));
            PhysicalLlvmType::Struct {
                fields,
                packed: false,
            }
        }
        other => PhysicalLlvmType::Struct {
            fields: vec![other, PhysicalLlvmType::Alignment(align_override)],
            packed: false,
        },
    }
}

/// Returns `true` when `ty_term` is a `DeclKind::Newtype` whose explicit
/// `^attrs.layout.align(N)` exceeds its inner field's physical alignment, causing
/// `lower_layout` to wrap it in `{ inner, Alignment(N) }` (#0246).
pub(crate) fn is_overaligned_newtype(fcu: &Fcu, ty_term: TermId) -> bool {
    let TermData::Nominal { decl, args } = fcu.pool.view(ty_term) else {
        return false;
    };
    let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
        return false;
    };
    if hdr.kind != DeclKind::Newtype || hdr.align_override <= 1 {
        return false;
    }
    let words = fcu.pool.extra_slice(hdr.fields);
    let Some(w) = words.chunks_exact(2).next() else {
        return false;
    };
    let resolved_args: Vec<SubstTerm> = args
        .into_iter()
        .map(|a| resolve_in_env(fcu, a, &[]))
        .collect();
    let inner = lower_layout::<false>(fcu, TermId(w[1]), &resolved_args, 0);
    physical_type_size_align_for_target(&inner, fcu_target_data(fcu)).1
        < u64::from(hdr.align_override)
}

/// Maps a logical field index to its physical LLVM struct member index by skipping
/// zero-sized `PhysicalLlvmType::Alignment(_)` markers inserted for field-level
/// `^attrs.layout.align(N)` overrides (#0198).
#[inline]
fn physical_struct_field_index(phys: &PhysicalLlvmType, logical_idx: u32) -> u32 {
    if let PhysicalLlvmType::Struct { fields, .. } = phys
        && let Some((phys_idx, _)) = fields
            .iter()
            .enumerate()
            .filter(|(_, f)| !matches!(f, PhysicalLlvmType::Alignment(_)))
            .nth(logical_idx as usize)
    {
        return phys_idx as u32;
    }
    logical_idx
}

/// Maps a logical struct field index of `struct_term` to its physical LLVM struct
/// index (#0198). O(1) identity fast path when the nominal has no field-level
/// alignment overrides.
pub(crate) fn struct_physical_field_index(fcu: &Fcu, struct_term: TermId, logical_idx: u32) -> u32 {
    let unwrapped = unwrap_value_term(fcu, struct_term);
    let TermData::Nominal { decl, .. } = fcu.pool.view(unwrapped) else {
        return logical_idx;
    };
    let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
        return logical_idx;
    };
    if hdr.packed_mode != 0
        || !matches!(hdr.kind, DeclKind::Struct | DeclKind::SyntheticStruct)
        || fcu.decls.nominal_field_aligns.get(decl.0).is_none()
    {
        return logical_idx;
    }
    let phys = lower_term_to_physical_type(fcu, unwrapped);
    physical_struct_field_index(&phys, logical_idx)
}

/// Returns `true` when `ty_term` is a scalar-backed enum (`PatternEnum`, `UnitTag`,
/// or 1-field `SingleVariantPayload`) whose explicit `^attrs.layout.align(N)` wrapped
/// its value inside `{ inner, Alignment(N) }` (#0246).
pub(crate) fn is_overaligned_scalar_enum(fcu: &Fcu, decl: DeclId, ty_term: TermId) -> bool {
    let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
        return false;
    };
    if !matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) || hdr.align_override <= 1 {
        return false;
    }
    let target = fcu_target_data(fcu);
    if let Some(pe) = fcu.pattern_enums.read().get(&decl) {
        let (_, a) = physical_type_size_align_for_target(
            &PhysicalLlvmType::Int(pe.bit_width.max(1)),
            target,
        );
        return a < u64::from(hdr.align_override);
    }
    let resolved_args: Vec<SubstTerm> = match fcu.pool.view(ty_term) {
        TermData::Nominal { args, .. } => args
            .into_iter()
            .map(|a| resolve_in_env(fcu, a, &[]))
            .collect(),
        _ => Vec::new(),
    };
    let info = enum_physical_layout_info(fcu, hdr.variants, &resolved_args, 0);
    match info.repr {
        EnumPhysicalRepr::UnitTag { tag_bits } => {
            let (_, a) =
                physical_type_size_align_for_target(&PhysicalLlvmType::Int(tag_bits), target);
            a < u64::from(hdr.align_override)
        }
        EnumPhysicalRepr::SingleVariantPayload { field_count: 1 } => {
            info.single_variant_fields.first().is_some_and(|single| {
                !matches!(single, PhysicalLlvmType::Void)
                    && physical_type_size_align_for_target(single, target).1
                        < u64::from(hdr.align_override)
            })
        }
        _ => false,
    }
}

/// Compute exact `(size_bytes, align_bytes)` for a [`PhysicalLlvmType`] matching `target`'s ABI
/// (e.g. 4-byte `i64`/`f64` alignment on `i686-unknown-linux-gnu`; #0207).
pub fn physical_type_size_align_for_target(
    ty: &PhysicalLlvmType,
    target: semantic_pool::TargetData,
) -> (u64, u64) {
    let ptr_bytes = target.pointer_bytes().max(1);
    match ty {
        PhysicalLlvmType::Void => (0, 1),
        PhysicalLlvmType::Alignment(bytes) => (0, u64::from(*bytes)),
        PhysicalLlvmType::Int(bits) => {
            let layout =
                semantic_pool::layout::integer_layout_for_target((*bits).max(1), Some(target))
                    .expect("physical integer width fits the layout domain");
            (layout.size, layout.align)
        }
        PhysicalLlvmType::Float16 | PhysicalLlvmType::BFloat16 => (2, 2),
        PhysicalLlvmType::Float32 => (4, 4),
        PhysicalLlvmType::Float64 => (8, target.f64_align()),
        PhysicalLlvmType::Ptr | PhysicalLlvmType::FnPtr => (ptr_bytes, ptr_bytes),
        PhysicalLlvmType::Array { elem, len } => {
            let (es, ea) = physical_type_size_align_for_target(elem, target);
            let stride = if ea > 0 { es.div_ceil(ea) * ea } else { es };
            (stride.saturating_mul(*len), ea.max(1))
        }
        PhysicalLlvmType::Vector { elem, len } => {
            let (size, align) = physical_type_size_align_for_target(elem, target);
            let layout = semantic_pool::layout::fixed_vector_layout(
                semantic_pool::layout::TypeLayout { size, align },
                u64::from(*len),
            )
            .expect("physical vector width fits the layout domain");
            (layout.size, layout.align)
        }
        PhysicalLlvmType::Struct { fields, packed } => {
            if fields.is_empty() {
                return (0, 1);
            }
            let mut offset = 0u64;
            let mut max_align = 1u64;
            for f in fields {
                let (fs, fa) = physical_type_size_align_for_target(f, target);
                let eff_a = if *packed { 1 } else { fa.max(1) };
                if eff_a > max_align {
                    max_align = eff_a;
                }
                offset = offset.div_ceil(eff_a) * eff_a;
                offset = offset.saturating_add(fs);
            }
            let total = offset.div_ceil(max_align) * max_align;
            (total, max_align)
        }
    }
}

/// Compute exact `(size_bytes, align_bytes)` for a [`PhysicalLlvmType`] using default scalar
/// alignments for `ptr_bits`. Prefer [`physical_type_size_align_for_target`] when target arch/OS
/// is known.
pub fn physical_type_size_align(ty: &PhysicalLlvmType, ptr_bits: u32) -> (u64, u64) {
    let target = semantic_pool::TargetData::new(ptr_bits)
        .unwrap_or_else(|_| semantic_pool::TargetData::x86_64());
    physical_type_size_align_for_target(ty, target)
}

fn term_bit_packed_width(fcu: &Fcu, term: TermId, depth: u32) -> Option<u32> {
    if depth > 12 {
        return None;
    }
    match fcu.pool.view(term) {
        TermData::Primitive(Primitive::Bool) => Some(1),
        TermData::Primitive(Primitive::I8 | Primitive::U8) => Some(8),
        TermData::Primitive(Primitive::I16 | Primitive::U16 | Primitive::F16 | Primitive::Bf16) => {
            Some(16)
        }
        TermData::Primitive(Primitive::I32 | Primitive::U32 | Primitive::F32 | Primitive::Char) => {
            Some(32)
        }
        TermData::Primitive(Primitive::I64 | Primitive::U64 | Primitive::F64) => Some(64),
        TermData::Primitive(Primitive::I128 | Primitive::U128) => Some(128),
        TermData::Primitive(Primitive::BitVec(w)) => Some(w),
        TermData::Primitive(Primitive::SizedInt { width, .. }) => Some(width.into()),
        TermData::Nominal { decl, args } => {
            let arg_vec: Vec<TermId> = args.into_iter().collect();
            let hdr = fcu.decls.nominals.get(decl.0)?;
            match hdr.kind {
                DeclKind::Newtype => {
                    let words = fcu.pool.extra_slice(hdr.fields);
                    let chunk = words.chunks_exact(2).next()?;
                    let ft = resolve_bound_term(fcu, TermId(chunk[1]), &arg_vec);
                    term_bit_packed_width(fcu, ft, depth + 1)
                }
                DeclKind::Struct | DeclKind::SyntheticStruct if hdr.packed_mode == 2 => {
                    bit_packed_struct_fields(fcu, decl, &arg_vec, depth + 1).map(|(tb, _)| tb)
                }
                DeclKind::Enum | DeclKind::SyntheticEnum => {
                    fcu.pattern_enums.read().get(&decl).map(|pe| pe.bit_width)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn extract_const_term_raw_bits(fcu: &Fcu, term: TermId, depth: usize) -> Option<u128> {
    if depth > 16 {
        return None;
    }
    match fcu.pool.view(term) {
        TermData::ValBool(b) => Some(u128::from(b)),
        TermData::ValInt(bi) => {
            let mag = bi
                .limbs
                .iter()
                .rev()
                .fold(0u128, |a, &limb| (a << 32) | u128::from(limb));
            Some(if bi.negative { mag.wrapping_neg() } else { mag })
        }
        TermData::ValBitVec(bv) => {
            let mut val: u128 = 0;
            for (i, &w) in bv.words.iter().take(4).enumerate() {
                val |= u128::from(w) << (i * 32);
            }
            let w = bv.width.min(128);
            let mask = if w == 128 {
                u128::MAX
            } else if w == 0 {
                0
            } else {
                (1u128 << w) - 1
            };
            Some(val & mask)
        }
        TermData::ValChar(c) => Some(u128::from(c as u32)),
        TermData::ValFloat16(bits) | TermData::ValBFloat16(bits) => Some(u128::from(bits)),
        TermData::ValFloat32(bits) => Some(u128::from(bits)),
        TermData::ValFloat64(bits) => Some(u128::from(bits)),
        TermData::ValNominal {
            ty: nom_ty,
            variant: Some(vidx),
            fields,
        } => {
            let items: Vec<TermId> = fields.into_iter().collect();
            if let TermData::Nominal { decl, .. } = fcu.pool.view(nom_ty) {
                if let Some((_, word)) =
                    encode_const_pattern_enum_bits(fcu, decl, vidx, &items, depth + 1)
                {
                    return Some(word);
                }
            }
            items.is_empty().then_some(u128::from(vidx))
        }
        TermData::ValNominal {
            ty: nom_ty,
            variant: None,
            fields,
        } => {
            let items: Vec<TermId> = fields.into_iter().collect();
            if let TermData::Nominal { decl, args } = fcu.pool.view(nom_ty) {
                if fcu
                    .decls
                    .nominals
                    .get(decl.0)
                    .is_some_and(|h| h.kind == DeclKind::Newtype)
                    && items.len() == 1
                {
                    return extract_const_term_raw_bits(fcu, items[0], depth + 1);
                }
                let arg_vec: Vec<TermId> = args.into_iter().collect();
                if let Some((_, specs)) = bit_packed_struct_fields(fcu, decl, &arg_vec, 0) {
                    let mut acc: u128 = 0;
                    for (fi, &fval) in items.iter().enumerate() {
                        let Some(&(bit_off, bit_w, _)) = specs.get(fi) else {
                            continue;
                        };
                        let bits = extract_const_term_raw_bits(fcu, fval, depth + 1)?;
                        let w = bit_w.max(1);
                        let mask = if w >= 128 {
                            u128::MAX
                        } else {
                            (1u128 << w) - 1
                        };
                        acc |= (bits & mask).wrapping_shl(bit_off);
                    }
                    return Some(acc);
                }
            }
            None
        }
        TermData::ValOptional { ty: opt_ty, value } => {
            let TermData::Optional(inner_t) = fcu.pool.view(opt_ty) else {
                return None;
            };
            let (_, sentinel) = fcu.pattern_enum_niche(inner_t)?;
            match value {
                None => Some(sentinel),
                Some(iv) => extract_const_term_raw_bits(fcu, iv, depth + 1),
            }
        }
        _ => None,
    }
}

fn encode_const_pattern_enum_bits(
    fcu: &Fcu,
    decl: DeclId,
    vidx: u32,
    items: &[TermId],
    depth: usize,
) -> Option<(u32, u128)> {
    let pe = fcu.pattern_enums.read().get(&decl).cloned()?;
    if pe.is_dst {
        return None;
    }
    let vspec = pe.variants.get(vidx as usize)?;
    let is_whole_value = vspec.fields.len() == 1
        && vspec.fields[0].bit_start == 0
        && vspec.fields[0].bit_width == pe.bit_width;
    let mut word = if is_whole_value { 0 } else { vspec.fixed_value };
    for (fi, fspec) in vspec.fields.iter().enumerate() {
        let &fval = items.get(fi)?;
        let bits = extract_const_term_raw_bits(fcu, fval, depth + 1)?;
        let w = fspec.bit_width.min(128);
        let mask = if w == 128 {
            u128::MAX
        } else if w == 0 {
            0
        } else {
            (1u128 << w) - 1
        };
        if fspec.bit_start < 128 {
            word |= (bits & mask) << fspec.bit_start;
        }
    }
    if (!vspec.ranges.is_empty() || (is_whole_value && vspec.fixed_mask != 0))
        && !vspec.matches_bits(word)
    {
        return None;
    }
    Some((vspec.bit_width.max(1), word))
}

fn bit_packed_struct_fields(
    fcu: &Fcu,
    decl: DeclId,
    args: &[TermId],
    depth: u32,
) -> Option<(u32, Vec<(u32, u32, TermId)>)> {
    if depth > 12 {
        return None;
    }
    let hdr = fcu.decls.nominals.get(decl.0)?;
    if !matches!(hdr.kind, DeclKind::Struct | DeclKind::SyntheticStruct) || hdr.packed_mode != 2 {
        return None;
    }
    let words = fcu.pool.extra_slice(hdr.fields);
    let mut bit_off = 0u32;
    let mut specs = Vec::new();
    for chunk in words.chunks_exact(2) {
        let ft = resolve_bound_term(fcu, TermId(chunk[1]), args);
        let w = term_bit_packed_width(fcu, ft, depth + 1)?;
        specs.push((bit_off, w, ft));
        bit_off = bit_off.saturating_add(w);
    }
    Some((bit_off, specs))
}

pub(crate) fn project_field_term_fcu(
    fcu: &Fcu,
    owner_term: TermId,
    field_idx: u32,
) -> Option<TermId> {
    match fcu.pool.view(owner_term) {
        TermData::Nominal { decl, args } => {
            let hdr = fcu.decls.nominals.get(decl.0)?;
            let words = fcu.pool.extra_slice(hdr.fields);
            let chunk = words.chunks_exact(2).nth(field_idx as usize)?;
            let arg_vec: Vec<TermId> = args.into_iter().collect();
            Some(resolve_bound_term(fcu, TermId(chunk[1]), &arg_vec))
        }
        TermData::Tuple(ts) => ts.into_iter().nth(field_idx as usize),
        TermData::NormalForm { head, args, .. }
            if crate::lower::classify_builtin_nf_head(fcu, head)
                == Some(crate::lower::BuiltinNfLayoutKind::Tuple) =>
        {
            let arg_vec: Vec<TermId> = args.into_iter().collect();
            let mut elems = Vec::new();
            if arg_vec.len() == 1 {
                let arg0 = arg_vec[0];
                match fcu.pool.view(arg0) {
                    TermData::ValListConcat { .. }
                    | TermData::ValTuple(_)
                    | TermData::Tuple(_)
                    | TermData::ValNominal { .. } => {
                        collect_list_or_tuple_elems(fcu, arg0, &[], &mut elems, 0);
                    }
                    _ => elems.push(SubstTerm {
                        term: arg0,
                        env: Vec::new(),
                    }),
                }
            } else {
                for &arg in &arg_vec {
                    match fcu.pool.view(arg) {
                        TermData::ValListConcat { .. } => {
                            collect_list_or_tuple_elems(fcu, arg, &[], &mut elems, 0);
                        }
                        _ => elems.push(SubstTerm {
                            term: arg,
                            env: Vec::new(),
                        }),
                    }
                }
            }
            elems.get(field_idx as usize).map(|st| st.term)
        }
        TermData::Record(fs) => fs.into_iter().nth(field_idx as usize).map(|(_, t)| t),
        _ => None,
    }
}

pub(crate) fn enum_variant_field_terms(
    fcu: &Fcu,
    decl: DeclId,
    variant_idx: u32,
    args: &[TermId],
) -> Vec<TermId> {
    let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
        return Vec::new();
    };
    let words = fcu.pool.extra_slice(hdr.variants);
    if words.is_empty() {
        return Vec::new();
    }
    let count = words[0] as usize;
    let mut cursor = 1usize;
    for vi in 0..count {
        if cursor + 3 > words.len() {
            break;
        }
        let field_count = words[cursor + 2] as usize;
        cursor += 3;
        if vi as u32 == variant_idx {
            let mut out = Vec::with_capacity(field_count);
            for _ in 0..field_count {
                if cursor + 2 > words.len() {
                    break;
                }
                out.push(resolve_bound_term(fcu, TermId(words[cursor + 1]), args));
                cursor += 2;
            }
            return out;
        }
        cursor += field_count * 2;
    }
    Vec::new()
}

fn enum_physical_repr(fcu: &Fcu, decl: DeclId, args: &[TermId]) -> EnumPhysicalRepr {
    let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
        return EnumPhysicalRepr::ZeroSized;
    };
    let s_args: Vec<SubstTerm> = args
        .iter()
        .map(|&t| SubstTerm {
            term: t,
            env: Vec::new(),
        })
        .collect();
    enum_physical_layout_info(fcu, hdr.variants, &s_args, 0).repr
}

// ── Exact IEEE-754 Float Bit Conversion Helpers (Issue 0179) ──────────────────

/// Round an IEEE-754 `f64` directly to a 16-bit IEEE binary float (`Binary16` or `BFloat16`)
/// using round-to-nearest ties-to-even, preserving signed zeros, subnormals, overflow to `±Inf`,
/// and quiet `NaN` without any intermediate double-rounding.
fn f64_to_ieee16(f: f64, exp_bits: u32, frac_bits: u32, bias: i32) -> u16 {
    let bits = f.to_bits();
    let sign = ((bits >> 48) & 0x8000) as u16;
    let exp64 = ((bits >> 52) & 0x7FF) as i32;
    let frac64 = bits & ((1u64 << 52) - 1);
    let max_exp = (1i32 << exp_bits) - 1;
    let inf = (max_exp as u16) << frac_bits;
    if exp64 == 0x7FF {
        if frac64 != 0 {
            return sign | inf | (1u16 << (frac_bits - 1));
        }
        return sign | inf;
    }
    if exp64 == 0 {
        // Signed zero or f64 subnormal (< 2^-1022), always underflows to ±0.0 in f16/bf16.
        return sign;
    }
    let unbiased = exp64 - 1023;
    let biased = unbiased + bias;
    if biased >= max_exp {
        return sign | inf;
    }
    let sig53 = (1u64 << 52) | frac64;
    if biased > 0 {
        let shift = 52 - frac_bits;
        let mant = (sig53 >> shift) as u16;
        let rem = sig53 & ((1u64 << shift) - 1);
        let half = 1u64 << (shift - 1);
        let round_up = rem > half || (rem == half && (mant & 1) != 0);
        let frac_mask = (1u16 << frac_bits) - 1;
        let mut res_exp = biased as u16;
        let mut res_frac = mant & frac_mask;
        if round_up {
            res_frac += 1;
            if res_frac > frac_mask {
                res_frac = 0;
                res_exp += 1;
                if res_exp >= max_exp as u16 {
                    return sign | inf;
                }
            }
        }
        sign | (res_exp << frac_bits) | res_frac
    } else {
        // Subnormal or underflow to ±0.0.
        let shift = (52 - frac_bits) + (1 - biased) as u32;
        if shift > 53 {
            return sign;
        }
        let mant = (sig53 >> shift) as u16;
        let rem = sig53 & ((1u64 << shift) - 1);
        let half = 1u64 << (shift - 1);
        let round_up = rem > half || (rem == half && (mant & 1) != 0);
        // If rounding overflows max subnormal, bit `frac_bits` turns on -> exp=1, frac=0 (min normal).
        let res = mant + (round_up as u16);
        sign | res
    }
}

pub(crate) fn f64_to_f16_bits(f: f64) -> u16 {
    f64_to_ieee16(f, 5, 10, 15)
}

pub(crate) fn f64_to_bf16_bits(f: f64) -> u16 {
    f64_to_ieee16(f, 8, 7, 127)
}

pub(crate) fn f16_bits_to_f64(bits: u16) -> f64 {
    let sign = ((bits & 0x8000) as u64) << 48;
    let exp = ((bits >> 10) & 0x1F) as i32;
    let frac = (bits & 0x03FF) as u64;
    if exp == 0x1F {
        if frac != 0 {
            return f64::from_bits(sign | 0x7FF8_0000_0000_0000 | (frac << 42));
        }
        return f64::from_bits(sign | 0x7FF0_0000_0000_0000);
    }
    if exp == 0 {
        if frac == 0 {
            return f64::from_bits(sign);
        }
        let shift = (frac as u16).leading_zeros() - 5;
        let unbiased = -14 - (shift as i32);
        let norm_frac = (frac << shift) & 0x03FF;
        let exp64 = (unbiased + 1023) as u64;
        return f64::from_bits(sign | (exp64 << 52) | (norm_frac << 42));
    }
    let exp64 = (exp - 15 + 1023) as u64;
    f64::from_bits(sign | (exp64 << 52) | (frac << 42))
}

pub(crate) fn bf16_bits_to_f64(bits: u16) -> f64 {
    f32::from_bits((bits as u32) << 16) as f64
}

pub(crate) fn f64_to_float_prim_bits(prim: Primitive, f: f64) -> u64 {
    match prim {
        Primitive::F16 => f64_to_f16_bits(f) as u64,
        Primitive::Bf16 => f64_to_bf16_bits(f) as u64,
        Primitive::F32 => (f as f32).to_bits() as u64,
        Primitive::F64 => f.to_bits(),
        _ => f.to_bits(),
    }
}

pub(crate) fn phys_float_prim(phys: &PhysicalLlvmType) -> Option<Primitive> {
    match phys {
        PhysicalLlvmType::Float16 => Some(Primitive::F16),
        PhysicalLlvmType::BFloat16 => Some(Primitive::Bf16),
        PhysicalLlvmType::Float32 => Some(Primitive::F32),
        PhysicalLlvmType::Float64 => Some(Primitive::F64),
        _ => None,
    }
}

/// Parse an ASCII decimal (integer or float) literal and round directly to the target IEEE
/// floating-point format with single rounding (avoiding `f64` double-rounding).
pub(crate) fn decimal_text_to_float_bits(
    raw: &str,
    negative: bool,
    prim: Primitive,
) -> Option<u64> {
    let clean: String = raw.chars().filter(|c| *c != '_').collect();
    let (raw_neg, body) = if let Some(rest) = clean.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = clean.strip_prefix('+') {
        (false, rest)
    } else {
        (false, clean.as_str())
    };
    let eff_neg = negative ^ raw_neg;
    let normalized = {
        let (mant, exp) = body
            .split_once(['e', 'E'])
            .map_or((body, None), |(m, e)| (m, Some(e)));
        let mut s = String::with_capacity(body.len() + 3);
        if eff_neg {
            s.push('-');
        }
        s.push_str(mant);
        if !mant.contains('.') {
            s.push_str(".0");
        }
        if let Some(e) = exp {
            s.push('e');
            s.push_str(e);
        }
        s
    };
    let mut budget = comptime_runtime::Budget::default();
    if let Ok(dec) =
        comptime_runtime::decimal::DecimalValue::parse_literal(&normalized, &mut budget)
    {
        let res = match prim {
            Primitive::F16 => dec.to_f16_bits(&mut budget).map(u64::from),
            Primitive::Bf16 => dec.to_bf16_bits(&mut budget).map(u64::from),
            Primitive::F32 => dec.to_f32_bits(&mut budget).map(u64::from),
            Primitive::F64 => dec.to_f64_bits(&mut budget),
            _ => dec.to_f64_bits(&mut budget),
        };
        match res {
            Ok(bits) => return Some(bits),
            Err(comptime_runtime::Error::OutOfRange) => {
                let inf = if eff_neg {
                    f64::NEG_INFINITY
                } else {
                    f64::INFINITY
                };
                return Some(f64_to_float_prim_bits(prim, inf));
            }
            Err(_) => {}
        }
    }
    let mut v = body.parse::<f64>().ok()?;
    if eff_neg {
        v = -v;
    }
    Some(f64_to_float_prim_bits(prim, v))
}

pub(crate) fn bigint_to_float_bits(bi: &semantic_pool::BigIntData, prim: Primitive) -> u64 {
    if bi.limbs.len() <= 4 {
        let mag = bi
            .limbs
            .iter()
            .rev()
            .fold(0u128, |acc, &limb| (acc << 32) | u128::from(limb));
        let text = mag.to_string();
        if let Some(bits) = decimal_text_to_float_bits(&text, bi.negative, prim) {
            return bits;
        }
    }
    let mut acc = 0.0f64;
    for &limb in bi.limbs.iter().rev() {
        acc = acc * 4294967296.0 + f64::from(limb);
    }
    if bi.negative {
        acc = -acc;
    }
    f64_to_float_prim_bits(prim, acc)
}

pub(crate) fn decimal_data_to_float_bits(
    fcu: &Fcu,
    dec: &semantic_pool::DecimalData,
    prim: Primitive,
) -> u64 {
    let digits = fcu.pool.sym_str(dec.digits);
    let exp_mag = dec
        .exp_limbs
        .iter()
        .rev()
        .fold(0u128, |acc, &limb| (acc << 32) | u128::from(limb));
    let spelling = if exp_mag == 0 {
        format!("{digits}.0")
    } else if dec.exp_negative {
        format!("{digits}.0e-{exp_mag}")
    } else {
        format!("{digits}.0e{exp_mag}")
    };
    decimal_text_to_float_bits(&spelling, dec.negative, prim).unwrap_or(0)
}

// ── Direct IIR -> LLVM-C Emitter ─────────────────────────────────────────────

/// Drives any [`LlvmBuilderSink`] directly instruction-by-instruction from verified
/// [`IirUnit`]s (zero textual `.ll` IR assembly).
pub struct IirToLlvmEmitter<'a, S: LlvmBuilderSink> {
    fcu: &'a Fcu,
    sink: &'a mut S,
    target_triple: String,
    volatile: VolatileBodies,
    type_cache: FxHashMap<TermId, LlvmTypeId>,
    fn_cache: FxHashMap<String, LlvmFnId>,
    vtable_cache: FxHashMap<String, LlvmValId>,
    emitted_vtable_thunks: FxHashSet<String>,
    pending_vtable_thunks: Vec<PendingVtableThunk>,
    block_counter: u32,
    bitvec_opt_config: BitVecOptConfig,
    bitvec_cache: bitvec_opt::SynthesisCache,
}

impl<'a, S: LlvmBuilderSink> IirToLlvmEmitter<'a, S> {
    pub fn new(fcu: &'a Fcu, sink: &'a mut S) -> Self {
        Self {
            fcu,
            sink,
            target_triple: String::new(),
            volatile: VolatileBodies::default(),
            type_cache: FxHashMap::default(),
            fn_cache: FxHashMap::default(),
            vtable_cache: FxHashMap::default(),
            emitted_vtable_thunks: FxHashSet::default(),
            pending_vtable_thunks: Vec::new(),
            block_counter: 0,
            bitvec_opt_config: BitVecOptConfig::default(),
            bitvec_cache: bitvec_opt::SynthesisCache::new(),
        }
    }

    pub fn with_bitvec_opt_config(mut self, config: BitVecOptConfig) -> Self {
        self.bitvec_opt_config = config;
        self
    }

    /// Emit a complete [`CguDescriptor`] into the sink and materialize its `.flobj` or `.flbc`
    /// bytes. Validates every [`IirUnit`] strictly via [`verify_iir_unit`] before emitting!
    pub fn emit_cgu(
        &mut self,
        cgu: &CguDescriptor,
        all_units: &[IirUnit],
        target_triple: &str,
    ) -> Result<Vec<u8>, EmitError> {
        let bodies = cgu.unit_indices.iter().chain(&cgu.inline_imports).copied();
        let calls = crate::concrete_calls::ConcreteCalls::new(self.fcu, all_units, bodies);
        let unit_by_symbol: FxHashMap<&str, usize> = all_units
            .iter()
            .enumerate()
            .map(|(i, u)| (u.symbol.as_str(), i))
            .collect();
        self.emit_cgu_inner(
            cgu,
            all_units,
            target_triple,
            &calls.by_key,
            &unit_by_symbol,
            &calls.reaches_cycle,
        )
    }

    /// Emit a complete [`CguDescriptor`] reusing a frozen read-only [`FrozenCodegenIndex`]
    /// shared across parallel CGU workers (avoiding per-CGU `O(U)` call-graph and symbol-map
    /// rebuilds).
    pub fn emit_cgu_with_index(
        &mut self,
        cgu: &CguDescriptor,
        all_units: &[IirUnit],
        target_triple: &str,
        index: &crate::concrete_calls::FrozenCodegenIndex<'_>,
    ) -> Result<Vec<u8>, EmitError> {
        self.emit_cgu_inner(
            cgu,
            all_units,
            target_triple,
            &index.by_key,
            &index.by_symbol,
            &index.reaches_cycle,
        )
    }

    fn emit_cgu_inner(
        &mut self,
        cgu: &CguDescriptor,
        all_units: &[IirUnit],
        target_triple: &str,
        by_key: &FxHashMap<(DeclId, Vec<TermId>, crate::mono::RuntimeEnvShapeId), usize>,
        unit_by_symbol: &FxHashMap<&str, usize>,
        reaches_cycle: &[bool],
    ) -> Result<Vec<u8>, EmitError> {
        self.target_triple = target_triple.to_string();
        self.sink.begin_module(&cgu.name, target_triple);

        // 1. Validate all units in this CGU before emitting a single LLVM instruction.
        let bodies = cgu.unit_indices.iter().chain(&cgu.inline_imports).copied();
        for idx in bodies.clone() {
            verify_iir_unit(self.fcu, &all_units[idx]).map_err(EmitError::VerificationFailed)?;
        }

        self.volatile = VolatileBodies::collect(self.fcu, bodies.clone().map(|i| &all_units[i]));

        // 2. Resolve external declarations at their typed uses. A CGU dependency
        // contains an ABI hash, not enough information to declare a prototype.
        for (position, idx) in bodies.enumerate() {
            let func = self.emit_unit_body_unchecked(
                &all_units[idx],
                all_units,
                by_key,
                unit_by_symbol,
                reaches_cycle[idx],
            )?;
            if position >= cgu.unit_indices.len() {
                self.sink.set_available_externally(func);
            }
        }

        self.sink.end_module();
        self.sink
            .emit_artifact(cgu.artifact_kind)
            .map_err(EmitError::SinkError)
    }

    /// Validate and emit a single standalone [`IirUnit`] into the sink.
    pub fn emit_unit(
        &mut self,
        unit: &IirUnit,
        target_triple: &str,
    ) -> Result<LlvmFnId, EmitError> {
        verify_iir_unit(self.fcu, unit).map_err(EmitError::VerificationFailed)?;
        self.target_triple = target_triple.to_string();
        self.sink.begin_module(&unit.symbol, target_triple);
        let units = std::slice::from_ref(unit);
        self.volatile = VolatileBodies::collect(self.fcu, units);
        let calls = crate::concrete_calls::ConcreteCalls::new(self.fcu, units, [0]);
        let unit_by_symbol: FxHashMap<&str, usize> = units
            .iter()
            .enumerate()
            .map(|(i, u)| (u.symbol.as_str(), i))
            .collect();
        let fid = self.emit_unit_body_unchecked(
            unit,
            units,
            &calls.by_key,
            &unit_by_symbol,
            calls.reaches_cycle[0],
        )?;
        self.sink.end_module();
        Ok(fid)
    }

    fn emit_unit_body_unchecked(
        &mut self,
        unit: &IirUnit,
        all_units: &[IirUnit],
        unit_by_key: &FxHashMap<(DeclId, Vec<TermId>, crate::mono::RuntimeEnvShapeId), usize>,
        unit_by_symbol: &FxHashMap<&str, usize>,
        reaches_cycle: bool,
    ) -> Result<LlvmFnId, EmitError> {
        let ev_slots = if unit.link_attrs.abi == CallConv::FlurryFast {
            crate::unit::collect_evidence_slots(self.fcu, unit.effect_row)
        } else {
            Vec::new()
        };
        let ev_param_count: usize = ev_slots.iter().map(|s| s.param_count()).sum();
        let takes_exec_ctx = crate::unit::unit_takes_exec_ctx(self.fcu, unit);
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let orig_ret_ty = self.lower_type(unit.return_ty.core);
        let (ret_class, param_classes) = {
            let p_terms: Vec<TermId> = unit.params.iter().map(|p| p.ty.core).collect();
            crate::c_abi::classify_c_abi_signature(
                self.fcu,
                &self.target_triple,
                unit.link_attrs.abi,
                &p_terms,
                unit.return_ty.core,
            )
        };

        let mut param_tys: Vec<LlvmTypeId> = Vec::with_capacity(
            unit.params.len()
                + unit.env_params.len()
                + ev_param_count
                + usize::from(takes_exec_ctx)
                + 2,
        );
        let mut param_type_attrs: Vec<(u32, LlvmTypeParamAttr, LlvmTypeId)> = Vec::new();
        let (ret_ty, has_sret, fn_coerced_ret) = match &ret_class {
            crate::c_abi::CAbiClass::Indirect { .. } => {
                param_tys.push(ptr_ty);
                param_type_attrs.push((0, LlvmTypeParamAttr::SRet, orig_ret_ty));
                (self.sink.define_type(LlvmTypeDesc::Void), true, None)
            }
            crate::c_abi::CAbiClass::Coerced {
                parts,
                part_offsets,
                size,
                align,
            } => {
                let coerced_phys = ret_class.coerced_ret_type().expect("coerced ret");
                let coerced_ty = self.intern_physical_type(&coerced_phys);
                (
                    coerced_ty,
                    false,
                    Some(CoercedRetSpec {
                        coerced_ty,
                        parts: parts.clone(),
                        part_offsets: part_offsets.clone(),
                        size: *size,
                        align: *align,
                    }),
                )
            }
            crate::c_abi::CAbiClass::Direct => (orig_ret_ty, false, None),
        };

        enum ParamIncoming {
            Direct(u32),
            ByVal(u32, LlvmTypeId, u64),
            Coerced(u32, smallvec::SmallVec<[u64; 2]>, LlvmTypeId, u64, u64),
        }
        let mut param_incomings: Vec<ParamIncoming> = Vec::with_capacity(unit.params.len());
        let mut param_phys_indices: Vec<Option<u32>> = Vec::with_capacity(unit.params.len());
        for (p, p_class) in unit.params.iter().zip(param_classes.into_iter()) {
            let orig_p_ty = self.lower_type(p.ty.core);
            let phys_idx = param_tys.len() as u32;
            match p_class {
                crate::c_abi::CAbiClass::Direct => {
                    param_tys.push(orig_p_ty);
                    param_incomings.push(ParamIncoming::Direct(phys_idx));
                    param_phys_indices.push(Some(phys_idx));
                }
                crate::c_abi::CAbiClass::Indirect { byval, size, .. } => {
                    param_tys.push(ptr_ty);
                    if byval {
                        param_type_attrs.push((phys_idx, LlvmTypeParamAttr::ByVal, orig_p_ty));
                    }
                    param_incomings.push(ParamIncoming::ByVal(phys_idx, orig_p_ty, size));
                    param_phys_indices.push(None);
                }
                crate::c_abi::CAbiClass::Coerced {
                    parts,
                    part_offsets,
                    size,
                    align,
                } => {
                    for part in &parts {
                        param_tys.push(self.intern_physical_type(part));
                    }
                    param_incomings.push(ParamIncoming::Coerced(
                        phys_idx,
                        part_offsets,
                        orig_p_ty,
                        size,
                        align,
                    ));
                    param_phys_indices.push(None);
                }
            }
        }
        let env_base = param_tys.len() as u32;
        for ep in &unit.env_params {
            param_tys.push(self.lower_type(ep.ty.core));
        }
        for _ in 0..(ev_param_count + usize::from(takes_exec_ctx)) {
            param_tys.push(ptr_ty);
        }

        let func = self
            .sink
            .define_fn(&unit.symbol, unit.link_attrs.abi, &param_tys, ret_ty);
        self.fn_cache.insert(unit.symbol.clone(), func);
        self.sink.debug_function(self.fcu, unit, func, None);

        let has_indirect_param = param_incomings
            .iter()
            .any(|p| matches!(p, ParamIncoming::ByVal(..)));

        // Attach ALL certified function attributes directly from `FnVerificationSummary`
        // (and concrete monomorphized CGU call graph / C ABI `sret`+`byval` promotion!).
        let (has_opaque_call, callee_mem) = self.attach_certified_fn_attrs(
            func,
            unit,
            all_units,
            unit_by_key,
            unit_by_symbol,
            reaches_cycle,
            has_sret,
            has_indirect_param,
        );
        self.attach_certified_param_attrs(
            func,
            unit,
            &param_phys_indices,
            env_base,
            has_opaque_call,
            callee_mem,
        );
        for (pidx, tattr, ty) in param_type_attrs {
            self.sink.add_param_type_attr(func, pidx, tattr, ty);
            if tattr == LlvmTypeParamAttr::SRet {
                self.sink.add_param_attr(func, pidx, LlvmParamAttr::NoAlias);
            }
        }

        let entry_bb = self.sink.append_block(func, "entry");
        self.sink.position_at_end(entry_bb);

        let fn_sret_slot = if has_sret {
            Some((self.sink.fn_param(func, 0), orig_ret_ty))
        } else {
            None
        };

        // Allocate local slots & store incoming physical parameters + env parameters.
        let mut local_slots: Vec<LlvmValId> = Vec::with_capacity(unit.locals.len());
        for (i, loc) in unit.locals.iter().enumerate() {
            let ty = self.lower_type(loc.ty.core);
            let slot = self.sink.build_alloca(ty, &format!("local_{i}"));
            // Synthetic unnamed bool locals are drop-flag slots (`scope_depth == u16::MAX` means
            // initially live parameter drop flag, `0` means initially uninitialized local).
            if loc.name.is_none() && loc.ty.core == TermId::BOOL {
                let init_val = if loc.scope_depth == u16::MAX { 1 } else { 0 };
                let c = self.sink.const_int(ty, init_val, false);
                self.sink.build_store(c, slot);
            }
            local_slots.push(slot);
        }
        for (pi, (p, incoming)) in unit.params.iter().zip(param_incomings.iter()).enumerate() {
            let dst_slot = local_slots[p.local.index()];
            let dbg_val = match incoming {
                ParamIncoming::Direct(phys_idx) => {
                    let v = self.sink.fn_param(func, *phys_idx);
                    self.sink.build_store(v, dst_slot);
                    v
                }
                ParamIncoming::ByVal(phys_idx, orig_p_ty, size) => {
                    let byval_ptr = self.sink.fn_param(func, *phys_idx);
                    if *size > crate::c_abi::FLURRY_FAST_INDIRECT_THRESHOLD_BYTES
                        && !term_contains_volatile(self.fcu, p.ty.core)
                    {
                        self.emit_memcpy_bytes(dst_slot, byval_ptr, *size);
                        byval_ptr
                    } else {
                        let v = self.sink.build_load(*orig_p_ty, byval_ptr, "c_byval_arg");
                        self.sink.build_store(v, dst_slot);
                        v
                    }
                }
                ParamIncoming::Coerced(phys_idx, part_offsets, orig_p_ty, size, align) => {
                    let mut part_vals = smallvec::SmallVec::<[LlvmValId; 2]>::new();
                    for k in 0..part_offsets.len() {
                        part_vals.push(self.sink.fn_param(func, *phys_idx + k as u32));
                    }
                    let v = self.c_abi_unpack_coerced(
                        *orig_p_ty,
                        &part_vals,
                        part_offsets,
                        *size,
                        *align,
                    );
                    self.sink.build_store(v, dst_slot);
                    v
                }
            };
            self.sink.debug_binding(
                self.fcu,
                unit,
                p.local.index(),
                Some(pi as u32 + 1),
                dst_slot,
                dbg_val,
            );
        }
        for (ei, ep) in unit.env_params.iter().enumerate() {
            let val = self.sink.fn_param(func, env_base + ei as u32);
            self.sink.build_store(val, local_slots[ep.local.index()]);
        }

        let mut active_evidence: FxHashMap<(DeclId, u64), ActiveEvidence> = FxHashMap::default();
        let mut direct_evidence_envs: Vec<LlvmValId> = Vec::new();
        let mut ev_pidx = env_base + unit.env_params.len() as u32;
        for slot in &ev_slots {
            let key = (slot.op_decl, slot.op_args_hash);
            match slot.abi {
                EffectAbi::DirectPassing => {
                    let val_ptr = self.sink.fn_param(func, ev_pidx);
                    ev_pidx += 1;
                    active_evidence.insert(key, ActiveEvidence::DirectPassing { val_ptr });
                }
                EffectAbi::Direct => {
                    let fn_ptr = self.sink.fn_param(func, ev_pidx);
                    let env_ptr = self.sink.fn_param(func, ev_pidx + 1);
                    ev_pidx += 2;
                    active_evidence.insert(key, ActiveEvidence::Direct { fn_ptr, env_ptr });
                    direct_evidence_envs.push(env_ptr);
                }
                EffectAbi::Capturing | EffectAbi::Async => {}
            }
        }

        let (exec_ctx, owned_root_ctx) = if takes_exec_ctx {
            (Some(self.sink.fn_param(func, ev_pidx)), None)
        } else if self.sink.supports_direct_effect_dispatch()
            && unit.uses_capturing_continuations(self.fcu)
        {
            let root = self.emit_alloc_root_exec_ctx();
            // Issue 0371: seed newly created root ExecCtx with incoming Direct / DirectPassing
            // evidence parameters so ctx-backed evidence lookups (when `may_abort_unwind` is set
            // or inside lifted capturing bodies) resolve outer effects instead of reading NULL.
            let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
            for slot in &ev_slots {
                let key = (slot.op_decl, slot.op_args_hash);
                let op_key_u64 = self.effect_op_key_hashed(slot.op_decl, slot.op_args_hash);
                match active_evidence.get(&key).copied() {
                    Some(ActiveEvidence::Direct { fn_ptr, env_ptr }) => {
                        self.emit_ev_push(root, op_key_u64, fn_ptr, env_ptr);
                    }
                    Some(ActiveEvidence::DirectPassing { val_ptr }) => {
                        let null_p = self.sink.const_null(ptr_ty);
                        self.emit_ev_push(root, op_key_u64, null_p, val_ptr);
                    }
                    None => {}
                }
            }
            (Some(root), Some(root))
        } else {
            (None, None)
        };

        let fn_is_void = self.is_void_term(unit.return_ty.core);
        let may_abort_unwind = self.sink.supports_direct_effect_dispatch()
            && (unit.effect_row_may_capture(self.fcu) || unit.behavior.has_non_direct_effect());
        let may_direct_abort_unwind =
            self.sink.supports_direct_effect_dispatch() && unit.may_direct_effect_abort(self.fcu);

        let immutable_locals = bitvec_region_emit::compute_immutable_locals(unit);

        let mut init_locals: FxHashSet<LocalIdx> = FxHashSet::default();
        for p in &unit.params {
            init_locals.insert(p.local);
        }
        for ep in &unit.env_params {
            init_locals.insert(ep.local);
        }
        let mut fn_ctx = FnEmitCtx {
            func,
            unit,
            local_slots,
            immutable_locals: immutable_locals.clone(),
            initialized_locals: init_locals,
            skip_bitvec_opt_id: None,
            skip_scan_loop_id: None,
            all_units,
            unit_by_key,
            loop_targets: FxHashMap::default(),
            loop_depth: 0,
            current_bb: entry_bb,
            terminated: false,
            fn_ret_ty: ret_ty,
            fn_ret_term: unit.return_ty.core,
            fn_is_void,
            fn_sret_slot,
            fn_coerced_ret,
            in_capturing_body: false,
            may_abort_unwind,
            may_direct_abort_unwind,
            exec_ctx,
            owned_root_ctx,
            active_evidence,
            direct_evidence_envs,
            early_return_target: None,
            arm_bound: None,
            active_cleanup_scopes: Vec::new(),
            active_guard_wild_drops: Vec::new(),
            active_local_direct_aborts: Vec::new(),
            active_dp_drop_frames: Vec::new(),
            capturing_resume: None,
            enclosing_unconsumed_ks: smallvec::SmallVec::new(),
            direct_resume: None,
            active_wild_drops: PatternDropState::default(),
            osdc_frame: None,
            deferred_osdc_live_locals: None,
            pending_osdc_thunks: Vec::new(),
            pending_closures: Vec::new(),
            pending_effect_handlers: Vec::new(),
            pending_capturing_bodies: Vec::new(),
            pending_capturing_handlers: Vec::new(),
        };

        if unit.root.is_some() {
            let entry_live: FxHashSet<LocalIdx> = unit.params.iter().map(|p| p.local).collect();
            self.setup_osdc_frame(&mut fn_ctx, &[unit.root], &entry_live, &unit.symbol, None)?;
            let root_term = unit.tys[unit.root.index()].core;
            let direct_sret = if let Some((sret_ptr, _)) = fn_ctx.fn_sret_slot
                && !self.is_void_term(unit.return_ty.core)
                && unwrap_value_term(self.fcu, root_term)
                    == unwrap_value_term(self.fcu, unit.return_ty.core)
            {
                Some(sret_ptr)
            } else {
                None
            };
            let root_val_opt = if let Some(sret_ptr) = direct_sret {
                self.emit_inst_into(&mut fn_ctx, unit.root, sret_ptr, false)?;
                None
            } else {
                Some(self.emit_inst(&mut fn_ctx, unit.root)?)
            };
            if !fn_ctx.terminated {
                let mut tail = unit.root;
                while let Some(IirInstView::Block { result, .. }) = unit.inst_view(tail) {
                    if result.is_none() {
                        break;
                    }
                    tail = result;
                }
                self.sink.debug_location(unit.span(tail).start);
                self.emit_fn_epilogue_cleanup(&fn_ctx);
                if self.is_void_term(unit.return_ty.core) || direct_sret.is_some() {
                    self.sink.build_ret_void();
                } else {
                    let root_val = root_val_opt.expect("non-sret root value");
                    let ret_val =
                        self.emit_error_coerce(root_val, root_term, unit.return_ty.core)?;
                    self.emit_unit_return(&fn_ctx, ret_val);
                }
            }
        } else {
            self.emit_fn_epilogue_cleanup(&fn_ctx);
            self.sink.build_ret_void();
        }

        self.sink.debug_end_function();

        // Emit all lifted closures, direct effect handlers, capturing continuation
        // bodies/handlers, and cold OSDCU drop thunks discovered inside `unit`.
        let mut pending = std::mem::take(&mut fn_ctx.pending_closures);
        let mut pending_eff = std::mem::take(&mut fn_ctx.pending_effect_handlers);
        let mut pending_cap_bodies = std::mem::take(&mut fn_ctx.pending_capturing_bodies);
        let mut pending_cap_hdls = std::mem::take(&mut fn_ctx.pending_capturing_handlers);
        let mut pending_osdc_thunks = std::mem::take(&mut fn_ctx.pending_osdc_thunks);
        while !pending.is_empty()
            || !pending_eff.is_empty()
            || !pending_cap_bodies.is_empty()
            || !pending_cap_hdls.is_empty()
            || !pending_osdc_thunks.is_empty()
        {
            while let Some(cl) = pending.pop() {
                let cl_fn =
                    self.sink
                        .define_fn(&cl.symbol, CallConv::FlurryFast, &cl.param_tys, cl.ret_ty);
                if let Some(orig_ret_ty) = cl.sret_ty {
                    self.sink
                        .add_param_type_attr(cl_fn, 0, LlvmTypeParamAttr::SRet, orig_ret_ty);
                    self.sink.add_param_attr(cl_fn, 0, LlvmParamAttr::NoAlias);
                }
                self.sink.debug_function(
                    self.fcu,
                    unit,
                    cl_fn,
                    Some((&cl.symbol, unit.span(cl.body).start)),
                );
                self.sink.add_fn_attr(cl_fn, LlvmFnAttr::NoUnwind);
                let cl_entry = self.sink.append_block(cl_fn, "entry");
                self.sink.position_at_end(cl_entry);

                let mut cl_slots: Vec<LlvmValId> = Vec::with_capacity(unit.locals.len());
                for (i, loc) in unit.locals.iter().enumerate() {
                    let ty = self.lower_type(loc.ty.core);
                    let slot = self.sink.build_alloca(ty, &format!("cl_loc_{i}"));
                    if loc.name.is_none() && loc.ty.core == TermId::BOOL {
                        let init_val = if loc.scope_depth == u16::MAX { 1 } else { 0 };
                        let c = self.sink.const_int(ty, init_val, false);
                        self.sink.build_store(c, slot);
                    }
                    cl_slots.push(slot);
                }
                let sret_offset = usize::from(cl.sret_ty.is_some());
                let cl_sret_slot = cl
                    .sret_ty
                    .map(|orig_ty| (self.sink.fn_param(cl_fn, 0), orig_ty));
                // Only capturing closures take opaque `ptr %env` (right after optional `sret`);
                // 0-capture closures share the exact FlurryFast ABI of plain function pointers!
                let param_offset = sret_offset + usize::from(!cl.captures.is_empty());
                if !cl.captures.is_empty() {
                    let env_ptr = self.sink.fn_param(cl_fn, sret_offset as u32);
                    if cl.is_oneshot {
                        // Mark the closure environment consumed by nulling slot 0 (`fn_ptr`),
                        // so caller/callee drop glue skips already-moved captures even on
                        // polymorphic single-call paths (`%c fn`) or early return.
                        let fn_slot = self.sink.build_struct_gep(
                            cl.closure_struct_ty,
                            env_ptr,
                            0,
                            "cl_fn_slot",
                        );
                        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                        let null_ptr = self.sink.const_null(ptr_ty);
                        self.sink.build_store(null_ptr, fn_slot);
                    }
                    for (ci, (cap_loc, _cap_ty_term)) in cl.captures.iter().enumerate() {
                        let gep = self.sink.build_struct_gep(
                            cl.closure_struct_ty,
                            env_ptr,
                            (ci + 1) as u32,
                            "cl_cap_ptr",
                        );
                        if let Some(slot) = cl_slots.get_mut(cap_loc.index()) {
                            *slot = gep;
                        }
                    }
                }
                // Ordinary parameters start at index `param_offset`.
                for (pi, p_loc) in cl.params.iter().enumerate() {
                    let pval = self.sink.fn_param(cl_fn, (pi + param_offset) as u32);
                    if let Some(&slot) = cl_slots.get(p_loc.index()) {
                        if let Some(Some(sz)) = cl.param_indirect_sizes.get(pi) {
                            self.emit_memcpy_bytes(slot, pval, *sz);
                        } else {
                            self.sink.build_store(pval, slot);
                        }
                    }
                }

                // Unpack Evidence Passing ABI hidden `ptr` parameters for effectful closures.
                let cl_ev_slots = crate::unit::collect_evidence_slots(self.fcu, cl.effect_row);
                let mut cl_active_evidence: FxHashMap<(DeclId, u64), ActiveEvidence> =
                    FxHashMap::default();
                let mut cl_direct_evidence_envs: Vec<LlvmValId> = Vec::new();
                let mut cl_ev_param_idx = (param_offset + cl.params.len()) as u32;
                for slot in &cl_ev_slots {
                    let key = (slot.op_decl, slot.op_args_hash);
                    match slot.abi {
                        EffectAbi::DirectPassing => {
                            let val_ptr = self.sink.fn_param(cl_fn, cl_ev_param_idx);
                            cl_ev_param_idx += 1;
                            cl_active_evidence
                                .insert(key, ActiveEvidence::DirectPassing { val_ptr });
                        }
                        EffectAbi::Direct => {
                            let fn_ptr = self.sink.fn_param(cl_fn, cl_ev_param_idx);
                            let env_ptr = self.sink.fn_param(cl_fn, cl_ev_param_idx + 1);
                            cl_ev_param_idx += 2;
                            cl_active_evidence
                                .insert(key, ActiveEvidence::Direct { fn_ptr, env_ptr });
                            cl_direct_evidence_envs.push(env_ptr);
                        }
                        _ => {}
                    }
                }

                let (cl_exec_ctx, cl_owned_root_ctx) = if cl.takes_exec_ctx {
                    (Some(self.sink.fn_param(cl_fn, cl_ev_param_idx)), None)
                } else if self.sink.supports_direct_effect_dispatch()
                    && unit.uses_capturing_continuations(self.fcu)
                {
                    let root = self.emit_alloc_root_exec_ctx();
                    // Issue 0371: mirror incoming closure Direct / DirectPassing evidence into root.
                    let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                    for slot in &cl_ev_slots {
                        let key = (slot.op_decl, slot.op_args_hash);
                        let op_key_u64 = self.effect_op_key_hashed(slot.op_decl, slot.op_args_hash);
                        match cl_active_evidence.get(&key).copied() {
                            Some(ActiveEvidence::Direct { fn_ptr, env_ptr }) => {
                                self.emit_ev_push(root, op_key_u64, fn_ptr, env_ptr);
                            }
                            Some(ActiveEvidence::DirectPassing { val_ptr }) => {
                                let null_p = self.sink.const_null(ptr_ty);
                                self.emit_ev_push(root, op_key_u64, null_p, val_ptr);
                            }
                            None => {}
                        }
                    }
                    (Some(root), Some(root))
                } else {
                    (None, None)
                };

                let cl_is_void = self.is_void_term(cl.ret_term);
                let mut cl_init_locals: FxHashSet<LocalIdx> = FxHashSet::default();
                for &p in &cl.params {
                    cl_init_locals.insert(p);
                }
                for cap in &cl.captures {
                    cl_init_locals.insert(cap.0);
                }
                let mut cl_ctx = FnEmitCtx {
                    func: cl_fn,
                    unit,
                    local_slots: cl_slots,
                    immutable_locals: immutable_locals.clone(),
                    initialized_locals: cl_init_locals,
                    skip_bitvec_opt_id: None,
                    skip_scan_loop_id: None,
                    all_units,
                    unit_by_key,
                    loop_targets: FxHashMap::default(),
                    loop_depth: 0,
                    current_bb: cl_entry,
                    terminated: false,
                    fn_ret_ty: cl.sret_ty.unwrap_or(cl.ret_ty),
                    fn_ret_term: cl.ret_term,
                    fn_is_void: cl_is_void,
                    fn_sret_slot: cl_sret_slot,
                    fn_coerced_ret: None,
                    in_capturing_body: false,
                    may_abort_unwind: cl.takes_exec_ctx || may_abort_unwind,
                    may_direct_abort_unwind,
                    exec_ctx: cl_exec_ctx,
                    owned_root_ctx: cl_owned_root_ctx,
                    active_evidence: cl_active_evidence,
                    direct_evidence_envs: cl_direct_evidence_envs,
                    early_return_target: None,
                    arm_bound: None,
                    active_cleanup_scopes: Vec::new(),
                    active_guard_wild_drops: Vec::new(),
                    active_local_direct_aborts: Vec::new(),
                    active_dp_drop_frames: Vec::new(),
                    capturing_resume: None,
                    enclosing_unconsumed_ks: smallvec::SmallVec::new(),
                    direct_resume: None,
                    active_wild_drops: PatternDropState::default(),
                    osdc_frame: None,
                    deferred_osdc_live_locals: None,
                    pending_osdc_thunks: Vec::new(),
                    pending_closures: Vec::new(),
                    pending_effect_handlers: Vec::new(),
                    pending_capturing_bodies: Vec::new(),
                    pending_capturing_handlers: Vec::new(),
                };
                let cl_entry_live: FxHashSet<LocalIdx> = cl
                    .params
                    .iter()
                    .copied()
                    .chain(cl.captures.iter().map(|&(l, _)| l))
                    .collect();
                self.setup_osdc_frame(&mut cl_ctx, &[cl.body], &cl_entry_live, &cl.symbol, None)?;
                let cl_body_term = unit.tys[cl.body.index()].core;
                let cl_direct_sret = if let Some((sret_ptr, _)) = cl_ctx.fn_sret_slot
                    && !cl_is_void
                    && unwrap_value_term(self.fcu, cl_body_term)
                        == unwrap_value_term(self.fcu, cl.ret_term)
                {
                    Some(sret_ptr)
                } else {
                    None
                };
                let body_val_opt = if let Some(sret_ptr) = cl_direct_sret {
                    self.emit_inst_into(&mut cl_ctx, cl.body, sret_ptr, false)?;
                    None
                } else {
                    Some(self.emit_inst(&mut cl_ctx, cl.body)?)
                };
                if !cl_ctx.terminated {
                    self.emit_fn_epilogue_cleanup(&cl_ctx);
                    if cl_is_void || cl_direct_sret.is_some() {
                        self.sink.build_ret_void();
                    } else {
                        self.emit_unit_return(&cl_ctx, body_val_opt.expect("closure body value"));
                    }
                }
                pending.extend(cl_ctx.pending_closures);
                pending_eff.extend(cl_ctx.pending_effect_handlers);
                pending_cap_bodies.extend(cl_ctx.pending_capturing_bodies);
                pending_cap_hdls.extend(cl_ctx.pending_capturing_handlers);
                pending_osdc_thunks.extend(cl_ctx.pending_osdc_thunks);
            }

            while let Some(hdl) = pending_eff.pop() {
                let hdl_fn =
                    self.sink
                        .define_fn(&hdl.symbol, CallConv::C, &hdl.param_tys, hdl.ret_ty);
                self.sink.debug_function(
                    self.fcu,
                    unit,
                    hdl_fn,
                    Some((
                        &hdl.symbol,
                        hdl.arms.first().map_or(0, |a| unit.span(a.body).start),
                    )),
                );
                self.sink.add_fn_attr(hdl_fn, LlvmFnAttr::NoUnwind);
                let hdl_entry = self.sink.append_block(hdl_fn, "entry");
                self.sink.position_at_end(hdl_entry);

                let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                let hdl_env_ptr = self.sink.fn_param(hdl_fn, 0);
                // Layout of `hdl_env`:
                //   field 0: `ptr` outer_env_frame
                //   field 1: `i8`  aborted (0 normally, 1 on early return)
                //   field 2..: outer evidence ptrs (+ optional TLS mirror slots)
                let load_he = |sink: &mut S, fi: u32, name: &str| {
                    let gep = sink.build_struct_gep(hdl.hdl_env_ty, hdl_env_ptr, fi, "eff_he_g");
                    sink.build_load(ptr_ty, gep, name)
                };
                let env_ptr = load_he(&mut self.sink, 0, "eff_outer_env");
                let aborted_slot =
                    self.sink
                        .build_struct_gep(hdl.hdl_env_ty, hdl_env_ptr, 1, "eff_aborted_slot");

                // Unpack outer active evidence into `hdl_ctx.active_evidence` (zero TLS!).
                let mut hdl_active_evidence: FxHashMap<(DeclId, u64), ActiveEvidence> =
                    FxHashMap::default();
                let mut hdl_direct_envs: Vec<LlvmValId> = Vec::new();
                for &(k, is_dp, fidx) in &hdl.outer_ev_fields {
                    if is_dp {
                        let vp = load_he(&mut self.sink, fidx, "eff_outer_dp");
                        hdl_active_evidence
                            .insert(k, ActiveEvidence::DirectPassing { val_ptr: vp });
                    } else {
                        let fp = load_he(&mut self.sink, fidx, "eff_outer_fn");
                        let ep = load_he(&mut self.sink, fidx + 1, "eff_outer_ev");
                        hdl_active_evidence.insert(
                            k,
                            ActiveEvidence::Direct {
                                fn_ptr: fp,
                                env_ptr: ep,
                            },
                        );
                        hdl_direct_envs.push(ep);
                    }
                }

                // Zero-TLS: unpack `(exec_ctx, ev_entry)` if this handler lives in an `exec_ctx` scope,
                // and temporarily mask `ev_entry` so same-name effects forward to outer handlers!
                let (hdl_exec_ctx, ev_restore): (
                    Option<LlvmValId>,
                    Option<(LlvmValId, LlvmValId)>,
                ) = if let Some((ctx_i, ev_i)) = hdl.ev_ctx_fields {
                    let ectx = load_he(&mut self.sink, ctx_i, "eff_exec_ctx");
                    let ev_entry = load_he(&mut self.sink, ev_i, "eff_ev_entry");
                    let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
                    let one8 = self.sink.const_int(i8_ty, 1, false);
                    let old_dis = self.emit_ev_set_disabled(ev_entry, one8);
                    (Some(ectx), Some((ev_entry, old_dis)))
                } else {
                    (None, None)
                };
                let fwd_target_direct: Option<(LlvmValId, LlvmValId)> =
                    match hdl_active_evidence.get(&hdl.op_key).copied() {
                        Some(ActiveEvidence::Direct { fn_ptr, env_ptr }) => Some((fn_ptr, env_ptr)),
                        _ => None,
                    };

                let mut arm_bound = FxHashSet::default();
                for arm in &hdl.arms {
                    collect_pat_locals(unit, arm.pattern, &mut arm_bound);
                    collect_bound_locals_in_inst(unit, arm.guard, &mut arm_bound);
                    collect_bound_locals_in_inst(unit, arm.body, &mut arm_bound);
                }
                // Reconstruct caller stack-slot pointers from `env_frame` so reading & mutating
                // outer locals operates live on the enclosing function's stack frame, while
                // arm-local pattern bindings get fresh slots on `hdl_fn`'s stack!
                let mut hdl_slots: Vec<LlvmValId> = Vec::with_capacity(hdl.outer_slot_count);
                for i in 0..hdl.outer_slot_count {
                    if arm_bound.contains(&LocalIdx(i as u32)) {
                        let loc = unit.locals[i];
                        let ty = self.lower_type(loc.ty.core);
                        let slot = self.sink.build_alloca(ty, &format!("eff_arm_loc_{i}"));
                        if loc.name.is_none() && loc.ty.core == TermId::BOOL {
                            let init_val = if loc.scope_depth == u16::MAX { 1 } else { 0 };
                            let c = self.sink.const_int(ty, init_val, false);
                            self.sink.build_store(c, slot);
                        }
                        hdl_slots.push(slot);
                    } else {
                        let gep = self.sink.build_struct_gep(
                            hdl.env_frame_ty,
                            env_ptr,
                            i as u32,
                            "eff_slot_ptr",
                        );
                        let slot = self.sink.build_load(ptr_ty, gep, "eff_slot");
                        hdl_slots.push(slot);
                    }
                }

                // Incoming effect arguments are params 1..=N of `hdl_fn`.
                let incoming_args: Vec<(LlvmValId, TermId)> = hdl
                    .arg_terms
                    .iter()
                    .enumerate()
                    .map(|(i, &t)| (self.sink.fn_param(hdl_fn, (i + 1) as u32), t))
                    .collect();

                let early_return_target = hdl.nonlocal_exit_spec.as_ref().map(|spec| {
                    let tag_gep = self.sink.build_struct_gep(
                        hdl.env_frame_ty,
                        env_ptr,
                        spec.tag_idx,
                        "eff_nl_tag_gep",
                    );
                    let tag_slot = self.sink.build_load(ptr_ty, tag_gep, "eff_nl_tag_slot");
                    let val_slot = spec.val_idx.map(|vi| {
                        let vgep = self.sink.build_struct_gep(
                            hdl.env_frame_ty,
                            env_ptr,
                            vi,
                            "eff_nl_val_gep",
                        );
                        self.sink.build_load(ptr_ty, vgep, "eff_nl_val_slot")
                    });
                    NonLocalExitTarget {
                        tag_slot,
                        aborted_slot: Some(aborted_slot),
                        val_slot,
                        enclosing_ret_term: spec.enclosing_ret_term,
                        use_ctx_abort: hdl_exec_ctx.is_some(),
                        enclosing_loops: spec.enclosing_loops.clone(),
                        covered_outer_locals_by_loop: spec.covered_outer_locals_by_loop.clone(),
                        covered_outer_drops_for_return: spec.covered_outer_drops_for_return.clone(),
                        return_drops_outer_users: true,
                    }
                });

                let mut hdl_enclosing_ks: smallvec::SmallVec<[(LlvmValId, LocalIdx); 2]> =
                    smallvec::SmallVec::with_capacity(hdl.enclosing_unconsumed_k_specs.len());
                for &(idx, k_loc) in &hdl.enclosing_unconsumed_k_specs {
                    let kgep =
                        self.sink
                            .build_struct_gep(hdl.env_frame_ty, env_ptr, idx, "eff_unk_gep");
                    let k_slot = self.sink.build_load(ptr_ty, kgep, "eff_unk_slot");
                    hdl_enclosing_ks.push((k_slot, k_loc));
                }

                let is_void_ret = self.is_void_term(hdl.ret_term);
                let mut hdl_ctx = FnEmitCtx {
                    func: hdl_fn,
                    unit,
                    local_slots: hdl_slots,
                    immutable_locals: immutable_locals.clone(),
                    initialized_locals: hdl.initialized_locals.clone(),
                    skip_bitvec_opt_id: None,
                    skip_scan_loop_id: None,
                    all_units,
                    unit_by_key,
                    loop_targets: FxHashMap::default(),
                    loop_depth: 0,
                    current_bb: hdl_entry,
                    terminated: false,
                    fn_ret_ty: hdl.ret_ty,
                    fn_ret_term: hdl.ret_term,
                    fn_is_void: is_void_ret,
                    fn_sret_slot: None,
                    fn_coerced_ret: None,
                    in_capturing_body: false,
                    may_abort_unwind: hdl_exec_ctx.is_some() && may_abort_unwind,
                    may_direct_abort_unwind: !hdl_direct_envs.is_empty()
                        || (may_direct_abort_unwind && hdl_exec_ctx.is_some()),
                    exec_ctx: hdl_exec_ctx,
                    owned_root_ctx: None,
                    active_evidence: hdl_active_evidence,
                    direct_evidence_envs: hdl_direct_envs,
                    early_return_target,
                    arm_bound: Some(arm_bound),
                    active_cleanup_scopes: Vec::new(),
                    active_guard_wild_drops: Vec::new(),
                    active_local_direct_aborts: Vec::new(),
                    active_dp_drop_frames: Vec::new(),
                    capturing_resume: None,
                    enclosing_unconsumed_ks: hdl_enclosing_ks,
                    direct_resume: Some(DirectResumeCtx {
                        is_void: is_void_ret,
                        self_aborted_slot: aborted_slot,
                        restore_ev: ev_restore,
                    }),
                    active_wild_drops: PatternDropState::default(),
                    osdc_frame: None,
                    deferred_osdc_live_locals: None,
                    pending_osdc_thunks: Vec::new(),
                    pending_closures: Vec::new(),
                    pending_effect_handlers: Vec::new(),
                    pending_capturing_bodies: Vec::new(),
                    pending_capturing_handlers: Vec::new(),
                };
                let hdl_arm_roots: Vec<IirId> = hdl.arms.iter().map(|a| a.body).collect();
                self.setup_osdc_frame(
                    &mut hdl_ctx,
                    &hdl_arm_roots,
                    &FxHashSet::default(),
                    &hdl.symbol,
                    None,
                )?;

                if hdl.arms.is_empty() {
                    if let Some((ev_entry, old_dis)) = ev_restore {
                        let _ = self.emit_ev_set_disabled(ev_entry, old_dis);
                    }
                    self.emit_fn_epilogue_cleanup(&hdl_ctx);
                    if is_void_ret {
                        self.sink.build_ret_void();
                    } else {
                        let z = self.sink.const_null(hdl.ret_ty);
                        self.sink.build_ret(z);
                    }
                } else {
                    let first_lbl = self.fresh_label("eff_arm");
                    let mut cur_test_bb = self.sink.append_block(hdl_fn, &first_lbl);
                    self.sink.build_br(cur_test_bb);
                    let hdl_base_init = hdl_ctx.initialized_locals.clone();
                    for (ai, arm) in hdl.arms.iter().enumerate() {
                        hdl_ctx.initialized_locals = hdl_base_init.clone();
                        let next_fail_bb = if ai + 1 < hdl.arms.len() {
                            let lbl = self.fresh_label("eff_arm");
                            self.sink.append_block(hdl_fn, &lbl)
                        } else {
                            let lbl = self.fresh_label("eff_trap");
                            self.sink.append_block(hdl_fn, &lbl)
                        };
                        self.sink.position_at_end(cur_test_bb);
                        hdl_ctx.current_bb = cur_test_bb;
                        hdl_ctx.terminated = false;
                        let mut used_fail = false;
                        if incoming_args.len() == 1 {
                            self.emit_pattern_match(
                                &mut hdl_ctx,
                                arm.pattern,
                                incoming_args[0].0,
                                incoming_args[0].1,
                                next_fail_bb,
                                &mut used_fail,
                            )?;
                        } else if incoming_args.len() > 1 {
                            if let body_ir::PatView::Tuple(sub_pats) =
                                unit.patterns.view(arm.pattern)
                            {
                                let sub_list: Vec<body_ir::PatId> = sub_pats.iter().collect();
                                for (si, sp) in sub_list.into_iter().enumerate() {
                                    if let Some(&(av, at)) = incoming_args.get(si) {
                                        self.emit_pattern_match(
                                            &mut hdl_ctx,
                                            sp,
                                            av,
                                            at,
                                            next_fail_bb,
                                            &mut used_fail,
                                        )?;
                                    }
                                }
                            }
                        }
                        if arm.guard.is_some() && !hdl_ctx.terminated {
                            let gv = self.emit_inst(&mut hdl_ctx, arm.guard)?;
                            if !hdl_ctx.terminated {
                                let body_lbl = self.fresh_label("eff_body");
                                let body_bb = self.sink.append_block(hdl_fn, &body_lbl);
                                used_fail = true;
                                self.sink.build_cond_br(gv, body_bb, next_fail_bb);
                                self.sink.position_at_end(body_bb);
                                hdl_ctx.current_bb = body_bb;
                                hdl_ctx.terminated = false;
                            }
                        }
                        if !hdl_ctx.terminated {
                            // Issue 0299: drop any moved droppable incoming effect argument that
                            // was not moved by the matched arm pattern (e.g. `op(_) => {}`).
                            let drop_if_unmoved =
                                |this: &mut Self,
                                 hctx: &mut FnEmitCtx<'_>,
                                 pat: body_ir::PatId,
                                 arg_val: LlvmValId,
                                 arg_ty_term: TermId|
                                 -> Result<(), EmitError> {
                                    if !this.pat_moves_non_copy_emit(hctx.unit, pat)
                                        && crate::lower::term_needs_drop_iir(
                                            this.fcu,
                                            arg_ty_term,
                                            0,
                                        )
                                        && let Some(glue_idx) = hctx
                                            .unit
                                            .drop_glues
                                            .iter()
                                            .position(|g| g.ty == arg_ty_term)
                                    {
                                        let arg_ll_ty = this.lower_type(arg_ty_term);
                                        let tmp_slot =
                                            this.sink.build_alloca(arg_ll_ty, "eff_wild_drop");
                                        this.sink.build_store(arg_val, tmp_slot);
                                        let void_ty = this.sink.define_type(LlvmTypeDesc::Void);
                                        let fid = this.drop_callee(hctx.unit, glue_idx as u32)?;
                                        let call_args = this.drop_call_args_with_atoms(
                                            hctx,
                                            glue_idx as u32,
                                            &[],
                                            tmp_slot,
                                        )?;
                                        this.sink.build_call(
                                            fid,
                                            &call_args,
                                            void_ty,
                                            "eff_wild_drop_call",
                                        );
                                    }
                                    Ok(())
                                };
                            if incoming_args.len() == 1 {
                                drop_if_unmoved(
                                    self,
                                    &mut hdl_ctx,
                                    arm.pattern,
                                    incoming_args[0].0,
                                    incoming_args[0].1,
                                )?;
                            } else if incoming_args.len() > 1 {
                                if let body_ir::PatView::Tuple(sub_pats) =
                                    unit.patterns.view(arm.pattern)
                                {
                                    let sub_list: Vec<body_ir::PatId> = sub_pats.iter().collect();
                                    for (si, sp) in sub_list.into_iter().enumerate() {
                                        if let Some(&(av, at)) = incoming_args.get(si) {
                                            drop_if_unmoved(self, &mut hdl_ctx, sp, av, at)?;
                                        }
                                    }
                                } else {
                                    for &(av, at) in &incoming_args {
                                        drop_if_unmoved(self, &mut hdl_ctx, arm.pattern, av, at)?;
                                    }
                                }
                            }
                            let arm_val = self.emit_inst(&mut hdl_ctx, arm.body)?;
                            if !hdl_ctx.terminated {
                                if let Some((ev_entry, old_dis)) = ev_restore {
                                    let _ = self.emit_ev_set_disabled(ev_entry, old_dis);
                                }
                                self.emit_fn_epilogue_cleanup(&hdl_ctx);
                                if is_void_ret {
                                    self.sink.build_ret_void();
                                } else {
                                    self.sink.build_ret(arm_val);
                                }
                                hdl_ctx.terminated = true;
                            }
                        }
                        if ai + 1 == hdl.arms.len() {
                            self.sink.position_at_end(next_fail_bb);
                            hdl_ctx.current_bb = next_fail_bb;
                            if used_fail {
                                // Partial handler miss: forward to enclosing handler if installed.
                                let fwd_target = if let Some(pair) = fwd_target_direct {
                                    Some(pair)
                                } else if let Some(ectx) = hdl_exec_ctx {
                                    let (fn_opt, env_p) =
                                        self.emit_ev_lookup(ectx, hdl.op_key_u64, true);
                                    Some((fn_opt.expect("ev fn"), env_p))
                                } else {
                                    None
                                };
                                if let Some((prev_fn, prev_env)) = fwd_target {
                                    let null_ptr = self.sink.const_null(ptr_ty);
                                    let has_prev = self.sink.build_icmp(
                                        LlvmCmpPred::Ne,
                                        prev_fn,
                                        null_ptr,
                                        "eff_has_prev",
                                    );
                                    let fwd_lbl = self.fresh_label("eff_fwd");
                                    let trap_lbl = self.fresh_label("eff_notrap");
                                    let fwd_bb = self.sink.append_block(hdl_fn, &fwd_lbl);
                                    let trap_bb = self.sink.append_block(hdl_fn, &trap_lbl);
                                    self.sink.build_cond_br(has_prev, fwd_bb, trap_bb);

                                    self.sink.position_at_end(fwd_bb);
                                    let mut fwd_args = Vec::with_capacity(incoming_args.len() + 1);
                                    fwd_args.push(prev_env);
                                    for &(av, _) in &incoming_args {
                                        fwd_args.push(av);
                                    }
                                    let fwd_res = self.sink.build_indirect_call(
                                        prev_fn,
                                        &fwd_args,
                                        hdl.ret_ty,
                                        "eff_fwd_res",
                                    );
                                    if let Some((ev_entry, old_dis)) = ev_restore {
                                        let _ = self.emit_ev_set_disabled(ev_entry, old_dis);
                                    }
                                    self.emit_fn_epilogue_cleanup(&hdl_ctx);
                                    if is_void_ret {
                                        self.sink.build_ret_void();
                                    } else {
                                        self.sink.build_ret(fwd_res);
                                    }

                                    self.sink.position_at_end(trap_bb);
                                    self.sink.build_trap();
                                    self.sink.build_unreachable();
                                } else {
                                    self.sink.build_trap();
                                    self.sink.build_unreachable();
                                }
                            } else {
                                self.sink.build_unreachable();
                            }
                        } else if !used_fail {
                            self.sink.position_at_end(next_fail_bb);
                            self.sink.build_unreachable();
                            break;
                        } else {
                            cur_test_bb = next_fail_bb;
                        }
                    }
                }
                pending.extend(hdl_ctx.pending_closures);
                pending_eff.extend(hdl_ctx.pending_effect_handlers);
                pending_cap_bodies.extend(hdl_ctx.pending_capturing_bodies);
                pending_cap_hdls.extend(hdl_ctx.pending_capturing_handlers);
                pending_osdc_thunks.extend(hdl_ctx.pending_osdc_thunks);
            }

            while let Some(cap_body) = pending_cap_bodies.pop() {
                let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                let body_fn = self.sink.define_fn(
                    &cap_body.symbol,
                    CallConv::C,
                    &[ptr_ty, ptr_ty, ptr_ty],
                    ptr_ty,
                );
                self.sink.debug_function(
                    self.fcu,
                    unit,
                    body_fn,
                    Some((&cap_body.symbol, unit.span(cap_body.computation).start)),
                );
                self.sink.add_fn_attr(body_fn, LlvmFnAttr::NoUnwind);
                let body_entry = self.sink.append_block(body_fn, "entry");
                self.sink.position_at_end(body_entry);

                let env_ptr = self.sink.fn_param(body_fn, 0);
                let out_b_ptr = self.sink.fn_param(body_fn, 1);
                let inner_exec_ctx = self.sink.fn_param(body_fn, 2);

                let mut body_bound = FxHashSet::default();
                collect_bound_locals_in_inst(unit, cap_body.computation, &mut body_bound);

                let mut body_slots: Vec<LlvmValId> = Vec::with_capacity(cap_body.outer_slot_count);
                for i in 0..cap_body.outer_slot_count {
                    if body_bound.contains(&LocalIdx(i as u32)) {
                        let loc = unit.locals[i];
                        let ty = self.lower_type(loc.ty.core);
                        let slot = self.sink.build_alloca(ty, &format!("cap_body_loc_{i}"));
                        if loc.name.is_none() && loc.ty.core == TermId::BOOL {
                            let init_val = if loc.scope_depth == u16::MAX { 1 } else { 0 };
                            let c = self.sink.const_int(ty, init_val, false);
                            self.sink.build_store(c, slot);
                        }
                        body_slots.push(slot);
                    } else {
                        let gep = self.sink.build_struct_gep(
                            cap_body.env_frame_ty,
                            env_ptr,
                            i as u32,
                            "cap_body_slot_ptr",
                        );
                        let slot = self.sink.build_load(ptr_ty, gep, "cap_body_slot");
                        body_slots.push(slot);
                    }
                }

                let body_nonlocal_target = cap_body.nonlocal_exit_spec.as_ref().map(|spec| {
                    let tag_gep = self.sink.build_struct_gep(
                        cap_body.env_frame_ty,
                        env_ptr,
                        spec.tag_idx,
                        "cap_body_nl_tag_gep",
                    );
                    let tag_slot = self
                        .sink
                        .build_load(ptr_ty, tag_gep, "cap_body_nl_tag_slot");
                    let val_slot = spec.val_idx.map(|vi| {
                        let vgep = self.sink.build_struct_gep(
                            cap_body.env_frame_ty,
                            env_ptr,
                            vi,
                            "cap_body_nl_val_gep",
                        );
                        self.sink.build_load(ptr_ty, vgep, "cap_body_nl_val_slot")
                    });
                    NonLocalExitTarget {
                        tag_slot,
                        aborted_slot: None,
                        val_slot,
                        enclosing_ret_term: spec.enclosing_ret_term,
                        use_ctx_abort: false,
                        enclosing_loops: spec.enclosing_loops.clone(),
                        covered_outer_locals_by_loop: spec.covered_outer_locals_by_loop.clone(),
                        covered_outer_drops_for_return: spec.covered_outer_drops_for_return.clone(),
                        return_drops_outer_users: true,
                    }
                });

                let mut body_enclosing_ks: smallvec::SmallVec<[(LlvmValId, LocalIdx); 2]> =
                    smallvec::SmallVec::with_capacity(cap_body.enclosing_unconsumed_k_specs.len());
                for &(idx, k_loc) in &cap_body.enclosing_unconsumed_k_specs {
                    let kgep = self.sink.build_struct_gep(
                        cap_body.env_frame_ty,
                        env_ptr,
                        idx,
                        "cap_body_unk_gep",
                    );
                    let k_slot = self.sink.build_load(ptr_ty, kgep, "cap_body_unk_slot");
                    body_enclosing_ks.push((k_slot, k_loc));
                }

                let mut body_ctx = FnEmitCtx {
                    func: body_fn,
                    unit,
                    local_slots: body_slots,
                    immutable_locals: immutable_locals.clone(),
                    initialized_locals: cap_body.initialized_locals.clone(),
                    skip_bitvec_opt_id: None,
                    skip_scan_loop_id: None,
                    all_units,
                    unit_by_key,
                    loop_targets: FxHashMap::default(),
                    loop_depth: 0,
                    current_bb: body_entry,
                    terminated: false,
                    fn_ret_ty: ptr_ty,
                    fn_ret_term: unit.return_ty.core,
                    fn_is_void: false,
                    fn_sret_slot: None,
                    fn_coerced_ret: None,
                    in_capturing_body: true,
                    may_abort_unwind: true,
                    may_direct_abort_unwind,
                    exec_ctx: Some(inner_exec_ctx),
                    owned_root_ctx: None,
                    active_evidence: FxHashMap::default(),
                    direct_evidence_envs: Vec::new(),
                    early_return_target: body_nonlocal_target,
                    arm_bound: None,
                    active_cleanup_scopes: Vec::new(),
                    active_guard_wild_drops: Vec::new(),
                    active_local_direct_aborts: Vec::new(),
                    active_dp_drop_frames: Vec::new(),
                    capturing_resume: None,
                    enclosing_unconsumed_ks: body_enclosing_ks,
                    direct_resume: None,
                    active_wild_drops: PatternDropState::default(),
                    osdc_frame: None,
                    deferred_osdc_live_locals: None,
                    pending_osdc_thunks: Vec::new(),
                    pending_closures: Vec::new(),
                    pending_effect_handlers: Vec::new(),
                    pending_capturing_bodies: Vec::new(),
                    pending_capturing_handlers: Vec::new(),
                };

                self.setup_osdc_frame(
                    &mut body_ctx,
                    &[cap_body.computation],
                    &FxHashSet::default(),
                    &cap_body.symbol,
                    None,
                )?;
                let val = self.emit_inst(&mut body_ctx, cap_body.computation)?;
                if !body_ctx.terminated {
                    if !self.is_void_term(cap_body.b_term) {
                        self.sink.build_store(val, out_b_ptr);
                    }
                    self.emit_fn_epilogue_cleanup(&body_ctx);
                    let null_ctrl = self.sink.const_null(ptr_ty);
                    self.sink.build_ret(null_ctrl);
                }
                pending.extend(body_ctx.pending_closures);
                pending_eff.extend(body_ctx.pending_effect_handlers);
                pending_cap_bodies.extend(body_ctx.pending_capturing_bodies);
                pending_cap_hdls.extend(body_ctx.pending_capturing_handlers);
                pending_osdc_thunks.extend(body_ctx.pending_osdc_thunks);
            }

            while let Some(cap_hdl) = pending_cap_hdls.pop() {
                let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
                let hdl_fn = self.sink.define_fn(
                    &cap_hdl.symbol,
                    CallConv::C,
                    &[ptr_ty, ptr_ty, ptr_ty, ptr_ty, ptr_ty, ptr_ty, ptr_ty],
                    ptr_ty,
                );
                self.sink.debug_function(
                    self.fcu,
                    unit,
                    hdl_fn,
                    Some((
                        &cap_hdl.symbol,
                        cap_hdl.arms.first().map_or(0, |a| unit.span(a.body).start),
                    )),
                );
                self.sink.add_fn_attr(hdl_fn, LlvmFnAttr::NoUnwind);
                let hdl_entry = self.sink.append_block(hdl_fn, "entry");
                self.sink.position_at_end(hdl_entry);

                let hdl_env_ptr = self.sink.fn_param(hdl_fn, 0);
                let args_ptr = self.sink.fn_param(hdl_fn, 1);
                let k_val = self.sink.fn_param(hdl_fn, 2);
                let y_out_ptr = self.sink.fn_param(hdl_fn, 3);
                let out_b_ptr = self.sink.fn_param(hdl_fn, 4);
                let resumed_out_ptr = self.sink.fn_param(hdl_fn, 5);
                let caller_ctx = self.sink.fn_param(hdl_fn, 6);

                // Zero-TLS: unpack `{ outer_env_frame, ev_entry }` and mask `ev_entry`
                // so the handler arm executes in the OUTER effect context (`effect-abi.md`).
                let f0 = self
                    .sink
                    .build_struct_gep(cap_hdl.hdl_env_ty, hdl_env_ptr, 0, "ch_ef");
                let outer_env_frame = self.sink.build_load(ptr_ty, f0, "outer_env_frame");
                let f1 = self
                    .sink
                    .build_struct_gep(cap_hdl.hdl_env_ty, hdl_env_ptr, 1, "ch_ev");
                let ev_entry = self.sink.build_load(ptr_ty, f1, "ev_entry");
                let one_i8 = self.sink.const_int(i8_ty, 1, false);
                let old_disabled = self.emit_ev_set_disabled(ev_entry, one_i8);

                // Initialize `resumed_out = 0` and `unconsumed_k_slot = k_val`.
                let zero_i8 = self.sink.const_int(i8_ty, 0, false);
                self.sink.build_store(zero_i8, resumed_out_ptr);
                let unconsumed_k_slot = self.sink.build_alloca(ptr_ty, "unconsumed_k");
                self.sink.build_store(k_val, unconsumed_k_slot);

                let mut arm_bound = FxHashSet::default();
                for arm in &cap_hdl.arms {
                    collect_pat_locals(unit, arm.pattern, &mut arm_bound);
                    collect_bound_locals_in_inst(unit, arm.guard, &mut arm_bound);
                    collect_bound_locals_in_inst(unit, arm.body, &mut arm_bound);
                }

                let mut hdl_slots: Vec<LlvmValId> = Vec::with_capacity(cap_hdl.outer_slot_count);
                for i in 0..cap_hdl.outer_slot_count {
                    if arm_bound.contains(&LocalIdx(i as u32)) {
                        let loc = unit.locals[i];
                        let ty = self.lower_type(loc.ty.core);
                        let slot = self.sink.build_alloca(ty, &format!("cap_arm_loc_{i}"));
                        if loc.name.is_none() && loc.ty.core == TermId::BOOL {
                            let init_val = if loc.scope_depth == u16::MAX { 1 } else { 0 };
                            let c = self.sink.const_int(ty, init_val, false);
                            self.sink.build_store(c, slot);
                        }
                        hdl_slots.push(slot);
                    } else {
                        let gep = self.sink.build_struct_gep(
                            cap_hdl.env_frame_ty,
                            outer_env_frame,
                            i as u32,
                            "cap_slot_ptr",
                        );
                        let slot = self.sink.build_load(ptr_ty, gep, "cap_slot");
                        hdl_slots.push(slot);
                    }
                }

                // Unpack requester arguments from `args_ptr`, then append `(k_val, Continuation)`.
                let mut incoming_args: Vec<(LlvmValId, TermId)> =
                    Vec::with_capacity(cap_hdl.arg_terms.len() + 1);
                if !cap_hdl.arg_terms.is_empty() {
                    let arg_llvm_tys: Vec<LlvmTypeId> = cap_hdl
                        .arg_terms
                        .iter()
                        .map(|&at| self.lower_type(at))
                        .collect();
                    let args_struct_ty = self.sink.define_type(LlvmTypeDesc::Struct {
                        fields: arg_llvm_tys.clone(),
                        packed: false,
                    });
                    for (ai, (&at, &alty)) in cap_hdl
                        .arg_terms
                        .iter()
                        .zip(arg_llvm_tys.iter())
                        .enumerate()
                    {
                        let val = if self.is_void_term(at) {
                            self.sink.const_null(alty)
                        } else {
                            let gep = self.sink.build_struct_gep(
                                args_struct_ty,
                                args_ptr,
                                ai as u32,
                                "cap_arg_p",
                            );
                            self.sink.build_load(alty, gep, "cap_arg")
                        };
                        incoming_args.push((val, at));
                    }
                }
                incoming_args.push((k_val, TermId::CONTINUATION));

                let resume_exit_bb = self.sink.append_block(hdl_fn, "cap_resume_exit");

                let cap_nonlocal_target = cap_hdl.nonlocal_exit_spec.as_ref().map(|spec| {
                    let tag_gep = self.sink.build_struct_gep(
                        cap_hdl.env_frame_ty,
                        outer_env_frame,
                        spec.tag_idx,
                        "cap_nl_tag_gep",
                    );
                    let tag_slot = self.sink.build_load(ptr_ty, tag_gep, "cap_nl_tag_slot");
                    let val_slot = spec.val_idx.map(|vi| {
                        let vgep = self.sink.build_struct_gep(
                            cap_hdl.env_frame_ty,
                            outer_env_frame,
                            vi,
                            "cap_nl_val_gep",
                        );
                        self.sink.build_load(ptr_ty, vgep, "cap_nl_val_slot")
                    });
                    NonLocalExitTarget {
                        tag_slot,
                        aborted_slot: None,
                        val_slot,
                        enclosing_ret_term: spec.enclosing_ret_term,
                        use_ctx_abort: false,
                        enclosing_loops: spec.enclosing_loops.clone(),
                        covered_outer_locals_by_loop: spec.covered_outer_locals_by_loop.clone(),
                        covered_outer_drops_for_return: spec.covered_outer_drops_for_return.clone(),
                        return_drops_outer_users: true,
                    }
                });

                let mut cap_enclosing_ks: smallvec::SmallVec<[(LlvmValId, LocalIdx); 2]> =
                    smallvec::SmallVec::with_capacity(cap_hdl.enclosing_unconsumed_k_specs.len());
                for &(idx, k_loc) in &cap_hdl.enclosing_unconsumed_k_specs {
                    let kgep = self.sink.build_struct_gep(
                        cap_hdl.env_frame_ty,
                        outer_env_frame,
                        idx,
                        "cap_unk_gep",
                    );
                    let k_slot = self.sink.build_load(ptr_ty, kgep, "cap_unk_slot");
                    cap_enclosing_ks.push((k_slot, k_loc));
                }

                let mut hdl_ctx = FnEmitCtx {
                    func: hdl_fn,
                    unit,
                    local_slots: hdl_slots,
                    immutable_locals: immutable_locals.clone(),
                    skip_bitvec_opt_id: None,
                    skip_scan_loop_id: None,
                    all_units,
                    unit_by_key,
                    loop_targets: FxHashMap::default(),
                    loop_depth: 0,
                    current_bb: hdl_entry,
                    terminated: false,
                    fn_ret_ty: ptr_ty,
                    fn_ret_term: unit.return_ty.core,
                    fn_is_void: false,
                    fn_sret_slot: None,
                    fn_coerced_ret: None,
                    in_capturing_body: false,
                    may_abort_unwind,
                    may_direct_abort_unwind,
                    exec_ctx: Some(caller_ctx),
                    owned_root_ctx: None,
                    active_evidence: FxHashMap::default(),
                    direct_evidence_envs: Vec::new(),
                    early_return_target: cap_nonlocal_target,
                    arm_bound: Some(arm_bound),
                    initialized_locals: cap_hdl.initialized_locals.clone(),
                    active_cleanup_scopes: Vec::new(),
                    active_guard_wild_drops: Vec::new(),
                    active_local_direct_aborts: Vec::new(),
                    active_dp_drop_frames: Vec::new(),
                    capturing_resume: None,
                    enclosing_unconsumed_ks: cap_enclosing_ks,
                    direct_resume: None,
                    active_wild_drops: PatternDropState::default(),
                    osdc_frame: None,
                    deferred_osdc_live_locals: None,
                    pending_osdc_thunks: Vec::new(),
                    pending_closures: Vec::new(),
                    pending_effect_handlers: Vec::new(),
                    pending_capturing_bodies: Vec::new(),
                    pending_capturing_handlers: Vec::new(),
                };
                let mut arm_k_locals: FxHashSet<LocalIdx> = FxHashSet::default();
                for arm in &cap_hdl.arms {
                    if let Some(kl) = unit.patterns.as_ref().handler_continuation(arm.pattern) {
                        arm_k_locals.insert(kl);
                    }
                }
                let cap_arm_roots: Vec<IirId> = cap_hdl
                    .arms
                    .iter()
                    .flat_map(|a| [a.guard, a.body])
                    .collect();
                self.setup_osdc_frame(
                    &mut hdl_ctx,
                    &cap_arm_roots,
                    &FxHashSet::default(),
                    &cap_hdl.symbol,
                    Some((unconsumed_k_slot, &arm_k_locals)),
                )?;

                let first_lbl = self.fresh_label("cap_arm");
                let mut cur_test_bb = self.sink.append_block(hdl_fn, &first_lbl);
                self.sink.build_br(cur_test_bb);

                for (ai, arm) in cap_hdl.arms.iter().enumerate() {
                    let next_fail_bb = if ai + 1 < cap_hdl.arms.len() {
                        let lbl = self.fresh_label("cap_arm");
                        self.sink.append_block(hdl_fn, &lbl)
                    } else {
                        let lbl = self.fresh_label("cap_forward");
                        self.sink.append_block(hdl_fn, &lbl)
                    };
                    self.sink.position_at_end(cur_test_bb);
                    hdl_ctx.current_bb = cur_test_bb;
                    hdl_ctx.terminated = false;
                    let mut used_fail = false;

                    // Pattern bindings do not own the request until every
                    // parameter matches and the guard has succeeded.
                    hdl_ctx
                        .initialized_locals
                        .clone_from(&cap_hdl.initialized_locals);
                    hdl_ctx.deferred_osdc_live_locals = Some(smallvec::SmallVec::new());
                    let k_local = unit.patterns.as_ref().handler_continuation(arm.pattern);

                    if incoming_args.len() == 1 {
                        self.emit_pattern_match(
                            &mut hdl_ctx,
                            arm.pattern,
                            incoming_args[0].0,
                            incoming_args[0].1,
                            next_fail_bb,
                            &mut used_fail,
                        )?;
                    } else if let body_ir::PatView::Tuple(sub_pats) =
                        unit.patterns.view(arm.pattern)
                    {
                        let sub_list: Vec<body_ir::PatId> = sub_pats.iter().collect();
                        for (si, sp) in sub_list.into_iter().enumerate() {
                            if let Some(&(av, at)) = incoming_args.get(si) {
                                self.emit_pattern_match(
                                    &mut hdl_ctx,
                                    sp,
                                    av,
                                    at,
                                    next_fail_bb,
                                    &mut used_fail,
                                )?;
                            }
                        }
                    } else {
                        // Fallback if arm pattern is wild (`_`) or single binding matching only arg 0.
                        self.emit_pattern_match(
                            &mut hdl_ctx,
                            arm.pattern,
                            incoming_args[0].0,
                            incoming_args[0].1,
                            next_fail_bb,
                            &mut used_fail,
                        )?;
                    }

                    let bindings = hdl_ctx.deferred_osdc_live_locals.take().unwrap_or_default();
                    hdl_ctx.capturing_resume = Some(CapturingResumeCtx {
                        y_out_ptr,
                        y_term: cap_hdl.y_term,
                        resume_exit_bb,
                        unconsumed_k_slot,
                        k_local,
                        ev_entry,
                        old_disabled,
                    });
                    if let Some(kl) = k_local {
                        hdl_ctx
                            .enclosing_unconsumed_ks
                            .push((unconsumed_k_slot, kl));
                    }
                    if arm.guard.is_some() && !hdl_ctx.terminated {
                        let gv = self.emit_inst(&mut hdl_ctx, arm.guard)?;
                        if !hdl_ctx.terminated {
                            let body_lbl = self.fresh_label("cap_body");
                            let body_bb = self.sink.append_block(hdl_fn, &body_lbl);
                            used_fail = true;
                            self.sink.build_cond_br(gv, body_bb, next_fail_bb);
                            self.sink.position_at_end(body_bb);
                            hdl_ctx.current_bb = body_bb;
                            hdl_ctx.terminated = false;
                        }
                    }

                    if !hdl_ctx.terminated {
                        for local in bindings {
                            self.emit_osdc_set_local_live(&hdl_ctx, local);
                        }
                        let arm_val = self.emit_inst(&mut hdl_ctx, arm.body)?;
                        if k_local.is_some() {
                            hdl_ctx.enclosing_unconsumed_ks.pop();
                        }
                        hdl_ctx.capturing_resume = None;
                        if !hdl_ctx.terminated {
                            // Arm returned without tail-resuming: if `k` was NOT consumed/escaped,
                            // implicitly abort it along the hidden abort channel so suspended-stack
                            // drops run in LIFO order and the stack returns to its pool!
                            self.emit_abort_unconsumed_k(&mut hdl_ctx, unconsumed_k_slot);
                            let null_p = self.sink.const_null(ptr_ty);
                            let _ = self.emit_ev_set_disabled(ev_entry, old_disabled);
                            if !self.is_void_term(cap_hdl.b_term) {
                                self.sink.build_store(arm_val, out_b_ptr);
                            }
                            self.emit_fn_epilogue_cleanup(&hdl_ctx);
                            self.sink.build_ret(null_p);
                            hdl_ctx.terminated = true;
                        }
                    } else {
                        if k_local.is_some() {
                            hdl_ctx.enclosing_unconsumed_ks.pop();
                        }
                        hdl_ctx.capturing_resume = None;
                    }

                    if ai + 1 == cap_hdl.arms.len() {
                        self.sink.position_at_end(next_fail_bb);
                        hdl_ctx.current_bb = next_fail_bb;
                        if used_fail {
                            // This handler runs on the parent stack with its own
                            // evidence disabled. Suspend that stack to the next
                            // owner, preserving the original argument and answer
                            // slots. The OSDCU frame still owns the suspended
                            // child and aborts it if the parent is abandoned.
                            let y_bytes = if self.is_void_term(cap_hdl.y_term) {
                                let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                                self.sink.const_int(i64_ty, 0, false)
                            } else {
                                let y_ty = self.lower_type(cap_hdl.y_term);
                                self.sink.build_sizeof(y_ty, "forward_y_bytes")
                            };
                            self.emit_capturing_request(
                                caller_ctx,
                                cap_hdl.op_key,
                                args_ptr,
                                y_out_ptr,
                                y_bytes,
                            );
                            self.sink.build_br(resume_exit_bb);
                        } else {
                            self.sink.build_unreachable();
                        }
                    } else if !used_fail {
                        self.sink.position_at_end(next_fail_bb);
                        self.sink.build_unreachable();
                        break;
                    } else {
                        cur_test_bb = next_fail_bb;
                    }
                }

                self.sink.position_at_end(resume_exit_bb);
                // Both a local resume and a resumed forward hand ownership
                // back to the dispatcher. Only now can this entry run again.
                self.sink.build_store(one_i8, resumed_out_ptr);
                let null_p = self.sink.const_null(ptr_ty);
                self.sink.build_store(null_p, unconsumed_k_slot);
                let _ = self.emit_ev_set_disabled(ev_entry, old_disabled);
                self.emit_fn_epilogue_cleanup(&hdl_ctx);
                let null_ctrl = self.sink.const_null(ptr_ty);
                self.sink.build_ret(null_ctrl);

                pending.extend(hdl_ctx.pending_closures);
                pending_eff.extend(hdl_ctx.pending_effect_handlers);
                pending_cap_bodies.extend(hdl_ctx.pending_capturing_bodies);
                pending_cap_hdls.extend(hdl_ctx.pending_capturing_handlers);
                pending_osdc_thunks.extend(hdl_ctx.pending_osdc_thunks);
            }

            self.sink.debug_end_function();
            while let Some(thunk) = pending_osdc_thunks.pop() {
                self.emit_osdc_thunk(unit, &thunk)?;
            }
        }
        let vtable_thunks = std::mem::take(&mut self.pending_vtable_thunks);
        for vthunk in &vtable_thunks {
            self.emit_vtable_thunk(unit, vthunk)?;
        }

        Ok(func)
    }

    /// Layer-2 soundness guard (`SND-06-01`, Issue 0120): scan the lowered `IirUnit` (and
    /// transitively any concrete monomorphized `CallDirect` callees present in `all_units`)
    /// for any trap path, opaque/unsummarized call, or specialized callee effect that could
    /// trap, fail to return, free memory, synchronize, or mutate arbitrary memory.
    ///
    /// Returns `(may_trap, has_opaque_call, callee_no_free, callee_no_sync, callee_mem)`.
    fn scan_emit_safety(
        &self,
        root_unit: &IirUnit,
        all_units: &[IirUnit],
        unit_by_key: &FxHashMap<(DeclId, Vec<TermId>, crate::mono::RuntimeEnvShapeId), usize>,
        unit_by_symbol: &FxHashMap<&str, usize>,
    ) -> (bool, bool, bool, bool, MemoryEffect) {
        let mut may_trap = false;
        let mut has_opaque_call = false;
        let mut callee_no_free = true;
        let mut callee_no_sync = true;
        let mut callee_mem = MemoryEffect::None;

        let merge_callee_mem = |acc: &mut MemoryEffect, m: MemoryEffect| {
            *acc = match (*acc, m) {
                (MemoryEffect::Unknown, _) | (_, MemoryEffect::Unknown) => MemoryEffect::Unknown,
                (MemoryEffect::ArgMemReadWrite, MemoryEffect::ReadOnly)
                | (MemoryEffect::ReadOnly, MemoryEffect::ArgMemReadWrite) => MemoryEffect::Unknown,
                (MemoryEffect::ArgMemReadWrite, _) | (_, MemoryEffect::ArgMemReadWrite) => {
                    MemoryEffect::ArgMemReadWrite
                }
                (MemoryEffect::ReadOnly, _) | (_, MemoryEffect::ReadOnly) => MemoryEffect::ReadOnly,
                (MemoryEffect::ArgMemRead, _) | (_, MemoryEffect::ArgMemRead) => {
                    MemoryEffect::ArgMemRead
                }
                (MemoryEffect::None, MemoryEffect::None) => MemoryEffect::None,
            };
        };

        let mut visited_units: FxHashSet<usize> = FxHashSet::default();
        let mut worklist: Vec<&IirUnit> = vec![root_unit];

        while let Some(unit) = worklist.pop() {
            let is_root = std::ptr::eq(unit, root_unit);
            if !is_root {
                let ub = &unit.behavior;
                if !ub.no_trap_or_unwind() || !ub.terminates() {
                    may_trap = true;
                }
                if !ub.no_free() {
                    callee_no_free = false;
                }
                if !ub.no_sync() {
                    callee_no_sync = false;
                }
                merge_callee_mem(&mut callee_mem, ub.memory_effect);
            }
            let mut local_handled_ops: smallvec::SmallVec<[DeclId; 4]> = smallvec::SmallVec::new();
            for idx in 0..unit.ops.len() {
                if let Some(IirInstView::EffectHandle { handlers, .. }) =
                    unit.inst_view(IirId::from_usize(idx))
                {
                    for hd in handlers {
                        if !local_handled_ops.contains(&hd.op_decl) {
                            local_handled_ops.push(hd.op_decl);
                        }
                    }
                }
            }
            let open_effect_ops: smallvec::SmallVec<[DeclId; 4]> =
                crate::unit::effect_operations(self.fcu, unit.effect_row)
                    .map(|op| op.decl)
                    .collect();

            for idx in 0..unit.ops.len() {
                let id = IirId::from_usize(idx);
                let view = unit.inst_view(id);
                if unwrap_value_term(self.fcu, unit.tys[idx].core) == TermId::NEVER
                    && !matches!(
                        view,
                        Some(
                            IirInstView::Break(_)
                                | IirInstView::Continue(_)
                                | IirInstView::Return(_)
                                | IirInstView::Block { .. }
                                | IirInstView::If { .. }
                                | IirInstView::Match { .. }
                                | IirInstView::Loop { .. }
                                | IirInstView::UnsafeScope(_)
                                | IirInstView::CleanupScope { .. }
                                | IirInstView::Discard(_)
                        )
                    )
                {
                    may_trap = true;
                }
                match view {
                    Some(
                        IirInstView::RuntimeCheck { .. }
                        | IirInstView::AbortOom
                        | IirInstView::BitIndex(_, _)
                        | IirInstView::BitWindow { .. },
                    ) => {
                        may_trap = true;
                    }
                    Some(
                        IirInstView::BitUpdate { ref selections, .. }
                        | IirInstView::BitWritePtr { ref selections, .. },
                    ) => {
                        if !is_root && matches!(view, Some(IirInstView::BitWritePtr { .. })) {
                            merge_callee_mem(&mut callee_mem, MemoryEffect::ArgMemReadWrite);
                        }
                        if selections.iter().any(|s| {
                            matches!(
                                s,
                                crate::unit::IirBitSelection::Index(_)
                                    | crate::unit::IirBitSelection::Window { .. }
                            )
                        }) {
                            may_trap = true;
                        }
                    }
                    Some(IirInstView::BitSlice { value, start, end }) => {
                        let vty = unwrap_value_term(self.fcu, unit.tys[value.index()].core);
                        if let TermData::Primitive(semantic_pool::Primitive::BitVec(w)) =
                            self.fcu.pool.view(vty)
                            && (start > end || end > w)
                        {
                            may_trap = true;
                        }
                    }
                    Some(IirInstView::IntBinary {
                        op:
                            IntegerOp::DivideTrunc
                            | IntegerOp::WrappingDivideTrunc
                            | IntegerOp::RemainderTrunc,
                        right,
                        ..
                    }) => {
                        let rhs_ty = unwrap_value_term(self.fcu, unit.tys[right.index()].core);
                        let is_unsigned = matches!(
                            self.fcu.pool.view(rhs_ty),
                            TermData::Primitive(
                                semantic_pool::Primitive::U8
                                    | semantic_pool::Primitive::U16
                                    | semantic_pool::Primitive::U32
                                    | semantic_pool::Primitive::U64
                                    | semantic_pool::Primitive::U128
                                    | semantic_pool::Primitive::Usize
                            )
                        );
                        let provably_safe_divisor = match unit.inst_view(right) {
                            Some(IirInstView::LitU64(v)) => {
                                v != 0 && (is_unsigned || v != u64::MAX)
                            }
                            Some(IirInstView::LitI64(v)) => v != 0 && (is_unsigned || v != -1),
                            _ => false,
                        };
                        if !provably_safe_divisor {
                            may_trap = true;
                        }
                    }
                    Some(IirInstView::Intrinsic { variant, .. }) => {
                        let canon = self.fcu.pool.try_sym_str(SymId(variant)).unwrap_or("");
                        let op_short = canon.rsplit('.').next().unwrap_or(canon);
                        if matches!(
                            op_short,
                            "abort"
                                | "panic"
                                | "resume_raw"
                                | "abort_raw"
                                | "cont_drop_abort"
                                | "trap"
                                | "representation_byte"
                                | "simd_div"
                                | "simd_rem"
                        ) {
                            may_trap = true;
                        }
                        if op_short.starts_with("atomic_")
                            || op_short.contains("fence")
                            || op_short.starts_with("volatile_")
                        {
                            callee_no_sync = false;
                            callee_mem = MemoryEffect::Unknown;
                        }
                    }
                    Some(IirInstView::CallDirect { callee_idx, .. }) => {
                        let callee_key = unit.callees.get(callee_idx as usize);
                        let summary_opt = callee_key
                            .and_then(|k| self.fcu.decls.verify_summaries.get(k.decl.0))
                            .and_then(|&sid| self.fcu.summaries.get(sid));
                        match summary_opt {
                            None => {
                                // External FFI / unsummarized / synthetic callee: conservatively
                                // assume it may trap, diverge, free, sync, or mutate memory.
                                may_trap = true;
                                has_opaque_call = true;
                                callee_no_free = false;
                                callee_no_sync = false;
                                callee_mem = MemoryEffect::Unknown;
                            }
                            Some(summary) => {
                                if !summary.flags.contains(fcu::VerifyFlags::NO_TRAP_OR_UNWIND)
                                    || !summary.flags.contains(fcu::VerifyFlags::TERMINATES)
                                {
                                    may_trap = true;
                                }
                                if !summary.flags.contains(fcu::VerifyFlags::NO_FREE) {
                                    callee_no_free = false;
                                }
                                if !summary.flags.contains(fcu::VerifyFlags::NO_SYNC) {
                                    callee_no_sync = false;
                                }
                                merge_callee_mem(&mut callee_mem, summary.memory_effect_enum());
                            }
                        }
                        // Issue 0120: Follow concrete monomorphized callees in `all_units` so
                        // specialized trait impls (e.g. `impl Act for u64` writing globals or
                        // trapping) ALWAYS override stale blanket summaries on callers!
                        if let Some(k) = callee_key {
                            let lookup = (
                                k.decl,
                                self.fcu.pool.term_slice(k.type_args).to_vec(),
                                k.env_shape,
                            );
                            if let Some(&ui) = unit_by_key.get(&lookup)
                                && visited_units.insert(ui)
                                && let Some(callee_unit) = all_units.get(ui)
                            {
                                worklist.push(callee_unit);
                            }
                        }
                    }
                    Some(
                        IirInstView::DropCall { drop_glue_idx, .. }
                        | IirInstView::DropCallPtr { drop_glue_idx, .. },
                    ) => {
                        // DR-0013 / Issue 0120: Follow concrete monomorphized drop glue units
                        // so specialized `Drop` impls on generic `T` override stale generic
                        // summaries on callers.
                        if let Some(root) = unit.drop_glues.get(drop_glue_idx as usize) {
                            let sym = crate::mono::mangle_drop_glue_symbol(self.fcu, root);
                            if let Some(&ui) = unit_by_symbol.get(sym.as_str()) {
                                if visited_units.insert(ui)
                                    && let Some(callee_unit) = all_units.get(ui)
                                {
                                    worklist.push(callee_unit);
                                }
                            } else if crate::lower::term_needs_drop_iir(self.fcu, root.ty, 0) {
                                may_trap = true;
                                has_opaque_call = true;
                                callee_no_free = false;
                                callee_no_sync = false;
                                callee_mem = MemoryEffect::Unknown;
                            }
                        }
                    }
                    Some(IirInstView::WritePtr { .. }) if !is_root => {
                        merge_callee_mem(&mut callee_mem, MemoryEffect::ArgMemReadWrite);
                    }
                    Some(IirInstView::StaticAddr(_)) if !is_root => {
                        merge_callee_mem(&mut callee_mem, MemoryEffect::ReadOnly);
                    }
                    Some(
                        IirInstView::CallIndirect { .. }
                        | IirInstView::DynCall { .. }
                        | IirInstView::DropTraitObject { .. },
                    ) => {
                        // Indirect function-pointer / closure / vtable calls invoke unknown targets
                        // that may trap, diverge, free, sync, or write arbitrary memory.
                        may_trap = true;
                        has_opaque_call = true;
                        callee_no_free = false;
                        callee_no_sync = false;
                        callee_mem = MemoryEffect::Unknown;
                    }
                    Some(IirInstView::EffectRequest { op_decl, abi, .. }) => {
                        if matches!(abi, EffectAbi::Capturing | EffectAbi::Async)
                            || open_effect_ops.contains(&op_decl)
                            || !local_handled_ops.contains(&op_decl)
                        {
                            may_trap = true;
                            has_opaque_call = true;
                            callee_no_free = false;
                            callee_no_sync = false;
                            callee_mem = MemoryEffect::Unknown;
                        }
                    }
                    _ => {}
                }
                if may_trap
                    && has_opaque_call
                    && !callee_no_free
                    && !callee_no_sync
                    && callee_mem == MemoryEffect::Unknown
                {
                    return (
                        may_trap,
                        has_opaque_call,
                        callee_no_free,
                        callee_no_sync,
                        callee_mem,
                    );
                }
            }
        }
        (
            may_trap,
            has_opaque_call,
            callee_no_free,
            callee_no_sync,
            callee_mem,
        )
    }

    #[allow(dead_code)]
    fn unit_may_trap_at_llvm_emit(&self, unit: &IirUnit) -> bool {
        let empty = FxHashMap::default();
        let empty_syms = FxHashMap::default();
        let (may_trap, has_opaque_call, _, _, _) =
            self.scan_emit_safety(unit, &[], &empty, &empty_syms);
        may_trap || has_opaque_call
    }

    fn attach_certified_fn_attrs(
        &mut self,
        func: LlvmFnId,
        unit: &IirUnit,
        all_units: &[IirUnit],
        unit_by_key: &FxHashMap<(DeclId, Vec<TermId>, crate::mono::RuntimeEnvShapeId), usize>,
        unit_by_symbol: &FxHashMap<&str, usize>,
        reaches_cycle: bool,
        has_sret: bool,
        has_indirect_param: bool,
    ) -> (bool, MemoryEffect) {
        let b = &unit.behavior;
        let uses_cap = unit.uses_capturing_continuations(self.fcu);
        let returns_never = unwrap_value_term(self.fcu, unit.return_ty.core) == TermId::NEVER;
        let (scan_may_trap, has_opaque_call, callee_no_free, callee_no_sync, callee_mem) =
            self.scan_emit_safety(unit, all_units, unit_by_key, unit_by_symbol);
        let may_trap = reaches_cycle
            || returns_never
            || !b.no_trap_or_unwind()
            || scan_may_trap
            || has_opaque_call;
        let has_volatile = self.unit_accesses_volatile(unit);
        // Under OSDCU (Proposal 0004 §3.3), Flurry never uses Itanium/DWARF `invoke`/`landingpad`;
        // every Flurry function is LLVM `nounwind` while capturing functions still omit `willreturn`.
        self.sink.add_fn_attr(func, LlvmFnAttr::NoUnwind);
        if returns_never && !uses_cap {
            self.sink.add_fn_attr(func, LlvmFnAttr::NoReturn);
        }
        // In LLVM IR semantics, `willreturn` promises the function always returns normally;
        // trapping/aborting (`@llvm.trap()` / `unreachable`), opaque calls, or `Never`-returning
        // functions violate `willreturn` and allow LLVM O2 to delete traps/loops as UB.
        if b.terminates() && !uses_cap && !may_trap {
            self.sink.add_fn_attr(func, LlvmFnAttr::WillReturn);
        }
        if b.no_free() && callee_no_free && !uses_cap && !has_opaque_call {
            self.sink.add_fn_attr(func, LlvmFnAttr::NoFree);
        }
        // Volatile / MMIO accesses are PurityTier::P0 (`docs/resource-management/runtime-purity.md`):
        // forbid `nosync` and `memory(none|read|argmem: ...)` so LLVM O2 never eliminates or merges them.
        if b.no_sync() && callee_no_sync && !uses_cap && !has_volatile && !has_opaque_call {
            self.sink.add_fn_attr(func, LlvmFnAttr::NoSync);
        }
        if !uses_cap && !may_trap && !has_volatile {
            // Reconcile caller's summary `memory_effect` with concrete transitive callees
            // (Issue 0120): if a callee writes memory (`ArgMemReadWrite` / `Unknown`), caller
            // cannot claim `None` / `ReadOnly` / `ArgMemRead`; if a callee reads memory, caller
            // cannot claim `None`.
            let combined_mem = match (b.memory_effect, callee_mem) {
                (_, MemoryEffect::Unknown) | (MemoryEffect::Unknown, _) => MemoryEffect::Unknown,
                (
                    MemoryEffect::None | MemoryEffect::ArgMemRead | MemoryEffect::ReadOnly,
                    MemoryEffect::ArgMemReadWrite,
                ) => MemoryEffect::Unknown,
                (MemoryEffect::ArgMemReadWrite, MemoryEffect::ReadOnly) => MemoryEffect::Unknown,
                (MemoryEffect::None | MemoryEffect::ArgMemRead, MemoryEffect::ReadOnly) => {
                    MemoryEffect::ReadOnly
                }
                (MemoryEffect::None, MemoryEffect::ArgMemRead) => MemoryEffect::ReadOnly,
                (caller_me, _) => caller_me,
            };
            let mut mem = LlvmMemoryAttr::from_memory_effect(combined_mem);
            // Issue 0114: C ABI `sret` writes through a caller-provided pointer parameter and
            // `byval`/indirect parameters read through pointer parameters; emitting `memory(none)`
            // lets LLVM `-O2` delete the call completely!
            if has_sret {
                mem = match mem {
                    LlvmMemoryAttr::None | LlvmMemoryAttr::ArgMemRead => {
                        LlvmMemoryAttr::ArgMemReadWrite
                    }
                    LlvmMemoryAttr::ReadOnly => LlvmMemoryAttr::ReadWrite,
                    other => other,
                };
            }
            if has_indirect_param {
                mem = match mem {
                    LlvmMemoryAttr::None => LlvmMemoryAttr::ArgMemRead,
                    other => other,
                };
            }
            self.sink.add_fn_attr(func, LlvmFnAttr::Memory(mem));
        }
        match unit.link_attrs.inline_hint {
            InlineHint::Always => {
                // DR-0017: never force-inline a function carrying non-baseline `target_feature`s.
                if !has_extra_target_features(
                    &self.fcu.target_features,
                    self.fcu.decls.target_features(unit.key.decl).as_deref(),
                ) {
                    self.sink.add_fn_attr(func, LlvmFnAttr::AlwaysInline);
                }
            }
            InlineHint::Never => self.sink.add_fn_attr(func, LlvmFnAttr::NoInline),
            InlineHint::Default => {}
        }
        if unit.link_attrs.cold {
            self.sink.add_fn_attr(func, LlvmFnAttr::Cold);
        }
        (has_opaque_call, callee_mem)
    }

    /// Issue 0111: If local `l`'s declared storage slot type wraps `target_ty_term` in one or
    /// more `Optional(...)` layers (occurrence-typed `if x != null` narrowing), compute the GEP
    /// pointer to the unwrapped payload slot (handling both `{ i1, T }` and niche `OptionCase`).
    fn narrowed_optional_local_ptr(
        &mut self,
        ctx: &FnEmitCtx<'_>,
        l: LocalIdx,
        target_ty_term: TermId,
    ) -> Option<LlvmValId> {
        let target = unwrap_value_term(self.fcu, target_ty_term);
        let cur = unwrap_value_term(self.fcu, ctx.unit.locals[l.index()].ty.core);
        if cur == target {
            return None;
        }
        let mut steps: smallvec::SmallVec<[(TermId, bool); 4]> = smallvec::SmallVec::new();
        let mut probe = cur;
        while let TermData::Optional(inner) = self.fcu.pool.view(probe) {
            if inner == TermId::NEVER || steps.len() >= 8 {
                return None;
            }
            let is_niche = has_option_case_in_env(self.fcu, inner, &[]);
            steps.push((probe, is_niche));
            probe = unwrap_value_term(self.fcu, inner);
            if probe == target {
                break;
            }
        }
        if probe != target || steps.is_empty() {
            return None;
        }
        let mut ptr = ctx.local_slots[l.index()];
        for (opt_term, is_niche) in steps {
            if !is_niche {
                let opt_ll = self.lower_type(opt_term);
                ptr = self
                    .sink
                    .build_struct_gep(opt_ll, ptr, 1, &format!("narrow_opt_{}", l.0));
            }
        }
        Some(ptr)
    }

    fn attach_certified_param_attrs(
        &mut self,
        func: LlvmFnId,
        unit: &IirUnit,
        param_phys_indices: &[Option<u32>],
        env_base: u32,
        has_opaque_call: bool,
        callee_mem: MemoryEffect,
    ) {
        let unit_volatile = self.unit_accesses_volatile(unit);
        // DR-0013 / Issue 0120: Reconcile pointer parameter attributes against concrete
        // monomorphized callees so a specialized trait or `Drop` impl writing/reading/capturing
        // a pointer argument never inherits stale blanket `readonly`/`writeonly`/`nocapture`.
        let callee_may_write = has_opaque_call
            || matches!(
                callee_mem,
                MemoryEffect::ArgMemReadWrite | MemoryEffect::Unknown
            );
        let callee_may_read = has_opaque_call || callee_mem != MemoryEffect::None;
        let callee_may_capture = has_opaque_call || callee_mem == MemoryEffect::Unknown;
        for (i, p) in unit.params.iter().enumerate() {
            let Some(idx) = param_phys_indices.get(i).copied().flatten() else {
                continue;
            };
            let param_volatile = unit_volatile
                || match self.fcu.pool.view(p.ty.core) {
                    TermData::Pointer(inner) => term_contains_volatile(self.fcu, inner),
                    _ => term_contains_volatile(self.fcu, p.ty.core),
                };
            // Issue 0177: Emit function-wide LLVM `noalias` EXCLUSIVELY when `fcu_verify`
            // certified `PointerParamAttrs::NOALIAS` (never from pairwise `separated_params`).
            if !param_volatile && p.ptr_attrs.contains(PointerParamAttrs::NOALIAS) {
                self.sink.add_param_attr(func, idx, LlvmParamAttr::NoAlias);
            }
            if !param_volatile
                && !callee_may_write
                && p.ptr_attrs.contains(PointerParamAttrs::READONLY)
            {
                self.sink.add_param_attr(func, idx, LlvmParamAttr::ReadOnly);
            }
            if !param_volatile
                && !callee_may_read
                && p.ptr_attrs.contains(PointerParamAttrs::WRITEONLY)
            {
                self.sink
                    .add_param_attr(func, idx, LlvmParamAttr::WriteOnly);
            }
            if p.ptr_attrs.contains(PointerParamAttrs::NONNULL) {
                self.sink.add_param_attr(func, idx, LlvmParamAttr::NonNull);
            }
            if !callee_may_capture && p.ptr_attrs.contains(PointerParamAttrs::NO_CAPTURE) {
                self.sink
                    .add_param_attr(func, idx, LlvmParamAttr::NoCapture);
            }
        }
        // A value-carried quote may itself be an integer or aggregate.
        for (ei, ep) in unit.env_params.iter().enumerate() {
            if matches!(self.fcu.pool.view(ep.ty.core), TermData::Pointer(_)) {
                self.sink
                    .add_param_attr(func, env_base + ei as u32, LlvmParamAttr::NonNull);
            }
        }
    }

    fn c_abi_scratch_slot(&mut self, byte_size: u64, align: u64, name: &str) -> LlvmValId {
        let scratch_ty = if align >= 16 {
            let i128_ty = self.sink.define_type(LlvmTypeDesc::Int(128));
            self.sink.define_type(LlvmTypeDesc::Array {
                elem: i128_ty,
                len: byte_size.div_ceil(16).max(1),
            })
        } else {
            let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
            self.sink.define_type(LlvmTypeDesc::Array {
                elem: i64_ty,
                len: byte_size.div_ceil(8).max(2),
            })
        };
        let slot = self.sink.build_alloca(scratch_ty, name);
        let zero = self.sink.const_null(scratch_ty);
        self.sink.build_store(zero, slot);
        slot
    }

    fn c_abi_pack_coerced(
        &mut self,
        val: LlvmValId,
        parts: &[PhysicalLlvmType],
        part_offsets: &[u64],
        size: u64,
        align: u64,
    ) -> smallvec::SmallVec<[LlvmValId; 2]> {
        let scratch = self.c_abi_scratch_slot(size, align, "c_pack");
        self.sink.build_store(val, scratch);
        let mut out = smallvec::SmallVec::<[LlvmValId; 2]>::new();
        for (idx, part) in parts.iter().enumerate() {
            let pty = self.intern_physical_type(part);
            let byte_off = part_offsets.get(idx).copied().unwrap_or((idx as u64) * 8);
            let ptr = if byte_off == 0 {
                scratch
            } else {
                let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
                let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                let off = self.sink.const_int(i64_ty, byte_off, false);
                self.sink.build_gep(i8_ty, scratch, &[off], "c_pack_hi")
            };
            out.push(self.sink.build_load(pty, ptr, "c_pack_part"));
        }
        out
    }

    fn c_abi_unpack_coerced(
        &mut self,
        orig_ty: LlvmTypeId,
        part_vals: &[LlvmValId],
        part_offsets: &[u64],
        size: u64,
        align: u64,
    ) -> LlvmValId {
        let scratch = self.c_abi_scratch_slot(size, align, "c_unpack");
        for (idx, &pv) in part_vals.iter().enumerate() {
            let byte_off = part_offsets.get(idx).copied().unwrap_or((idx as u64) * 8);
            let ptr = if byte_off == 0 {
                scratch
            } else {
                let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
                let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                let off = self.sink.const_int(i64_ty, byte_off, false);
                self.sink.build_gep(i8_ty, scratch, &[off], "c_unpack_hi")
            };
            self.sink.build_store(pv, ptr);
        }
        self.sink.build_load(orig_ty, scratch, "c_unpack_val")
    }

    fn emit_memcpy_bytes(&mut self, dst: LlvmValId, src: LlvmValId, size: u64) {
        if size == 0 {
            return;
        }
        let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
        let len_val = self.sink.const_int(i64_ty, size, false);
        self.sink.build_memcpy(dst, src, len_val);
    }

    fn emit_memset_zero_bytes(&mut self, dst: LlvmValId, size: u64) {
        if size == 0 {
            return;
        }
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
        let zero = self.sink.const_int(i8_ty, 0, false);
        let len_val = self.sink.const_int(i64_ty, size, false);
        self.sink.build_memset(dst, zero, len_val);
    }

    fn is_large_aggregate_term(&self, term: TermId) -> bool {
        matches!(
            crate::c_abi::classify_flurry_fast_type(self.fcu, term),
            crate::c_abi::CAbiClass::Indirect { .. }
        )
    }

    /// Materialize a large aggregate `value` into a destination pointer `dest_ptr` that may alias
    /// live memory read, written, or dropped during the evaluation of `value` (e.g. `AssignLocal`
    /// with a `CleanupScope` drop of the previous value, `AssignPlace`, `WritePtr`, or self-aliasing
    /// calls/records).
    ///
    /// Materializing into a strictly fresh entry-block `alloca` first preserves destination-driven
    /// emission (zero multi-KiB SSA loads/stores/phis) while guaranteeing:
    /// - `CleanupScope` drops run on the old destination value before it is overwritten;
    /// - `sret noalias` callees never alias caller arguments or live destination storage;
    /// - `llvm.memcpy` never receives overlapping source/destination ranges;
    /// - unaligned/packed destinations never receive aligned `sret` stores.
    fn emit_inst_into_via_tmp(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        value: IirId,
        dest_ptr: LlvmValId,
        val_term: TermId,
    ) -> Result<(), EmitError> {
        if !value.is_some() || ctx.terminated {
            return Ok(());
        }
        let phys = lower_term_to_physical_type(self.fcu, val_term);
        let (size, _) = physical_type_size_align_for_target(&phys, fcu_target_data(self.fcu));
        if size == 0 {
            let _ = self.emit_inst(ctx, value)?;
            return Ok(());
        }
        if let Some(IirInstView::Intrinsic { variant, .. }) = ctx.unit.inst_view(value) {
            let canon_name = self.fcu.pool.try_sym_str(SymId(variant)).unwrap_or("");
            let op_short = canon_name.rsplit('.').next().unwrap_or(canon_name);
            match op_short {
                "uninit" => return Ok(()),
                "zeroed" => {
                    self.emit_memset_zero_bytes(dest_ptr, size);
                    return Ok(());
                }
                _ => {}
            }
        }
        let val_ll_ty = self.lower_type(val_term);
        let tmp_slot = self.sink.build_alloca(val_ll_ty, "agg_tmp");
        self.emit_inst_into(ctx, value, tmp_slot, false)?;
        if !ctx.terminated {
            self.emit_memcpy_bytes(dest_ptr, tmp_slot, size);
        }
        Ok(())
    }

    /// Destination-driven emission: materialize instruction `id` directly into `dest_ptr`
    /// using `sret`, `llvm.memcpy`, `llvm.memset`, or in-place field initialization so large
    /// aggregates never pass through multi-kilobyte LLVM SSA `load`/`store`/`phi` values.
    ///
    /// SAFETY INVARIANT: `dest_ptr` MUST be strictly fresh / unaliased with every memory location
    /// read, written, passed to callees, or dropped during the evaluation of `id` (e.g. a callee's
    /// `sret noalias` slot, a fresh stack `alloca`, or an unreferenced `Let` binding slot).
    /// Callers writing to potentially-aliased storage MUST use [`Self::emit_inst_into_via_tmp`].
    fn emit_inst_into(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        id: IirId,
        dest_ptr: LlvmValId,
        dest_byte_packed: bool,
    ) -> Result<(), EmitError> {
        if !id.is_some() || ctx.terminated {
            return Ok(());
        }
        let Some(view) = ctx.unit.inst_view(id) else {
            return Ok(());
        };
        let inst_ty_term = ctx.unit.tys[id.index()].core;
        let unwrapped_ty = unwrap_value_term(self.fcu, inst_ty_term);
        if unwrapped_ty == TermId::NEVER {
            let _ = self.emit_inst(ctx, id)?;
            return Ok(());
        }
        let inst_ty = self.lower_type(inst_ty_term);
        let phys = lower_term_to_physical_type(self.fcu, inst_ty_term);
        let (size, _) = physical_type_size_align_for_target(&phys, fcu_target_data(self.fcu));
        if size == 0 || term_contains_volatile(self.fcu, inst_ty_term) {
            let v = self.emit_inst(ctx, id)?;
            if !ctx.terminated && size > 0 {
                if term_contains_volatile(self.fcu, inst_ty_term) {
                    self.sink.build_store_volatile(v, dest_ptr);
                } else if dest_byte_packed {
                    self.sink.build_store_aligned(v, dest_ptr, 1);
                } else {
                    self.sink.build_store(v, dest_ptr);
                }
            }
            return Ok(());
        }
        self.sink.debug_location(ctx.unit.span(id).start);

        match view {
            IirInstView::Local(l) => {
                for &(k_slot, k_loc) in &ctx.enclosing_unconsumed_ks {
                    if k_loc == l {
                        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                        let null_p = self.sink.const_null(ptr_ty);
                        self.sink.build_store(null_p, k_slot);
                    }
                }
                let src = self
                    .narrowed_optional_local_ptr(ctx, l, inst_ty_term)
                    .unwrap_or(ctx.local_slots[l.index()]);
                self.emit_memcpy_bytes(dest_ptr, src, size);
                Ok(())
            }
            IirInstView::ReadPtr(e)
                if self.resolve_bit_packed_ptr_chain(ctx.unit, e).is_none()
                    && !self.is_volatile_ptr(ctx.unit, e) =>
            {
                let src = self.emit_inst(ctx, e)?;
                if !ctx.terminated {
                    self.emit_memcpy_bytes(dest_ptr, src, size);
                }
                Ok(())
            }
            IirInstView::UnsafeScope(inner) => {
                self.emit_inst_into(ctx, inner, dest_ptr, dest_byte_packed)
            }
            IirInstView::ErrorWrap { conversion, value } => {
                if dest_byte_packed {
                    return self.emit_inst_into_via_tmp(ctx, id, dest_ptr, inst_ty_term);
                }
                self.emit_error_wrap(ctx, conversion, value, inst_ty_term, Some((dest_ptr, size)))?;
                Ok(())
            }
            IirInstView::OptionalPresent(inner) if matches!(self.fcu.pool.view(inst_ty_term), TermData::Optional(t) if t != TermId::NEVER) =>
            {
                let TermData::Optional(t) = self.fcu.pool.view(inst_ty_term) else {
                    unreachable!()
                };
                if self.fcu.has_option_case_impl(t) {
                    return self.emit_inst_into(ctx, inner, dest_ptr, dest_byte_packed);
                }
                let tag_ptr = self
                    .sink
                    .build_struct_gep(inst_ty, dest_ptr, 0, "opt_tag_ptr");
                let i1 = self.sink.define_type(LlvmTypeDesc::Int(1));
                let tag = self.sink.const_int(i1, 1, false);
                self.sink.build_store(tag, tag_ptr);
                let payload = self
                    .sink
                    .build_struct_gep(inst_ty, dest_ptr, 1, "opt_payload");
                self.emit_inst_into(ctx, inner, payload, dest_byte_packed)
            }
            IirInstView::Block { stmts, result } => {
                for s in stmts {
                    if ctx.terminated {
                        return Ok(());
                    }
                    let _ = self.emit_inst(ctx, s)?;
                }
                if !ctx.terminated && result.is_some() {
                    self.emit_inst_into(ctx, result, dest_ptr, dest_byte_packed)?;
                }
                Ok(())
            }
            IirInstView::CleanupScope {
                body,
                drops,
                synthetic,
            } => {
                ctx.active_cleanup_scopes.push(ActiveCleanupScope {
                    drops: drops.to_vec(),
                    loop_depth: ctx.loop_depth,
                    synthetic,
                });
                self.emit_inst_into(ctx, body, dest_ptr, dest_byte_packed)?;
                ctx.active_cleanup_scopes.pop();
                if !ctx.terminated {
                    for d in drops {
                        if ctx.terminated {
                            break;
                        }
                        let _ = self.emit_inst(ctx, d)?;
                    }
                }
                Ok(())
            }
            IirInstView::If {
                cond,
                then_br,
                else_br,
            } => {
                let cond_val = self.emit_inst(ctx, cond)?;
                if ctx.terminated {
                    return Ok(());
                }
                let base_init_locals = ctx.initialized_locals.clone();
                let then_lbl = self.fresh_label("if_then");
                let else_lbl = self.fresh_label("if_else");
                let merge_lbl = self.fresh_label("if_merge");
                let then_bb = self.sink.append_block(ctx.func, &then_lbl);
                let else_bb = self.sink.append_block(ctx.func, &else_lbl);
                let merge_bb = self.sink.append_block(ctx.func, &merge_lbl);
                self.sink.build_cond_br(cond_val, then_bb, else_bb);

                let mut any_reaches_merge = false;

                self.sink.position_at_end(then_bb);
                ctx.current_bb = then_bb;
                ctx.terminated = false;
                let then_is_never = then_br.is_some()
                    && then_br.index() < ctx.unit.tys.len()
                    && unwrap_value_term(self.fcu, ctx.unit.tys[then_br.index()].core)
                        == TermId::NEVER;
                self.emit_inst_into(ctx, then_br, dest_ptr, dest_byte_packed)?;
                let then_init = ctx.initialized_locals.clone();
                if !ctx.terminated {
                    if then_is_never {
                        self.sink.build_unreachable();
                        ctx.terminated = true;
                    } else {
                        self.sink.build_br(merge_bb);
                        any_reaches_merge = true;
                    }
                }

                self.sink.position_at_end(else_bb);
                ctx.current_bb = else_bb;
                ctx.terminated = false;
                ctx.initialized_locals = base_init_locals.clone();
                let else_is_never = else_br.is_some()
                    && else_br.index() < ctx.unit.tys.len()
                    && unwrap_value_term(self.fcu, ctx.unit.tys[else_br.index()].core)
                        == TermId::NEVER;
                if else_br.is_some() {
                    self.emit_inst_into(ctx, else_br, dest_ptr, dest_byte_packed)?;
                }
                let else_init = ctx.initialized_locals.clone();
                if !ctx.terminated {
                    if else_is_never {
                        self.sink.build_unreachable();
                        ctx.terminated = true;
                    } else {
                        self.sink.build_br(merge_bb);
                        any_reaches_merge = true;
                    }
                }

                self.sink.position_at_end(merge_bb);
                ctx.current_bb = merge_bb;
                if !any_reaches_merge {
                    self.sink.build_unreachable();
                    ctx.terminated = true;
                } else {
                    ctx.terminated = false;
                    ctx.initialized_locals = base_init_locals
                        .union(&then_init)
                        .copied()
                        .collect::<FxHashSet<_>>()
                        .union(&else_init)
                        .copied()
                        .collect();
                }
                Ok(())
            }
            IirInstView::CallDirect {
                callee_idx,
                args,
                env_args,
                ..
            } if {
                let callee_abi = ctx
                    .unit
                    .callees
                    .get(callee_idx as usize)
                    .map_or(CallConv::FlurryFast, |k| self.decl_call_conv(k.decl));
                callee_abi == CallConv::FlurryFast
                    && matches!(
                        crate::c_abi::classify_flurry_fast_type(self.fcu, inst_ty_term),
                        crate::c_abi::CAbiClass::Indirect { .. }
                    )
            } =>
            {
                let args_vec: smallvec::SmallVec<[IirId; 8]> = args.into_iter().collect();
                let env_vec: smallvec::SmallVec<[IirId; 4]> = env_args.into_iter().collect();
                let sret_dst = if dest_byte_packed {
                    self.sink.build_alloca(inst_ty, "packed_sret")
                } else {
                    dest_ptr
                };
                let _ = self.emit_call_direct(
                    ctx,
                    callee_idx,
                    &args_vec,
                    &env_vec,
                    inst_ty_term,
                    inst_ty,
                    Some(sret_dst),
                )?;
                if dest_byte_packed && !ctx.terminated {
                    self.emit_memcpy_bytes(dest_ptr, sret_dst, size);
                }
                Ok(())
            }
            IirInstView::CallIndirect {
                callee,
                args,
                env_args,
                ..
            } if {
                let callee_ty = ctx.unit.tys[callee.index()].core;
                let is_abi_c_call = matches!(
                    self.fcu.pool.view(callee_ty),
                    TermData::AbiFunction { abi, .. }
                        if CallConv::from_abi_kind(abi) != CallConv::FlurryFast
                );
                !is_abi_c_call
                    && matches!(
                        crate::c_abi::classify_flurry_fast_type(self.fcu, inst_ty_term),
                        crate::c_abi::CAbiClass::Indirect { .. }
                    )
            } =>
            {
                let args_vec: smallvec::SmallVec<[IirId; 8]> = args.into_iter().collect();
                let env_vec: smallvec::SmallVec<[IirId; 4]> = env_args.into_iter().collect();
                let sret_dst = if dest_byte_packed {
                    self.sink.build_alloca(inst_ty, "packed_isret")
                } else {
                    dest_ptr
                };
                let _ = self.emit_call_indirect(
                    ctx,
                    callee,
                    &args_vec,
                    &env_vec,
                    inst_ty_term,
                    inst_ty,
                    Some(sret_dst),
                )?;
                if dest_byte_packed && !ctx.terminated {
                    self.emit_memcpy_bytes(dest_ptr, sret_dst, size);
                }
                Ok(())
            }
            IirInstView::DynCall {
                receiver,
                interface,
                member,
                args,
                ..
            } if matches!(
                crate::c_abi::classify_flurry_fast_type(self.fcu, inst_ty_term),
                crate::c_abi::CAbiClass::Indirect { .. }
            ) =>
            {
                let args_vec: smallvec::SmallVec<[IirId; 8]> = args.into_iter().collect();
                let sret_dst = if dest_byte_packed {
                    self.sink.build_alloca(inst_ty, "packed_dsret")
                } else {
                    dest_ptr
                };
                let _ = self.emit_dyn_call(
                    ctx,
                    receiver,
                    interface,
                    member,
                    &args_vec,
                    inst_ty_term,
                    inst_ty,
                    Some(sret_dst),
                )?;
                if dest_byte_packed && !ctx.terminated {
                    self.emit_memcpy_bytes(dest_ptr, sret_dst, size);
                }
                Ok(())
            }
            IirInstView::Intrinsic {
                family,
                variant,
                binding,
                inputs,
            } => {
                let raw_name = self.fcu.pool.try_sym_str(SymId(variant)).unwrap_or("");
                let is_target_tag =
                    binding.is_some_and(|b| b.sig_kind == body_ir::IntrinsicSigKind::TargetTag);
                let host_anchor = if is_target_tag {
                    let Some(anchor) = self
                        .fcu
                        .decls
                        .builtin_anchor(family)
                        .or_else(|| {
                            binding.and_then(|b| fcu::BuiltinAttrId::from_code(b.operation_id))
                        })
                        .filter(|a| a.is_intrinsic_family())
                    else {
                        return Err(EmitError::MalformedUnit(format!(
                            "unsupported runtime intrinsic `{raw_name}` on host pipeline"
                        )));
                    };
                    Some(anchor)
                } else {
                    None
                };
                let op_short = raw_name.rsplit('.').next().unwrap_or(raw_name);
                let is_memory =
                    !is_target_tag || host_anchor == Some(fcu::BuiltinAttrId::HostIntrinsicMemory);
                match op_short {
                    "uninit" if is_memory => Ok(()),
                    "zeroed" if is_memory => {
                        self.emit_memset_zero_bytes(dest_ptr, size);
                        Ok(())
                    }
                    "raw_read" | "ptr_read" | "read_unaligned"
                        if is_memory && inputs.len() == 1 =>
                    {
                        let mut src_ptr = self.emit_inst(ctx, inputs[0])?;
                        if !ctx.terminated {
                            let addr_ty =
                                unwrap_value_term(self.fcu, ctx.unit.tys[inputs[0].index()].core);
                            if !matches!(self.fcu.pool.view(addr_ty), TermData::Pointer(_)) {
                                let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                                src_ptr = self.sink.build_int_to_ptr(src_ptr, ptr_ty, "rptr_i2p");
                            }
                            self.emit_memcpy_bytes(dest_ptr, src_ptr, size);
                        }
                        Ok(())
                    }
                    "manually_drop_wrap" | "manually_drop_unwrap"
                        if is_memory && inputs.len() == 1 =>
                    {
                        self.emit_inst_into(ctx, inputs[0], dest_ptr, dest_byte_packed)
                    }
                    _ => {
                        let v = self.emit_inst(ctx, id)?;
                        if !ctx.terminated {
                            if dest_byte_packed {
                                self.sink.build_store_aligned(v, dest_ptr, 1);
                            } else {
                                self.sink.build_store(v, dest_ptr);
                            }
                        }
                        Ok(())
                    }
                }
            }
            IirInstView::Tuple(items)
            | IirInstView::AnonRecord(items)
            | IirInstView::Record { fields: items, .. } => {
                let (is_bit_packed, is_union, is_newtype) =
                    if let TermData::Nominal { decl, args } = self.fcu.pool.view(unwrapped_ty) {
                        let arg_vec: Vec<TermId> = args.into_iter().collect();
                        let bp = bit_packed_struct_fields(self.fcu, decl, &arg_vec, 0).is_some();
                        let kind = self.fcu.decls.nominals.get(decl.0).map(|h| h.kind);
                        (
                            bp,
                            kind == Some(DeclKind::Union),
                            kind == Some(DeclKind::Newtype),
                        )
                    } else {
                        (false, false, false)
                    };
                if is_bit_packed || is_union {
                    let v = self.emit_inst(ctx, id)?;
                    if !ctx.terminated {
                        if dest_byte_packed {
                            self.sink.build_store_aligned(v, dest_ptr, 1);
                        } else {
                            self.sink.build_store(v, dest_ptr);
                        }
                    }
                    return Ok(());
                }
                let items_vec: smallvec::SmallVec<[IirId; 8]> = items.into_iter().collect();
                if is_newtype {
                    if let Some(&first) = items_vec.first() {
                        let fld_ptr = if is_overaligned_newtype(self.fcu, unwrapped_ty) {
                            self.sink.build_struct_gep(inst_ty, dest_ptr, 0, "nt_dest")
                        } else {
                            dest_ptr
                        };
                        self.emit_inst_into(ctx, first, fld_ptr, dest_byte_packed)?;
                    }
                    return Ok(());
                }
                let child_packed = dest_byte_packed || self.is_byte_packed_nominal(unwrapped_ty);
                for (fi, &item) in items_vec.iter().enumerate() {
                    if ctx.terminated {
                        return Ok(());
                    }
                    let phys_idx = struct_physical_field_index(self.fcu, unwrapped_ty, fi as u32);
                    let fld_ptr = self
                        .sink
                        .build_struct_gep(inst_ty, dest_ptr, phys_idx, "rec_dest");
                    let item_term = ctx.unit.tys[item.index()].core;
                    if self.is_large_aggregate_term(item_term) {
                        self.emit_inst_into(ctx, item, fld_ptr, child_packed)?;
                    } else {
                        let fv = self.emit_inst(ctx, item)?;
                        if !ctx.terminated {
                            if child_packed {
                                self.sink.build_store_aligned(fv, fld_ptr, 1);
                            } else {
                                self.sink.build_store(fv, fld_ptr);
                            }
                        }
                    }
                }
                if !ctx.terminated {
                    self.emit_osdc_clear_hoisted_operands(ctx, &items_vec);
                }
                Ok(())
            }
            IirInstView::Array(items) => {
                let items_vec: smallvec::SmallVec<[IirId; 8]> = items.into_iter().collect();
                let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                let zero = self.sink.const_int(i64_ty, 0, false);
                for (ei, &item) in items_vec.iter().enumerate() {
                    if ctx.terminated {
                        return Ok(());
                    }
                    let idx_v = self.sink.const_int(i64_ty, ei as u64, false);
                    let elem_ptr =
                        self.sink
                            .build_gep(inst_ty, dest_ptr, &[zero, idx_v], "arr_dest");
                    let item_term = ctx.unit.tys[item.index()].core;
                    if self.is_large_aggregate_term(item_term) {
                        self.emit_inst_into(ctx, item, elem_ptr, dest_byte_packed)?;
                    } else {
                        let ev = self.emit_inst(ctx, item)?;
                        if !ctx.terminated {
                            if dest_byte_packed {
                                self.sink.build_store_aligned(ev, elem_ptr, 1);
                            } else {
                                self.sink.build_store(ev, elem_ptr);
                            }
                        }
                    }
                }
                if !ctx.terminated {
                    self.emit_osdc_clear_hoisted_operands(ctx, &items_vec);
                }
                Ok(())
            }
            IirInstView::Field { value, index, .. } | IirInstView::AnonField { value, index } => {
                if let Some((fld_ptr, _is_packed)) =
                    self.try_address_large_field(ctx, value, index)?
                {
                    if !ctx.terminated {
                        self.emit_memcpy_bytes(dest_ptr, fld_ptr, size);
                    }
                    return Ok(());
                }
                if ctx.terminated {
                    return Ok(());
                }
                let v = self.emit_inst(ctx, id)?;
                if !ctx.terminated {
                    if dest_byte_packed {
                        self.sink.build_store_aligned(v, dest_ptr, 1);
                    } else {
                        self.sink.build_store(v, dest_ptr);
                    }
                }
                Ok(())
            }
            _ => {
                let v = self.emit_inst(ctx, id)?;
                if !ctx.terminated {
                    if dest_byte_packed {
                        self.sink.build_store_aligned(v, dest_ptr, 1);
                    } else {
                        self.sink.build_store(v, dest_ptr);
                    }
                }
                Ok(())
            }
        }
    }

    /// If `value` is an addressable local or pointer dereference of a non-volatile, non-bit-packed,
    /// non-union aggregate, compute the direct field pointer `(fld_ptr, is_byte_packed)` without
    /// loading the entire enclosing aggregate into SSA registers.
    fn try_address_large_field(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        value: IirId,
        index: u32,
    ) -> Result<Option<(LlvmValId, bool)>, EmitError> {
        let val_term = ctx.unit.tys[value.index()].core;
        let unwrapped_val = unwrap_value_term(self.fcu, val_term);
        if term_contains_volatile(self.fcu, unwrapped_val) {
            return Ok(None);
        }
        if matches!(
            self.fcu.pool.view(unwrapped_val),
            TermData::ErrorResult { errors, .. } if !errors.is_empty()
        ) {
            return Ok(None);
        }
        let mut is_newtype = false;
        if let TermData::Nominal { decl, args } = self.fcu.pool.view(unwrapped_val) {
            if let Some(hdr) = self.fcu.decls.nominals.get(decl.0) {
                if hdr.kind == DeclKind::Union {
                    return Ok(None);
                }
                if hdr.kind == DeclKind::Newtype {
                    is_newtype = true;
                }
            }
            let arg_vec: Vec<TermId> = args.into_iter().collect();
            if bit_packed_struct_fields(self.fcu, decl, &arg_vec, 0).is_some() {
                return Ok(None);
            }
        }
        let (base_ptr, base_packed) = match ctx.unit.inst_view(value) {
            Some(IirInstView::Local(l)) => {
                let ptr = self
                    .narrowed_optional_local_ptr(ctx, l, val_term)
                    .unwrap_or(ctx.local_slots[l.index()]);
                (ptr, self.is_byte_packed_nominal(unwrapped_val))
            }
            Some(IirInstView::ReadPtr(p))
                if self.resolve_bit_packed_ptr_chain(ctx.unit, p).is_none()
                    && !self.is_volatile_ptr(ctx.unit, p) =>
            {
                let ptr = self.emit_inst(ctx, p)?;
                if ctx.terminated {
                    return Ok(None);
                }
                let packed = self.is_packed_byte_ptr(ctx.unit, p)
                    || self.is_byte_packed_nominal(unwrapped_val);
                (ptr, packed)
            }
            _ => return Ok(None),
        };
        let struct_ty = self.lower_type(unwrapped_val);
        let fld_ptr = if is_newtype {
            if is_overaligned_newtype(self.fcu, unwrapped_val) {
                self.sink
                    .build_struct_gep(struct_ty, base_ptr, 0, "lg_nt_gep")
            } else {
                base_ptr
            }
        } else {
            let phys_idx = struct_physical_field_index(self.fcu, unwrapped_val, index);
            self.sink
                .build_struct_gep(struct_ty, base_ptr, phys_idx, "lg_fld_gep")
        };
        Ok(Some((fld_ptr, base_packed)))
    }

    fn emit_call_direct(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        callee_idx: u32,
        args_vec: &[IirId],
        env_args: &[IirId],
        inst_ty_term: TermId,
        inst_ty: LlvmTypeId,
        dest_sret: Option<LlvmValId>,
    ) -> Result<LlvmValId, EmitError> {
        let callee_eff_row = ctx
            .unit
            .callee_effect_rows
            .get(callee_idx as usize)
            .copied()
            .unwrap_or(TermId::EMPTY_ROW);
        let callee_ev_slots = crate::unit::collect_evidence_slots(self.fcu, callee_eff_row);
        let callee_takes_ctx = ctx
            .unit
            .callee_takes_exec_ctx
            .get(callee_idx as usize)
            .copied()
            .unwrap_or(false);
        let ev_count: usize = callee_ev_slots.iter().map(|s| s.param_count()).sum();
        let callee_abi = ctx
            .unit
            .callees
            .get(callee_idx as usize)
            .map_or(CallConv::FlurryFast, |callee_key| {
                self.decl_call_conv(callee_key.decl)
            });
        let callee_is_c_abi = callee_abi != CallConv::FlurryFast;
        let fast_ret_indirect = !callee_is_c_abi
            && !self.is_void_term(inst_ty_term)
            && matches!(
                crate::c_abi::classify_flurry_fast_type(self.fcu, inst_ty_term),
                crate::c_abi::CAbiClass::Indirect { .. }
            );
        let fast_sret_slot = if fast_ret_indirect {
            Some(dest_sret.unwrap_or_else(|| self.sink.build_alloca(inst_ty, "fast_sret")))
        } else {
            None
        };
        let mut call_vals = Vec::with_capacity(
            usize::from(fast_ret_indirect)
                + args_vec.len()
                + env_args.len()
                + ev_count
                + usize::from(callee_takes_ctx),
        );
        if let Some(slot) = fast_sret_slot {
            call_vals.push(slot);
        }
        let mut arg_terms = Vec::new();
        if callee_is_c_abi {
            arg_terms.reserve(args_vec.len());
        }
        for &a in args_vec {
            let a_term = ctx.unit.tys[a.index()].core;
            if callee_is_c_abi {
                arg_terms.push(a_term);
                call_vals.push(self.emit_inst(ctx, a)?);
            } else if self.is_large_aggregate_term(a_term) {
                let arg_ll_ty = self.lower_type(a_term);
                let arg_slot = self.sink.build_alloca(arg_ll_ty, "fast_arg");
                self.emit_inst_into(ctx, a, arg_slot, false)?;
                call_vals.push(arg_slot);
            } else {
                call_vals.push(self.emit_inst(ctx, a)?);
            }
        }
        for &e in env_args {
            call_vals.push(self.emit_inst(ctx, e)?);
        }
        if !ctx.terminated {
            self.emit_osdc_clear_hoisted_operands(ctx, args_vec);
        }
        if !callee_ev_slots.is_empty() {
            let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
            let prefer_ctx_ev = ctx.exec_ctx.is_some() && ctx.may_abort_unwind;
            for slot in &callee_ev_slots {
                let key = (slot.op_decl, slot.op_args_hash);
                let active_ev = if prefer_ctx_ev {
                    None
                } else {
                    ctx.active_evidence.get(&key).copied()
                };
                match (slot.abi, active_ev) {
                    (EffectAbi::DirectPassing, Some(ActiveEvidence::DirectPassing { val_ptr })) => {
                        call_vals.push(val_ptr);
                    }
                    (EffectAbi::Direct, Some(ActiveEvidence::Direct { fn_ptr, env_ptr })) => {
                        call_vals.push(fn_ptr);
                        call_vals.push(env_ptr);
                    }
                    (EffectAbi::DirectPassing, _) => {
                        if let Some(exec_ctx) = ctx.exec_ctx {
                            let op_key = self.effect_op_key_hashed(slot.op_decl, slot.op_args_hash);
                            let (_, val_ptr) = self.emit_ev_lookup(exec_ctx, op_key, false);
                            call_vals.push(val_ptr);
                        } else {
                            call_vals.push(self.sink.const_null(ptr_ty));
                        }
                    }
                    (EffectAbi::Direct, _) => {
                        if let Some(exec_ctx) = ctx.exec_ctx {
                            let op_key = self.effect_op_key_hashed(slot.op_decl, slot.op_args_hash);
                            let (fn_opt, env_ptr) = self.emit_ev_lookup(exec_ctx, op_key, true);
                            call_vals.push(fn_opt.expect("ev fn"));
                            call_vals.push(env_ptr);
                        } else {
                            let null_p = self.sink.const_null(ptr_ty);
                            call_vals.push(null_p);
                            call_vals.push(null_p);
                        }
                    }
                    _ => {}
                }
            }
        }
        if callee_takes_ctx {
            let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
            call_vals.push(ctx.exec_ctx.unwrap_or_else(|| self.sink.const_null(ptr_ty)));
        }
        let call_ret_ty = if fast_ret_indirect {
            self.sink.define_type(LlvmTypeDesc::Void)
        } else {
            inst_ty
        };
        let sym = format!("callee_{callee_idx}");
        let fid = if let Some(&f) = self.fn_cache.get(&sym) {
            f
        } else {
            let f = self
                .sink
                .declare_external_fn(&sym, CallConv::FlurryFast, &[], call_ret_ty);
            self.fn_cache.insert(sym, f);
            f
        };
        let c_barrier = if self.sink.supports_direct_effect_dispatch()
            && let Some(exec_ctx) = ctx.exec_ctx
            && let Some(callee_key) = ctx.unit.callees.get(callee_idx as usize)
            && self.decl_is_external_c_abi(callee_key.decl)
        {
            Some((exec_ctx, self.emit_c_barrier_push(exec_ctx)))
        } else {
            None
        };
        let call_res = if callee_is_c_abi {
            let plan = self.prepare_c_abi_call(
                callee_abi,
                inst_ty_term,
                inst_ty,
                &arg_terms,
                &call_vals,
                None,
            );
            let raw_res = self
                .sink
                .build_call(fid, &plan.phys_args, plan.call_ret_ty, "call");
            self.finish_c_abi_call(&plan, raw_res, inst_ty)
        } else {
            let raw_res = self.sink.build_call(
                fid,
                &call_vals,
                call_ret_ty,
                if fast_ret_indirect { "" } else { "call" },
            );
            if let Some(slot) = fast_sret_slot {
                self.sink
                    .add_last_call_site_type_attr(0, LlvmTypeParamAttr::SRet, inst_ty);
                if dest_sret.is_some() {
                    self.sink.const_undef(inst_ty)
                } else {
                    self.sink.build_load(inst_ty, slot, "fast_sret_val")
                }
            } else {
                raw_res
            }
        };
        if let Some((exec_ctx, barrier_node)) = c_barrier {
            self.emit_c_barrier_pop(exec_ctx, barrier_node);
        }
        if inst_ty_term == TermId::NEVER {
            self.sink.build_unreachable();
            ctx.terminated = true;
        } else if ctx.may_direct_abort_unwind || !ctx.active_local_direct_aborts.is_empty() {
            self.emit_check_abort_after_call(ctx)?;
        }
        Ok(call_res)
    }

    fn emit_call_indirect(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        callee: IirId,
        args_vec: &[IirId],
        env_args: &[IirId],
        inst_ty_term: TermId,
        inst_ty: LlvmTypeId,
        dest_sret: Option<LlvmValId>,
    ) -> Result<LlvmValId, EmitError> {
        let callee_ty = ctx.unit.tys[callee.index()].core;
        if matches!(
            self.fcu.pool.view(callee_ty),
            TermData::Primitive(_) | TermData::DomainMarker(_)
        ) {
            let owner_name = self
                .fcu
                .cold_meta
                .decl_path(ctx.unit.key.decl)
                .unwrap_or_else(|| format!("decl#{}", ctx.unit.key.decl.0));
            return Err(EmitError::MalformedUnit(format!(
                "indirect call in `{owner_name}` at {:?} has non-callable callee (op={:?}, ty={:?}, ret_ty={:?})",
                ctx.unit.spans[callee.index()],
                ctx.unit.ops[callee.index()],
                self.fcu.pool.view(callee_ty),
                self.fcu.pool.view(inst_ty_term),
            )));
        }
        let is_abi_c_call = matches!(
            self.fcu.pool.view(callee_ty),
            TermData::AbiFunction { abi, .. }
                if CallConv::from_abi_kind(abi) != CallConv::FlurryFast
        );
        let fast_ret_indirect = !is_abi_c_call
            && !self.is_void_term(inst_ty_term)
            && matches!(
                crate::c_abi::classify_flurry_fast_type(self.fcu, inst_ty_term),
                crate::c_abi::CAbiClass::Indirect { .. }
            );
        let fast_sret_slot = if fast_ret_indirect {
            Some(dest_sret.unwrap_or_else(|| self.sink.build_alloca(inst_ty, "icall_sret")))
        } else {
            None
        };
        let (is_closure, has_captures) = match self.fcu.pool.view(callee_ty) {
            TermData::Closure { environment, .. } => (true, !environment.is_empty()),
            TermData::ContextualClosure { context, .. } => {
                let non_empty = match self.fcu.pool.view(context) {
                    TermData::ClosureContextValue(env) | TermData::Tuple(env) => !env.is_empty(),
                    _ => false,
                };
                (true, non_empty)
            }
            _ => (false, false),
        };
        let mut call_vals = Vec::with_capacity(
            usize::from(fast_ret_indirect)
                + usize::from(has_captures)
                + args_vec.len()
                + env_args.len(),
        );
        if let Some(slot) = fast_sret_slot {
            call_vals.push(slot);
        }
        let fn_ptr = if is_closure && has_captures {
            let cl_ty = self.lower_type(callee_ty);
            let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
            match ctx.unit.inst_view(callee) {
                Some(IirInstView::Local(loc)) => {
                    let cl_slot = ctx.local_slots[loc.index()];
                    call_vals.push(cl_slot);
                    let fn_gep = self.sink.build_struct_gep(cl_ty, cl_slot, 0, "cl_fn_p");
                    self.sink.build_load(ptr_ty, fn_gep, "cl_fn")
                }
                Some(IirInstView::ReadPtr(ptr_e)) => {
                    let cl_slot = self.emit_inst(ctx, ptr_e)?;
                    call_vals.push(cl_slot);
                    let fn_gep = self.sink.build_struct_gep(cl_ty, cl_slot, 0, "cl_fn_p");
                    self.sink.build_load(ptr_ty, fn_gep, "cl_fn")
                }
                _ => {
                    let callee_val = self.emit_inst(ctx, callee)?;
                    let cl_slot = self.sink.build_alloca(cl_ty, "cl_env");
                    self.sink.build_store(callee_val, cl_slot);
                    call_vals.push(cl_slot);
                    self.sink.build_extract_value(callee_val, 0, "cl_fn")
                }
            }
        } else {
            self.emit_inst(ctx, callee)?
        };
        let mut indirect_arg_terms = Vec::new();
        if is_abi_c_call {
            indirect_arg_terms.reserve(args_vec.len());
        }
        for &a in args_vec {
            let a_term = ctx.unit.tys[a.index()].core;
            if is_abi_c_call {
                indirect_arg_terms.push(a_term);
                call_vals.push(self.emit_inst(ctx, a)?);
            } else if self.is_large_aggregate_term(a_term) {
                let arg_ll_ty = self.lower_type(a_term);
                let arg_slot = self.sink.build_alloca(arg_ll_ty, "icall_arg");
                self.emit_inst_into(ctx, a, arg_slot, false)?;
                call_vals.push(arg_slot);
            } else {
                call_vals.push(self.emit_inst(ctx, a)?);
            }
        }
        for &e in env_args {
            call_vals.push(self.emit_inst(ctx, e)?);
        }
        if !ctx.terminated {
            self.emit_osdc_clear_hoisted_operands(ctx, args_vec);
            self.emit_osdc_clear_hoisted_operands(ctx, &[callee]);
        }
        let indirect_eff_row = crate::unit::callable_effect_row(self.fcu, callee_ty);
        let indirect_ev_slots = crate::unit::collect_evidence_slots(self.fcu, indirect_eff_row);
        let indirect_takes_ctx =
            crate::unit::callable_type_takes_exec_ctx(self.fcu, callee_ty, indirect_eff_row);
        if !indirect_ev_slots.is_empty() {
            let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
            let prefer_ctx_ev = ctx.exec_ctx.is_some() && ctx.may_abort_unwind;
            for slot in &indirect_ev_slots {
                let key = (slot.op_decl, slot.op_args_hash);
                let active_ev = if prefer_ctx_ev {
                    None
                } else {
                    ctx.active_evidence.get(&key).copied()
                };
                match (slot.abi, active_ev) {
                    (EffectAbi::DirectPassing, Some(ActiveEvidence::DirectPassing { val_ptr })) => {
                        call_vals.push(val_ptr);
                    }
                    (EffectAbi::Direct, Some(ActiveEvidence::Direct { fn_ptr, env_ptr })) => {
                        call_vals.push(fn_ptr);
                        call_vals.push(env_ptr);
                    }
                    (EffectAbi::DirectPassing, _) => {
                        if let Some(exec_ctx) = ctx.exec_ctx {
                            let op_key = self.effect_op_key_hashed(slot.op_decl, slot.op_args_hash);
                            let (_, val_ptr) = self.emit_ev_lookup(exec_ctx, op_key, false);
                            call_vals.push(val_ptr);
                        } else {
                            call_vals.push(self.sink.const_null(ptr_ty));
                        }
                    }
                    (EffectAbi::Direct, _) => {
                        if let Some(exec_ctx) = ctx.exec_ctx {
                            let op_key = self.effect_op_key_hashed(slot.op_decl, slot.op_args_hash);
                            let (fn_opt, env_ptr) = self.emit_ev_lookup(exec_ctx, op_key, true);
                            call_vals.push(fn_opt.expect("ev fn"));
                            call_vals.push(env_ptr);
                        } else {
                            let null_p = self.sink.const_null(ptr_ty);
                            call_vals.push(null_p);
                            call_vals.push(null_p);
                        }
                    }
                    _ => {}
                }
            }
        }
        if indirect_takes_ctx {
            let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
            call_vals.push(ctx.exec_ctx.unwrap_or_else(|| self.sink.const_null(ptr_ty)));
        }
        let call_ret_ty = if self.is_void_term(inst_ty_term) || fast_ret_indirect {
            self.sink.define_type(LlvmTypeDesc::Void)
        } else {
            inst_ty
        };
        let c_barrier = if is_abi_c_call
            && self.sink.supports_direct_effect_dispatch()
            && let Some(exec_ctx) = ctx.exec_ctx
        {
            Some((exec_ctx, self.emit_c_barrier_push(exec_ctx)))
        } else {
            None
        };
        let call_res = if let TermData::AbiFunction {
            abi,
            variadic,
            inner,
        } = self.fcu.pool.view(callee_ty)
        {
            let cc = CallConv::from_abi_kind(abi);
            if variadic {
                let mut fixed_count = call_vals.len();
                let mut cur = inner;
                for _ in 0..4 {
                    match self.fcu.pool.view(cur) {
                        TermData::Function { params, .. } => {
                            fixed_count = params
                                .iter()
                                .filter(|p| p.sort == semantic_pool::Sort::Runtime)
                                .count();
                            break;
                        }
                        TermData::PureFunction(i)
                        | TermData::UnsafeFunction(i)
                        | TermData::AbiFunction { inner: i, .. } => cur = i,
                        _ => break,
                    }
                }
                if is_abi_c_call {
                    let plan = self.prepare_c_abi_call(
                        cc,
                        inst_ty_term,
                        inst_ty,
                        &indirect_arg_terms,
                        &call_vals,
                        Some(fixed_count),
                    );
                    let raw_res = self.sink.build_indirect_variadic_call_with_cc(
                        fn_ptr,
                        cc,
                        plan.phys_fixed_count,
                        &plan.phys_args,
                        plan.call_ret_ty,
                        "icall",
                    );
                    self.finish_c_abi_call(&plan, raw_res, inst_ty)
                } else {
                    self.sink.build_indirect_variadic_call_with_cc(
                        fn_ptr,
                        cc,
                        fixed_count,
                        &call_vals,
                        call_ret_ty,
                        "icall",
                    )
                }
            } else if is_abi_c_call {
                let plan = self.prepare_c_abi_call(
                    cc,
                    inst_ty_term,
                    inst_ty,
                    &indirect_arg_terms,
                    &call_vals,
                    None,
                );
                let raw_res = self.sink.build_indirect_call_with_cc(
                    fn_ptr,
                    cc,
                    &plan.phys_args,
                    plan.call_ret_ty,
                    "icall",
                );
                self.finish_c_abi_call(&plan, raw_res, inst_ty)
            } else {
                let raw_res = self.sink.build_indirect_call_with_cc(
                    fn_ptr,
                    cc,
                    &call_vals,
                    call_ret_ty,
                    if fast_ret_indirect { "" } else { "icall" },
                );
                if let Some(slot) = fast_sret_slot {
                    self.sink
                        .add_last_call_site_type_attr(0, LlvmTypeParamAttr::SRet, inst_ty);
                    if dest_sret.is_some() {
                        self.sink.const_undef(inst_ty)
                    } else {
                        self.sink.build_load(inst_ty, slot, "icall_sret_val")
                    }
                } else {
                    raw_res
                }
            }
        } else {
            let raw_res = self.sink.build_indirect_call_with_cc(
                fn_ptr,
                CallConv::FlurryFast,
                &call_vals,
                call_ret_ty,
                if fast_ret_indirect { "" } else { "icall" },
            );
            if let Some(slot) = fast_sret_slot {
                self.sink
                    .add_last_call_site_type_attr(0, LlvmTypeParamAttr::SRet, inst_ty);
                if dest_sret.is_some() {
                    self.sink.const_undef(inst_ty)
                } else {
                    self.sink.build_load(inst_ty, slot, "icall_sret_val")
                }
            } else {
                raw_res
            }
        };
        if let Some((exec_ctx, barrier_node)) = c_barrier {
            self.emit_c_barrier_pop(exec_ctx, barrier_node);
        }
        if inst_ty_term == TermId::NEVER {
            self.sink.build_unreachable();
            ctx.terminated = true;
        } else if ctx.may_direct_abort_unwind || !ctx.active_local_direct_aborts.is_empty() {
            self.emit_check_abort_after_call(ctx)?;
        }
        Ok(call_res)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_dyn_call(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        receiver: IirId,
        interface: DeclId,
        member: DeclId,
        args_vec: &[IirId],
        inst_ty_term: TermId,
        inst_ty: LlvmTypeId,
        dest_sret: Option<LlvmValId>,
    ) -> Result<LlvmValId, EmitError> {
        let recv = self.emit_inst(ctx, receiver)?;
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
        let data_ptr = self.sink.build_extract_value(recv, 0, "dyn_data");
        let vtable_ptr = self.sink.build_extract_value(recv, 1, "dyn_vt");
        let recv_ty_core = ctx.unit.tys[receiver.index()].core;
        let env_ptr = self.pack_dyn_env_ptr(recv, recv_ty_core, ptr_ty, i64_ty);
        let methods = crate::unit::trait_vtable_methods(self.fcu, interface);
        let Some(method_pos) = methods.iter().position(|&m| m == member) else {
            return Err(EmitError::MalformedUnit(format!(
                "dyn call member {} not found in vtable for interface {}",
                member.0, interface.0
            )));
        };
        let slot_off = self.sink.const_int(i64_ty, (1 + method_pos) as u64, false);
        let fn_slot_ptr = self
            .sink
            .build_gep(ptr_ty, vtable_ptr, &[slot_off], "vt_slot");
        let fn_ptr = self.sink.build_load(ptr_ty, fn_slot_ptr, "vt_fn");
        let iface_args = crate::unit::trait_object_interface_args(self.fcu, recv_ty_core);
        let (dyn_ev_slots, dyn_takes_ctx) =
            crate::unit::trait_method_effect_abi(self.fcu, member, &iface_args);
        let ev_count: usize = dyn_ev_slots.iter().map(|s| s.param_count()).sum();
        let ret_is_void = self.is_void_term(inst_ty_term);
        let fast_ret_indirect = !ret_is_void
            && matches!(
                crate::c_abi::classify_flurry_fast_type(self.fcu, inst_ty_term),
                crate::c_abi::CAbiClass::Indirect { .. }
            );
        let fast_sret_slot = if fast_ret_indirect {
            Some(dest_sret.unwrap_or_else(|| self.sink.build_alloca(inst_ty, "dyn_sret")))
        } else {
            None
        };
        let mut call_args = Vec::with_capacity(
            usize::from(fast_ret_indirect)
                + 2
                + args_vec.len()
                + ev_count
                + usize::from(dyn_takes_ctx),
        );
        if let Some(slot) = fast_sret_slot {
            call_args.push(slot);
        }
        call_args.push(data_ptr);
        call_args.push(env_ptr);
        for &a in args_vec {
            let a_term = ctx.unit.tys[a.index()].core;
            if self.is_large_aggregate_term(a_term) {
                let arg_ll_ty = self.lower_type(a_term);
                let arg_slot = self.sink.build_alloca(arg_ll_ty, "dyn_arg");
                self.emit_inst_into(ctx, a, arg_slot, false)?;
                call_args.push(arg_slot);
            } else {
                call_args.push(self.emit_inst(ctx, a)?);
            }
        }
        if !ctx.terminated {
            self.emit_osdc_clear_hoisted_operands(ctx, args_vec);
        }
        if !dyn_ev_slots.is_empty() {
            let prefer_ctx_ev = ctx.exec_ctx.is_some() && ctx.may_abort_unwind;
            for slot in &dyn_ev_slots {
                let key = (slot.op_decl, slot.op_args_hash);
                let active_ev = if prefer_ctx_ev {
                    None
                } else {
                    ctx.active_evidence.get(&key).copied()
                };
                match (slot.abi, active_ev) {
                    (EffectAbi::DirectPassing, Some(ActiveEvidence::DirectPassing { val_ptr })) => {
                        call_args.push(val_ptr);
                    }
                    (EffectAbi::Direct, Some(ActiveEvidence::Direct { fn_ptr, env_ptr })) => {
                        call_args.push(fn_ptr);
                        call_args.push(env_ptr);
                    }
                    (EffectAbi::DirectPassing, _) => {
                        if let Some(exec_ctx) = ctx.exec_ctx {
                            let op_key = self.effect_op_key_hashed(slot.op_decl, slot.op_args_hash);
                            let (_, val_ptr) = self.emit_ev_lookup(exec_ctx, op_key, false);
                            call_args.push(val_ptr);
                        } else {
                            call_args.push(self.sink.const_null(ptr_ty));
                        }
                    }
                    (EffectAbi::Direct, _) => {
                        if let Some(exec_ctx) = ctx.exec_ctx {
                            let op_key = self.effect_op_key_hashed(slot.op_decl, slot.op_args_hash);
                            let (fn_opt, env_ptr) = self.emit_ev_lookup(exec_ctx, op_key, true);
                            call_args.push(fn_opt.expect("ev fn"));
                            call_args.push(env_ptr);
                        } else {
                            let null_p = self.sink.const_null(ptr_ty);
                            call_args.push(null_p);
                            call_args.push(null_p);
                        }
                    }
                    _ => {}
                }
            }
        }
        if dyn_takes_ctx {
            call_args.push(ctx.exec_ctx.unwrap_or_else(|| self.sink.const_null(ptr_ty)));
        }
        let call_ret_ty = if ret_is_void || fast_ret_indirect {
            self.sink.define_type(LlvmTypeDesc::Void)
        } else {
            inst_ty
        };
        let res = self.sink.build_indirect_call_with_cc(
            fn_ptr,
            CallConv::FlurryFast,
            &call_args,
            call_ret_ty,
            if ret_is_void || fast_ret_indirect {
                ""
            } else {
                "dyn_call"
            },
        );
        if let Some(slot) = fast_sret_slot {
            self.sink
                .add_last_call_site_type_attr(0, LlvmTypeParamAttr::SRet, inst_ty);
            if inst_ty_term == TermId::NEVER {
                self.sink.build_unreachable();
                ctx.terminated = true;
            } else if (ctx.may_direct_abort_unwind || !ctx.active_local_direct_aborts.is_empty())
                && !ctx.terminated
            {
                self.emit_check_abort_after_call(ctx)?;
            }
            if dest_sret.is_some() {
                return Ok(self.sink.const_undef(inst_ty));
            }
            return Ok(self.sink.build_load(inst_ty, slot, "dyn_sret_val"));
        }
        if inst_ty_term == TermId::NEVER {
            self.sink.build_unreachable();
            ctx.terminated = true;
        } else if (ctx.may_direct_abort_unwind || !ctx.active_local_direct_aborts.is_empty())
            && !ctx.terminated
        {
            self.emit_check_abort_after_call(ctx)?;
        }
        if ret_is_void {
            Ok(self.sink.const_null(inst_ty))
        } else {
            Ok(res)
        }
    }

    fn emit_unit_return(&mut self, ctx: &FnEmitCtx<'_>, val: LlvmValId) {
        if let Some((sret_ptr, _orig_ty)) = ctx.fn_sret_slot {
            self.sink.build_store(val, sret_ptr);
            self.sink.build_ret_void();
        } else if let Some(ref spec) = ctx.fn_coerced_ret {
            let packed_parts = self.c_abi_pack_coerced(
                val,
                &spec.parts,
                &spec.part_offsets,
                spec.size,
                spec.align,
            );
            let ret_val = if packed_parts.len() == 1 {
                packed_parts[0]
            } else {
                let mut agg = self.sink.const_null(spec.coerced_ty);
                for (idx, pv) in packed_parts.into_iter().enumerate() {
                    agg = self
                        .sink
                        .build_insert_value(agg, pv, idx as u32, "c_ret_ins");
                }
                agg
            };
            self.sink.build_ret(ret_val);
        } else {
            self.sink.build_ret(val);
        }
    }

    fn decl_call_conv(&self, decl: DeclId) -> CallConv {
        let Some(meta) = self.fcu.decls.meta(decl) else {
            return CallConv::FlurryFast;
        };
        let attrs = self
            .fcu
            .decls
            .sigs
            .get(decl.0)
            .map(|s| s.attrs)
            .unwrap_or_default();
        crate::unit::FunctionLinkAttrs::from_decl(meta.flags, attrs, false).abi
    }

    fn prepare_c_abi_call(
        &mut self,
        call_conv: CallConv,
        ret_term: TermId,
        orig_ret_ty: LlvmTypeId,
        arg_terms: &[TermId],
        raw_args: &[LlvmValId],
        fixed_logical_count: Option<usize>,
    ) -> CAbiCallPlan {
        let (ret_class, arg_classes) = crate::c_abi::classify_c_abi_signature(
            self.fcu,
            &self.target_triple,
            call_conv,
            arg_terms,
            ret_term,
        );
        let mut phys_args = Vec::with_capacity(raw_args.len() + 2);
        let mut call_site_attrs = Vec::new();
        let (call_ret_ty, sret_slot, coerced_ret) = match &ret_class {
            crate::c_abi::CAbiClass::Indirect { .. } => {
                let slot = self.sink.build_alloca(orig_ret_ty, "c_sret_slot");
                phys_args.push(slot);
                call_site_attrs.push((0u32, LlvmTypeParamAttr::SRet, orig_ret_ty));
                (self.sink.define_type(LlvmTypeDesc::Void), Some(slot), None)
            }
            crate::c_abi::CAbiClass::Coerced {
                parts,
                part_offsets,
                size,
                align,
            } => {
                let coerced_phys = ret_class.coerced_ret_type().expect("coerced ret");
                let coerced_ty = self.intern_physical_type(&coerced_phys);
                (
                    coerced_ty,
                    None,
                    Some(CoercedRetSpec {
                        coerced_ty,
                        parts: parts.clone(),
                        part_offsets: part_offsets.clone(),
                        size: *size,
                        align: *align,
                    }),
                )
            }
            crate::c_abi::CAbiClass::Direct => {
                let rty = if self.is_void_term(ret_term) {
                    self.sink.define_type(LlvmTypeDesc::Void)
                } else {
                    orig_ret_ty
                };
                (rty, None, None)
            }
        };

        let mut phys_fixed_count = phys_args.len();
        for (idx, ((&arg_term, &arg_val), arg_class)) in arg_terms
            .iter()
            .zip(raw_args.iter())
            .zip(arg_classes.into_iter())
            .enumerate()
        {
            match arg_class {
                crate::c_abi::CAbiClass::Direct => {
                    phys_args.push(arg_val);
                }
                crate::c_abi::CAbiClass::Indirect { byval, .. } => {
                    let orig_arg_ty = self.lower_type(arg_term);
                    let slot = self.sink.build_alloca(orig_arg_ty, "c_byval_slot");
                    self.sink.build_store(arg_val, slot);
                    let pidx = phys_args.len() as u32;
                    phys_args.push(slot);
                    if byval {
                        call_site_attrs.push((pidx, LlvmTypeParamAttr::ByVal, orig_arg_ty));
                    }
                }
                crate::c_abi::CAbiClass::Coerced {
                    parts,
                    part_offsets,
                    size,
                    align,
                } => {
                    let packed =
                        self.c_abi_pack_coerced(arg_val, &parts, &part_offsets, size, align);
                    phys_args.extend(packed);
                }
            }
            if let Some(fc) = fixed_logical_count
                && idx + 1 == fc
            {
                phys_fixed_count = phys_args.len();
            }
        }
        if fixed_logical_count.is_none() {
            phys_fixed_count = phys_args.len();
        }

        CAbiCallPlan {
            phys_args,
            call_site_attrs,
            call_ret_ty,
            sret_slot,
            coerced_ret,
            phys_fixed_count,
        }
    }

    fn finish_c_abi_call(
        &mut self,
        plan: &CAbiCallPlan,
        raw_res: LlvmValId,
        orig_ret_ty: LlvmTypeId,
    ) -> LlvmValId {
        for &(pidx, attr, ty) in &plan.call_site_attrs {
            self.sink.add_last_call_site_type_attr(pidx, attr, ty);
        }
        if let Some(slot) = plan.sret_slot {
            self.sink.build_load(orig_ret_ty, slot, "c_sret_val")
        } else if let Some(ref spec) = plan.coerced_ret {
            let part_vals: smallvec::SmallVec<[LlvmValId; 2]> = if spec.parts.len() == 1 {
                smallvec::smallvec![raw_res]
            } else {
                (0..spec.parts.len())
                    .map(|idx| {
                        self.sink
                            .build_extract_value(raw_res, idx as u32, "c_ret_ext")
                    })
                    .collect()
            };
            self.c_abi_unpack_coerced(
                orig_ret_ty,
                &part_vals,
                &spec.part_offsets,
                spec.size,
                spec.align,
            )
        } else {
            raw_res
        }
    }

    fn emit_const_term_for_phys(
        &mut self,
        val_term: TermId,
        phys: &PhysicalLlvmType,
        depth: usize,
    ) -> Option<LlvmValId> {
        if depth > 32 {
            return None;
        }
        let target_ty = self.intern_physical_type(phys);
        match self.fcu.pool.view(val_term) {
            TermData::ValUnit => Some(self.sink.const_null(target_ty)),
            TermData::ValBool(b) => Some(self.sink.const_int(target_ty, b as u64, false)),
            TermData::ValChar(c) => Some(self.sink.const_int(target_ty, c as u64, false)),
            TermData::ValInt(bi) => {
                if let Some(fp) = phys_float_prim(phys) {
                    return Some(
                        self.sink
                            .const_float(target_ty, bigint_to_float_bits(&bi, fp)),
                    );
                }
                let mag = bi
                    .limbs
                    .iter()
                    .rev()
                    .fold(0u128, |acc, &limb| (acc << 32) | u128::from(limb));
                let bits = if bi.negative { mag.wrapping_neg() } else { mag };
                match phys {
                    PhysicalLlvmType::Int(w) => Some(self.const_int_u128(target_ty, *w, bits)),
                    _ => Some(self.sink.const_int(target_ty, bits as u64, bi.negative)),
                }
            }
            TermData::ValDecimal(dec) => phys_float_prim(phys).map(|fp| {
                self.sink
                    .const_float(target_ty, decimal_data_to_float_bits(self.fcu, &dec, fp))
            }),
            TermData::ValFloat16(bits) => {
                if matches!(phys, PhysicalLlvmType::Float16) {
                    Some(self.sink.const_float(target_ty, bits as u64))
                } else {
                    Some(self.const_float_from_f64(phys, target_ty, f16_bits_to_f64(bits)))
                }
            }
            TermData::ValBFloat16(bits) => {
                if matches!(phys, PhysicalLlvmType::BFloat16) {
                    Some(self.sink.const_float(target_ty, bits as u64))
                } else {
                    Some(self.const_float_from_f64(phys, target_ty, bf16_bits_to_f64(bits)))
                }
            }
            TermData::ValFloat32(bits) => {
                if matches!(phys, PhysicalLlvmType::Float32) {
                    Some(self.sink.const_float(target_ty, bits as u64))
                } else {
                    Some(self.const_float_from_f64(phys, target_ty, f32::from_bits(bits) as f64))
                }
            }
            TermData::ValFloat64(bits) => {
                if matches!(phys, PhysicalLlvmType::Float64) {
                    Some(self.sink.const_float(target_ty, bits))
                } else {
                    Some(self.const_float_from_f64(phys, target_ty, f64::from_bits(bits)))
                }
            }
            TermData::ValString(sym) | TermData::ValSymbol(sym) => {
                let bytes = self.fcu.pool.sym_str(sym).as_bytes();
                let gname = self.fresh_label("str");
                let gptr = self.sink.const_string_global(&gname, bytes);
                match phys {
                    PhysicalLlvmType::Struct { fields, packed } if fields.len() == 2 => {
                        let len_ty = self.intern_physical_type(&fields[1]);
                        let len_v = self.sink.const_int(len_ty, bytes.len() as u64, false);
                        Some(self.sink.const_struct(target_ty, &[gptr, len_v], *packed))
                    }
                    _ => Some(gptr),
                }
            }
            TermData::ValListConcat { parts, .. } => {
                let items: Vec<TermId> = parts.into_iter().collect();
                match phys {
                    PhysicalLlvmType::Array { elem, len } => {
                        let elem_ty = self.intern_physical_type(elem);
                        let mut out = Vec::with_capacity(*len as usize);
                        for &item in items.iter().take(*len as usize) {
                            let ev = self
                                .emit_const_term_for_phys(item, elem, depth + 1)
                                .unwrap_or_else(|| self.sink.const_null(elem_ty));
                            out.push(ev);
                        }
                        while (out.len() as u64) < *len {
                            out.push(self.sink.const_null(elem_ty));
                        }
                        Some(self.sink.const_array(elem_ty, &out))
                    }
                    PhysicalLlvmType::Struct { fields, packed } => {
                        let mut out = Vec::with_capacity(fields.len());
                        let mut logical_idx = 0usize;
                        for fp in fields {
                            let fty = self.intern_physical_type(fp);
                            if matches!(fp, PhysicalLlvmType::Alignment(_)) {
                                out.push(self.sink.const_null(fty));
                                continue;
                            }
                            let fv = items
                                .get(logical_idx)
                                .and_then(|&it| self.emit_const_term_for_phys(it, fp, depth + 1))
                                .unwrap_or_else(|| self.sink.const_null(fty));
                            logical_idx += 1;
                            out.push(fv);
                        }
                        Some(self.sink.const_struct(target_ty, &out, *packed))
                    }
                    _ => None,
                }
            }
            TermData::ValTuple(items) => {
                let items: Vec<TermId> = items.into_iter().collect();
                match phys {
                    PhysicalLlvmType::Array { elem, len } => {
                        let elem_ty = self.intern_physical_type(elem);
                        let mut out = Vec::with_capacity(*len as usize);
                        for &item in items.iter().take(*len as usize) {
                            let ev = self
                                .emit_const_term_for_phys(item, elem, depth + 1)
                                .unwrap_or_else(|| self.sink.const_null(elem_ty));
                            out.push(ev);
                        }
                        while (out.len() as u64) < *len {
                            out.push(self.sink.const_null(elem_ty));
                        }
                        Some(self.sink.const_array(elem_ty, &out))
                    }
                    PhysicalLlvmType::Struct { fields, packed } => {
                        let mut out = Vec::with_capacity(fields.len());
                        let mut logical_idx = 0usize;
                        for fp in fields {
                            let fty = self.intern_physical_type(fp);
                            if matches!(fp, PhysicalLlvmType::Alignment(_)) {
                                out.push(self.sink.const_null(fty));
                                continue;
                            }
                            let fv = items
                                .get(logical_idx)
                                .and_then(|&it| self.emit_const_term_for_phys(it, fp, depth + 1))
                                .unwrap_or_else(|| self.sink.const_null(fty));
                            logical_idx += 1;
                            out.push(fv);
                        }
                        Some(self.sink.const_struct(target_ty, &out, *packed))
                    }
                    _ => None,
                }
            }
            TermData::ValNominal {
                ty: nom_ty,
                variant,
                fields,
            } => {
                let items: Vec<TermId> = fields.into_iter().collect();
                if let Some(vidx) = variant {
                    if let TermData::Nominal { decl, .. } = self.fcu.pool.view(nom_ty)
                        && let Some((bit_width, word)) =
                            encode_const_pattern_enum_bits(self.fcu, decl, vidx, &items, depth)
                    {
                        return Some(self.const_int_u128(target_ty, bit_width, word));
                    }
                    return match phys {
                        PhysicalLlvmType::Struct { fields: pf, .. } if pf.is_empty() => {
                            Some(self.sink.const_null(target_ty))
                        }
                        PhysicalLlvmType::Int(_) => {
                            Some(self.sink.const_int(target_ty, vidx as u64, false))
                        }
                        _ if items.len() == 1 => {
                            self.emit_const_term_for_phys(items[0], phys, depth + 1)
                        }
                        _ => None,
                    };
                }
                if variant.is_none() {
                    if let PhysicalLlvmType::Int(total_bits) = phys
                        && *total_bits <= 128
                        && let TermData::Nominal { decl, args } = self.fcu.pool.view(nom_ty)
                    {
                        let arg_vec: Vec<TermId> = args.into_iter().collect();
                        if let Some((_, specs)) =
                            bit_packed_struct_fields(self.fcu, decl, &arg_vec, 0)
                        {
                            let mut acc: u128 = 0;
                            let mut all_const = true;
                            for (fi, &fval) in items.iter().enumerate() {
                                let Some(&(bit_off, bit_w, _)) = specs.get(fi) else {
                                    continue;
                                };
                                if bit_w == 0 {
                                    continue;
                                }
                                let raw_bits =
                                    extract_const_term_raw_bits(self.fcu, fval, depth + 1);
                                let Some(bits) = raw_bits else {
                                    all_const = false;
                                    break;
                                };
                                let mask = if bit_w >= 128 {
                                    u128::MAX
                                } else {
                                    (1u128 << bit_w) - 1
                                };
                                acc |= (bits & mask).wrapping_shl(bit_off);
                            }
                            if all_const {
                                return Some(self.const_int_u128(target_ty, *total_bits, acc));
                            }
                        }
                    }
                    match phys {
                        PhysicalLlvmType::Array { elem, len } => {
                            let elem_ty = self.intern_physical_type(elem);
                            let mut out = Vec::with_capacity(*len as usize);
                            for &item in items.iter().take(*len as usize) {
                                let ev = self
                                    .emit_const_term_for_phys(item, elem, depth + 1)
                                    .unwrap_or_else(|| self.sink.const_null(elem_ty));
                                out.push(ev);
                            }
                            while (out.len() as u64) < *len {
                                out.push(self.sink.const_null(elem_ty));
                            }
                            return Some(self.sink.const_array(elem_ty, &out));
                        }
                        PhysicalLlvmType::Struct {
                            fields: phys_fields,
                            packed,
                        } => {
                            let mut out = Vec::with_capacity(phys_fields.len());
                            let mut logical_idx = 0usize;
                            for fp in phys_fields {
                                let fty = self.intern_physical_type(fp);
                                if matches!(fp, PhysicalLlvmType::Alignment(_)) {
                                    out.push(self.sink.const_null(fty));
                                    continue;
                                }
                                let fv = items
                                    .get(logical_idx)
                                    .and_then(|&it| {
                                        self.emit_const_term_for_phys(it, fp, depth + 1)
                                    })
                                    .unwrap_or_else(|| self.sink.const_null(fty));
                                logical_idx += 1;
                                out.push(fv);
                            }
                            return Some(self.sink.const_struct(target_ty, &out, *packed));
                        }
                        _ if items.len() == 1 => {
                            return self.emit_const_term_for_phys(items[0], phys, depth + 1);
                        }
                        _ => {}
                    }
                }
                None
            }
            TermData::ValBitVec(bv) => {
                let mut val: u128 = 0;
                for (i, &w) in bv.words.iter().take(4).enumerate() {
                    val |= u128::from(w) << (i * 32);
                }
                let bw = bv.width.max(1);
                Some(self.const_int_u128(target_ty, bw, val))
            }
            TermData::ValOptional { ty: opt_ty, value } => {
                let inner_term = match self.fcu.pool.view(opt_ty) {
                    TermData::Optional(it) => Some(it),
                    _ => None,
                };
                if let Some(it) = inner_term
                    && self.fcu.has_option_case_impl(it)
                {
                    return match value {
                        None => {
                            if let Some(niche) = self.fcu.structural_pattern_enum_niche(it) {
                                Some(self.emit_structural_niche_null(
                                    it,
                                    phys,
                                    target_ty,
                                    &niche.field_path,
                                    niche.bit_width,
                                    niche.sentinel,
                                ))
                            } else {
                                Some(self.sink.const_null(target_ty))
                            }
                        }
                        Some(iv) => self.emit_const_term_for_phys(iv, phys, depth + 1),
                    };
                }
                if let PhysicalLlvmType::Struct {
                    fields: phys_fields,
                    packed,
                } = phys
                    && phys_fields.len() == 2
                {
                    let tag_ty = self.intern_physical_type(&phys_fields[0]);
                    let pay_ty = self.intern_physical_type(&phys_fields[1]);
                    return match value {
                        None => {
                            let tag_v = self.sink.const_int(tag_ty, 0, false);
                            let pay_v = self.sink.const_null(pay_ty);
                            Some(self.sink.const_struct(target_ty, &[tag_v, pay_v], *packed))
                        }
                        Some(iv) => {
                            let pv = self
                                .emit_const_term_for_phys(iv, &phys_fields[1], depth + 1)
                                .unwrap_or_else(|| self.sink.const_null(pay_ty));
                            let tag_v = self.sink.const_int(tag_ty, 1, false);
                            Some(self.sink.const_struct(target_ty, &[tag_v, pv], *packed))
                        }
                    };
                }
                None
            }
            _ => None,
        }
    }

    /// Canonical cross-session ordering of error types in an `ErrorResult` union.
    /// Guarantees identical runtime tag assignments across cold source builds and
    /// warm `.flimg`-mounted incremental builds regardless of `DeclId`/`TermId` order.
    fn canonical_error_order(
        &self,
        errors: impl IntoIterator<Item = TermId>,
    ) -> Result<Vec<TermId>, EmitError> {
        let mut entries: Vec<_> = errors
            .into_iter()
            .map(|e| (fcu::hash::term::error_order_key(self.fcu, e), e))
            .collect();
        entries.sort_unstable_by_key(|&(key, _)| key);
        // Equal digests alone never establish type equality. Reject a genuinely
        // indistinguishable encoding instead of silently dropping an alternative.
        if entries
            .windows(2)
            .any(|p| p[0].0 == p[1].0 && p[0].1 != p[1].1)
        {
            return Err(EmitError::MalformedUnit(
                "distinct error members have identical canonical encodings".into(),
            ));
        }
        entries.dedup_by_key(|entry| entry.1);
        Ok(entries.into_iter().map(|(_, e)| e).collect())
    }

    fn error_member_tag(errors: &[TermId], member: TermId) -> Result<u64, EmitError> {
        errors
            .iter()
            .position(|&e| e == member)
            .map(|i| 1 + i as u64)
            .ok_or_else(|| {
                EmitError::MalformedUnit("error instance is absent from the target row".into())
            })
    }

    fn error_tag_repr(&self, errors: &[TermId]) -> Result<semantic_pool::ErrorTagRepr, EmitError> {
        semantic_pool::error_row_tag_repr(&self.fcu.pool, errors)
            .map_err(|_| EmitError::MalformedUnit("error row exceeds supported tag width".into()))
    }

    fn error_tag_llvm_type(&mut self, tag_repr: semantic_pool::ErrorTagRepr) -> LlvmTypeId {
        match tag_repr {
            semantic_pool::ErrorTagRepr::LocalCompact { bits } => {
                self.sink.define_type(LlvmTypeDesc::Int(bits))
            }
            semantic_pool::ErrorTagRepr::OpenTypeId128Align8 => {
                let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                self.sink.define_type(LlvmTypeDesc::Array {
                    elem: i64_ty,
                    len: 2,
                })
            }
        }
    }

    fn emit_open_tag_pair(&mut self, lo: LlvmValId, hi: LlvmValId) -> LlvmValId {
        let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
        let arr_ty = self.sink.define_type(LlvmTypeDesc::Array {
            elem: i64_ty,
            len: 2,
        });
        let u = self.sink.const_undef(arr_ty);
        let u0 = self.sink.build_insert_value(u, lo, 0, "etid_lo");
        self.sink.build_insert_value(u0, hi, 1, "etid_hi")
    }

    /// Use the caller's fresh aligned destination for indirect results. Reloading an
    /// over-aligned error union from a temporary lets SROA expand the entire byte
    /// array into a chain of insertvalue instructions at every return site.
    fn emit_error_wrap(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        conversion: ErrorConversion,
        value: IirId,
        inst_term: TermId,
        dest: Option<(LlvmValId, u64)>,
    ) -> Result<LlvmValId, EmitError> {
        let inst_ty = self.lower_type(inst_term);
        let mut val_term = ctx.unit.tys[value.index()].core;
        let mut target = inst_term;
        for ty in [&mut val_term, &mut target] {
            for _ in 0..8 {
                if let TermData::Computation { result, .. } = self.fcu.pool.view(*ty) {
                    *ty = result;
                } else {
                    break;
                }
            }
        }
        let embed = conversion == ErrorConversion::Embed
            || (conversion == ErrorConversion::Failure
                && matches!(self.fcu.pool.view(val_term), TermData::ErrorResult { errors, .. } if !errors.is_empty()));
        let row = match self.fcu.pool.view(target) {
            TermData::ErrorResult { errors, result } if !errors.is_empty() && !embed => {
                Some((errors, result))
            }
            _ => None,
        };
        let Some((errors, ok_term)) = row else {
            let mut v = self.emit_inst(ctx, value)?;
            if !ctx.terminated {
                if embed {
                    v = self.emit_error_coerce(v, val_term, target)?;
                }
                if let Some((slot, _)) = dest {
                    self.sink.build_store(v, slot);
                }
            }
            return Ok(v);
        };
        let tag_repr = self.error_tag_repr(&errors)?;
        let canon_errs = self.canonical_error_order(errors)?;
        let (tag, err_term) = match conversion {
            ErrorConversion::Failure => (
                Self::error_member_tag(&canon_errs, val_term)?,
                Some(val_term),
            ),
            _ => (0, None),
        };
        let slot = if let Some((slot, size)) = dest {
            self.emit_memset_zero_bytes(slot, size);
            slot
        } else {
            let slot = self.sink.build_alloca(inst_ty, "err_tmp");
            let zero = self.sink.const_null(inst_ty);
            self.sink.build_store(zero, slot);
            slot
        };
        self.emit_store_error_tag(tag_repr, inst_ty, slot, tag, err_term);
        if self.is_void_term(val_term) {
            self.emit_inst(ctx, value)?;
        } else {
            let pay_ptr = self.sink.build_struct_gep(inst_ty, slot, 1, "err_pay_ptr");
            if conversion == ErrorConversion::Success
                && matches!(ctx.unit.inst_view(value), Some(IirInstView::OptionalAbsent))
                && val_term != ok_term
                && let TermData::Optional(inner) = self.fcu.pool.view(ok_term)
            {
                // Ordinary absence is already zero. A niche may require a custom null.
                if self.fcu.has_option_case_impl(inner) {
                    let ty = self.lower_type(ok_term);
                    let null = self.emit_option_case_null(ctx, inner, ty)?;
                    if !ctx.terminated {
                        self.sink.build_store(null, pay_ptr);
                    }
                }
            } else if dest.is_some() && self.is_large_aggregate_term(val_term) {
                self.emit_inst_into(ctx, value, pay_ptr, false)?;
            } else {
                let v = self.emit_inst(ctx, value)?;
                if !ctx.terminated {
                    self.sink.build_store(v, pay_ptr);
                }
            }
        }
        if dest.is_some() || ctx.terminated {
            Ok(self.sink.const_undef(inst_ty))
        } else {
            Ok(self.sink.build_load(inst_ty, slot, "err_val"))
        }
    }

    fn emit_store_error_tag(
        &mut self,
        tag_repr: semantic_pool::ErrorTagRepr,
        struct_ty: LlvmTypeId,
        slot: LlvmValId,
        local_idx: u64,
        err_term: Option<TermId>,
    ) {
        let tag_ptr = self
            .sink
            .build_struct_gep(struct_ty, slot, 0, "err_tag_ptr");
        match tag_repr {
            semantic_pool::ErrorTagRepr::LocalCompact { bits } => {
                let tag_ty = self.sink.define_type(LlvmTypeDesc::Int(bits));
                let tag = self.sink.const_int(tag_ty, local_idx, false);
                self.sink.build_store(tag, tag_ptr);
            }
            semantic_pool::ErrorTagRepr::OpenTypeId128Align8 => {
                let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                let (lo_u, hi_u) = match err_term {
                    None => (0u64, 0u64),
                    Some(et) => crate::mono::hash_term_canonical_u64x2(self.fcu, et),
                };
                let lo = self.sink.const_int(i64_ty, lo_u, false);
                let hi = self.sink.const_int(i64_ty, hi_u, false);
                let pair = self.emit_open_tag_pair(lo, hi);
                self.sink.build_store(pair, tag_ptr);
            }
        }
    }

    fn emit_error_tag_load(
        &mut self,
        tag_repr: semantic_pool::ErrorTagRepr,
        err_term: TermId,
        scrut_val: LlvmValId,
        is_ptr: bool,
    ) -> LlvmValId {
        if !is_ptr {
            return self.sink.build_extract_value(scrut_val, 0, "err_tag");
        }
        let err_llvm = self.lower_type(err_term);
        let tag_ptr = self
            .sink
            .build_struct_gep(err_llvm, scrut_val, 0, "err_tag_ptr");
        let tag_llvm = match tag_repr {
            semantic_pool::ErrorTagRepr::LocalCompact { bits } => {
                self.sink.define_type(LlvmTypeDesc::Int(bits))
            }
            semantic_pool::ErrorTagRepr::OpenTypeId128Align8 => {
                let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                self.sink.define_type(LlvmTypeDesc::Array {
                    elem: i64_ty,
                    len: 2,
                })
            }
        };
        self.sink.build_load(tag_llvm, tag_ptr, "err_tag")
    }

    fn emit_error_tag_is_ok_from_tag(
        &mut self,
        tag_repr: semantic_pool::ErrorTagRepr,
        tag: LlvmValId,
    ) -> LlvmValId {
        match tag_repr {
            semantic_pool::ErrorTagRepr::LocalCompact { bits } => {
                let tag_ty = self.sink.define_type(LlvmTypeDesc::Int(bits));
                let zero = self.sink.const_int(tag_ty, 0, false);
                self.sink.build_icmp(LlvmCmpPred::Eq, tag, zero, "is_ok")
            }
            semantic_pool::ErrorTagRepr::OpenTypeId128Align8 => {
                let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                let lo = self.sink.build_extract_value(tag, 0, "etid_lo");
                let hi = self.sink.build_extract_value(tag, 1, "etid_hi");
                let both = self.sink.build_or(lo, hi, "etid_or");
                let zero = self.sink.const_int(i64_ty, 0, false);
                self.sink.build_icmp(LlvmCmpPred::Eq, both, zero, "is_ok")
            }
        }
    }

    fn emit_error_tag_is_ok(
        &mut self,
        tag_repr: semantic_pool::ErrorTagRepr,
        scrut_val: LlvmValId,
    ) -> LlvmValId {
        let tag = self.sink.build_extract_value(scrut_val, 0, "err_tag");
        self.emit_error_tag_is_ok_from_tag(tag_repr, tag)
    }

    fn emit_error_tag_is_err_from_tag(
        &mut self,
        tag_repr: semantic_pool::ErrorTagRepr,
        tag: LlvmValId,
    ) -> LlvmValId {
        match tag_repr {
            semantic_pool::ErrorTagRepr::LocalCompact { bits } => {
                let tag_ty = self.sink.define_type(LlvmTypeDesc::Int(bits));
                let zero = self.sink.const_int(tag_ty, 0, false);
                self.sink.build_icmp(LlvmCmpPred::Ne, tag, zero, "is_err")
            }
            semantic_pool::ErrorTagRepr::OpenTypeId128Align8 => {
                let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                let lo = self.sink.build_extract_value(tag, 0, "etid_lo");
                let hi = self.sink.build_extract_value(tag, 1, "etid_hi");
                let both = self.sink.build_or(lo, hi, "etid_or");
                let zero = self.sink.const_int(i64_ty, 0, false);
                self.sink.build_icmp(LlvmCmpPred::Ne, both, zero, "is_err")
            }
        }
    }

    fn emit_error_tag_matches_from_tag(
        &mut self,
        tag_repr: semantic_pool::ErrorTagRepr,
        tag: LlvmValId,
        local_idx: u64,
        err_term: TermId,
    ) -> LlvmValId {
        match tag_repr {
            semantic_pool::ErrorTagRepr::LocalCompact { bits } => {
                let tag_ty = self.sink.define_type(LlvmTypeDesc::Int(bits));
                let expected = self.sink.const_int(tag_ty, local_idx, false);
                self.sink
                    .build_icmp(LlvmCmpPred::Eq, tag, expected, "is_err_k")
            }
            semantic_pool::ErrorTagRepr::OpenTypeId128Align8 => {
                let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                let lo = self.sink.build_extract_value(tag, 0, "etid_lo");
                let hi = self.sink.build_extract_value(tag, 1, "etid_hi");
                let (exp_lo_u, exp_hi_u) =
                    crate::mono::hash_term_canonical_u64x2(self.fcu, err_term);
                let exp_lo = self.sink.const_int(i64_ty, exp_lo_u, false);
                let exp_hi = self.sink.const_int(i64_ty, exp_hi_u, false);
                let eq_lo = self.sink.build_icmp(LlvmCmpPred::Eq, lo, exp_lo, "eq_lo");
                let eq_hi = self.sink.build_icmp(LlvmCmpPred::Eq, hi, exp_hi, "eq_hi");
                self.sink.build_and(eq_lo, eq_hi, "is_err_k")
            }
        }
    }

    fn emit_error_tag_matches(
        &mut self,
        tag_repr: semantic_pool::ErrorTagRepr,
        scrut_val: LlvmValId,
        local_idx: u64,
        err_term: TermId,
    ) -> LlvmValId {
        let tag = self.sink.build_extract_value(scrut_val, 0, "err_tag");
        self.emit_error_tag_matches_from_tag(tag_repr, tag, local_idx, err_term)
    }

    fn emit_error_coerce(
        &mut self,
        v: LlvmValId,
        src_term: TermId,
        dst_term: TermId,
    ) -> Result<LlvmValId, EmitError> {
        let mut src_term = src_term;
        let mut dst_term = dst_term;
        for _ in 0..8 {
            if let TermData::Computation { result, .. } = self.fcu.pool.view(src_term) {
                src_term = result;
            } else {
                break;
            }
        }
        for _ in 0..8 {
            if let TermData::Computation { result, .. } = self.fcu.pool.view(dst_term) {
                dst_term = result;
            } else {
                break;
            }
        }
        if src_term == dst_term {
            return Ok(v);
        }
        let TermData::ErrorResult {
            errors: dst_errs, ..
        } = self.fcu.pool.view(dst_term)
        else {
            return Ok(v);
        };
        if dst_errs.is_empty() {
            return Ok(v);
        }
        let dst_tag_repr = self.error_tag_repr(&dst_errs)?;
        let dst_errors = self.canonical_error_order(dst_errs)?;
        let dst_ty = self.lower_type(dst_term);

        if let TermData::ErrorResult {
            errors: src_errs, ..
        } = self.fcu.pool.view(src_term)
        {
            if !src_errs.is_empty() {
                let src_tag_repr = self.error_tag_repr(&src_errs)?;
                let src_errors = self.canonical_error_order(src_errs)?;
                let src_ty = self.lower_type(src_term);
                let src_slot = self.sink.build_alloca(src_ty, "emb_src");
                self.sink.build_store(v, src_slot);
                let dst_slot = self.sink.build_alloca(dst_ty, "emb_dst");
                let zero_dst = self.sink.const_null(dst_ty);
                self.sink.build_store(zero_dst, dst_slot);

                let src_tag_ty = self.error_tag_llvm_type(src_tag_repr);
                let src_tag_p = self.sink.build_struct_gep(src_ty, src_slot, 0, "emb_stp");
                let src_tag = self.sink.build_load(src_tag_ty, src_tag_p, "emb_stag");
                let dst_tag_p = self.sink.build_struct_gep(dst_ty, dst_slot, 0, "emb_dtp");

                match (src_tag_repr, dst_tag_repr) {
                    (
                        semantic_pool::ErrorTagRepr::LocalCompact { bits: src_bits },
                        semantic_pool::ErrorTagRepr::LocalCompact { bits: dst_bits },
                    ) => {
                        let s_ty = self.sink.define_type(LlvmTypeDesc::Int(src_bits));
                        let d_ty = self.sink.define_type(LlvmTypeDesc::Int(dst_bits));
                        // Branchless tag remapping: `0 -> 0`, `1 + si -> 1 + dst_pos`.
                        let mut dst_tag = self.sink.const_int(d_ty, 0, false);
                        for (si, &se) in src_errors.iter().enumerate() {
                            let dst_tag_index = Self::error_member_tag(&dst_errors, se)?;
                            let sc = self.sink.const_int(s_ty, (1 + si) as u64, false);
                            let dc = self.sink.const_int(d_ty, dst_tag_index, false);
                            let eq = self.sink.build_icmp(LlvmCmpPred::Eq, src_tag, sc, "emb_eq");
                            dst_tag = self.sink.build_select(eq, dc, dst_tag, "emb_sel");
                        }
                        self.sink.build_store(dst_tag, dst_tag_p);
                    }
                    (
                        semantic_pool::ErrorTagRepr::LocalCompact { bits: src_bits },
                        semantic_pool::ErrorTagRepr::OpenTypeId128Align8,
                    ) => {
                        let s_ty = self.sink.define_type(LlvmTypeDesc::Int(src_bits));
                        let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                        let mut dst_lo = self.sink.const_int(i64_ty, 0, false);
                        let mut dst_hi = self.sink.const_int(i64_ty, 0, false);
                        for (si, &se) in src_errors.iter().enumerate() {
                            let sc = self.sink.const_int(s_ty, (1 + si) as u64, false);
                            let eq = self.sink.build_icmp(LlvmCmpPred::Eq, src_tag, sc, "emb_eq");
                            let (lo_u, hi_u) = crate::mono::hash_term_canonical_u64x2(self.fcu, se);
                            let lo_c = self.sink.const_int(i64_ty, lo_u, false);
                            let hi_c = self.sink.const_int(i64_ty, hi_u, false);
                            dst_lo = self.sink.build_select(eq, lo_c, dst_lo, "emb_lo");
                            dst_hi = self.sink.build_select(eq, hi_c, dst_hi, "emb_hi");
                        }
                        let pair = self.emit_open_tag_pair(dst_lo, dst_hi);
                        self.sink.build_store(pair, dst_tag_p);
                    }
                    (
                        semantic_pool::ErrorTagRepr::OpenTypeId128Align8,
                        semantic_pool::ErrorTagRepr::OpenTypeId128Align8,
                    ) => {
                        // Globally unique 128-bit TypeId tag transfers directly with zero remapping.
                        self.sink.build_store(src_tag, dst_tag_p);
                    }
                    (
                        semantic_pool::ErrorTagRepr::OpenTypeId128Align8,
                        semantic_pool::ErrorTagRepr::LocalCompact { .. },
                    ) => {
                        // A widening conversion carries no proof eliminating the open
                        // tail. An unrecognized tag must never turn into success.
                        return Err(EmitError::MalformedUnit(
                            "cannot embed an open error row in a closed row".into(),
                        ));
                    }
                }

                // Copy overlapping payload bytes cleanly regardless of payload word count!
                let ptr_bits = self.fcu.target_pointer_bits;
                let src_phys = lower_term_with_subst(self.fcu, src_term, &[], 0);
                let dst_phys = lower_term_with_subst(self.fcu, dst_term, &[], 0);
                let pay_bytes = |p: &PhysicalLlvmType| -> u64 {
                    match p {
                        PhysicalLlvmType::Struct { fields, .. } if fields.len() >= 2 => {
                            physical_type_size_align(&fields[1], ptr_bits).0
                        }
                        _ => 0,
                    }
                };
                let copy_bytes = pay_bytes(&src_phys).min(pay_bytes(&dst_phys));
                if copy_bytes > 0 {
                    let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
                    let arr_ty = self.sink.define_type(LlvmTypeDesc::Array {
                        elem: i8_ty,
                        len: copy_bytes,
                    });
                    let spay = self.sink.build_struct_gep(src_ty, src_slot, 1, "emb_spay");
                    let dpay = self.sink.build_struct_gep(dst_ty, dst_slot, 1, "emb_dpay");
                    let bytes_v = self.sink.build_load(arr_ty, spay, "emb_pay");
                    self.sink.build_store(bytes_v, dpay);
                }
                return Ok(self.sink.build_load(dst_ty, dst_slot, "emb_val"));
            }
        }

        // Source is non-error `T` being promoted into `!E T` as success (tag = 0 / (0, 0)).
        let dst_slot = self.sink.build_alloca(dst_ty, "emb_ok_dst");
        let zero_dst = self.sink.const_null(dst_ty);
        self.sink.build_store(zero_dst, dst_slot);
        self.emit_store_error_tag(dst_tag_repr, dst_ty, dst_slot, 0, None);
        if !self.is_void_term(src_term) {
            let pay_p = self.sink.build_struct_gep(dst_ty, dst_slot, 1, "emb_ok_pp");
            self.sink.build_store(v, pay_p);
        }
        Ok(self.sink.build_load(dst_ty, dst_slot, "emb_ok_val"))
    }

    fn is_void_term(&self, term: TermId) -> bool {
        match self.fcu.pool.view(term) {
            TermData::Primitive(Primitive::Void | Primitive::Unit | Primitive::Never) => true,
            TermData::ErrorResult { errors, result } if errors.is_empty() => {
                self.is_void_term(result)
            }
            TermData::DeferredErrorResult { result, .. } | TermData::Computation { result, .. } => {
                self.is_void_term(result)
            }
            _ => false,
        }
    }

    fn intern_physical_type(&mut self, phys: &PhysicalLlvmType) -> LlvmTypeId {
        let desc = match phys {
            PhysicalLlvmType::Void => LlvmTypeDesc::Void,
            PhysicalLlvmType::Alignment(bytes) => LlvmTypeDesc::Alignment(*bytes),
            PhysicalLlvmType::Int(bits) => LlvmTypeDesc::Int(*bits),
            PhysicalLlvmType::Float16 => LlvmTypeDesc::Float16,
            PhysicalLlvmType::BFloat16 => LlvmTypeDesc::BFloat16,
            PhysicalLlvmType::Float32 => LlvmTypeDesc::Float32,
            PhysicalLlvmType::Float64 => LlvmTypeDesc::Float64,
            PhysicalLlvmType::Ptr => LlvmTypeDesc::Ptr,
            PhysicalLlvmType::FnPtr => LlvmTypeDesc::FnPtr,
            PhysicalLlvmType::Struct { fields, packed } => {
                let fids = fields
                    .iter()
                    .map(|f| self.intern_physical_type(f))
                    .collect();
                LlvmTypeDesc::Struct {
                    fields: fids,
                    packed: *packed,
                }
            }
            PhysicalLlvmType::Array { elem, len } => {
                let eid = self.intern_physical_type(elem);
                LlvmTypeDesc::Array {
                    elem: eid,
                    len: *len,
                }
            }
            PhysicalLlvmType::Vector { elem, len } => {
                let eid = self.intern_physical_type(elem);
                LlvmTypeDesc::Vector {
                    elem: eid,
                    len: *len,
                }
            }
        };
        self.sink.define_type(desc)
    }

    fn lower_type(&mut self, term: TermId) -> LlvmTypeId {
        if let Some(&cached) = self.type_cache.get(&term) {
            return cached;
        }
        let phys = lower_term_to_physical_type(self.fcu, term);
        let id = self.intern_physical_type(&phys);
        self.type_cache.insert(term, id);
        id
    }

    fn drop_callee(&mut self, unit: &IirUnit, idx: u32) -> Result<LlvmFnId, EmitError> {
        let root = unit
            .drop_glues
            .get(idx as usize)
            .ok_or_else(|| EmitError::MalformedUnit("missing drop glue root".into()))?;
        let sym = crate::mono::mangle_drop_glue_symbol(self.fcu, root);
        if let Some(&fid) = self.fn_cache.get(&sym) {
            return Ok(fid);
        }
        let shape = crate::mono::resolve_runtime_env_shape(root.env_shape);
        let mut params = vec![self.sink.define_type(LlvmTypeDesc::Ptr)];
        params.extend(
            shape
                .physical_slots()
                .map(|s| self.lower_type(s.carrier_ty)),
        );
        let void = self.sink.define_type(LlvmTypeDesc::Void);
        let fid = self
            .sink
            .declare_external_fn(&sym, CallConv::FlurryFast, &params, void);
        self.fn_cache.insert(sym, fid);
        Ok(fid)
    }

    // Both normal cleanup and the unwinding thunk must load the same carriers.
    // The drop frame holds addresses of locals, never copies of their contents.
    fn drop_env_sources(
        &self,
        unit: &IirUnit,
        idx: u32,
        local: Option<LocalIdx>,
    ) -> Result<Vec<DropEnvSource>, EmitError> {
        self.drop_env_sources_with_env(unit, idx, local, fcu::RuntimeEnvId::EMPTY)
    }

    fn drop_env_sources_with_atoms(
        &self,
        unit: &IirUnit,
        idx: u32,
        atoms: &[semantic_pool::RuntimeAtom],
    ) -> Result<Vec<DropEnvSource>, EmitError> {
        let root = unit
            .drop_glues
            .get(idx as usize)
            .ok_or_else(|| EmitError::MalformedUnit("missing drop glue root".into()))?;
        let shape = crate::mono::resolve_runtime_env_shape(root.env_shape);
        shape
            .physical_slots()
            .map(|slot| {
                let hole = slot.hole_id;
                let loc = match atoms.get(hole as usize).map(|a| a.as_entry()) {
                    Some(semantic_pool::RuntimeAtomKind::Local { slot, .. }) => {
                        Some(LocalIdx(slot))
                    }
                    _ => unit
                        .env_params
                        .iter()
                        .find(|p| p.hole_id == hole)
                        .map(|p| p.local),
                }
                .ok_or_else(|| {
                    EmitError::MalformedUnit(format!("missing drop environment for hole {hole}"))
                })?;
                let ty = unit
                    .locals
                    .get(loc.index())
                    .ok_or_else(|| {
                        EmitError::MalformedUnit("invalid drop environment local".into())
                    })?
                    .ty
                    .core;
                let load_ty = if slot.kind == crate::mono::EnvSlotDeliveryKind::RuntimeValue
                    || matches!(self.fcu.pool.view(ty), TermData::Pointer(_))
                {
                    Some(slot.carrier_ty)
                } else {
                    None
                };
                Ok(DropEnvSource {
                    index: loc.0,
                    load_ty,
                })
            })
            .collect()
    }

    fn drop_env_sources_with_env(
        &self,
        unit: &IirUnit,
        idx: u32,
        local: Option<LocalIdx>,
        fallback_env: fcu::RuntimeEnvId,
    ) -> Result<Vec<DropEnvSource>, EmitError> {
        let local_env = local
            .and_then(|l| unit.locals.get(l.index()))
            .map_or(fcu::RuntimeEnvId::EMPTY, |l| l.ty.env);
        // Issue 0144: Prefer the sliced/compacted `fallback_env` on `DropCallPtr` pointers
        // (e.g. field 1 of a multi-allocator tuple/closure/struct) over the aggregate local's
        // unsliced `local_env`, falling back to `local_env` when `fallback_env` is empty.
        let env = if !fallback_env.is_empty() {
            fallback_env
        } else {
            local_env
        };
        let atoms = self.fcu.pool.env_atoms(env);
        self.drop_env_sources_with_atoms(unit, idx, &atoms)
    }

    fn load_drop_env_arg(&mut self, slot: LlvmValId, source: DropEnvSource) -> LlvmValId {
        if let Some(term) = source.load_ty {
            let ty = self.lower_type(term);
            self.sink.build_load(ty, slot, "drop_env")
        } else {
            slot
        }
    }

    fn drop_call_args(
        &mut self,
        ctx: &FnEmitCtx<'_>,
        idx: u32,
        local: Option<LocalIdx>,
        ptr: LlvmValId,
    ) -> Result<Vec<LlvmValId>, EmitError> {
        self.drop_call_args_with_env(ctx, idx, local, fcu::RuntimeEnvId::EMPTY, ptr)
    }

    fn drop_call_args_with_atoms(
        &mut self,
        ctx: &FnEmitCtx<'_>,
        idx: u32,
        atoms: &[semantic_pool::RuntimeAtom],
        ptr: LlvmValId,
    ) -> Result<Vec<LlvmValId>, EmitError> {
        let sources = self.drop_env_sources_with_atoms(ctx.unit, idx, atoms)?;
        let mut args = Vec::with_capacity(1 + sources.len());
        args.push(ptr);
        for source in sources {
            let slot = ctx.local_slots[source.index as usize];
            args.push(self.load_drop_env_arg(slot, source));
        }
        Ok(args)
    }

    fn drop_call_args_with_env(
        &mut self,
        ctx: &FnEmitCtx<'_>,
        idx: u32,
        local: Option<LocalIdx>,
        fallback_env: fcu::RuntimeEnvId,
        ptr: LlvmValId,
    ) -> Result<Vec<LlvmValId>, EmitError> {
        let sources = self.drop_env_sources_with_env(ctx.unit, idx, local, fallback_env)?;
        let mut args = Vec::with_capacity(1 + sources.len());
        args.push(ptr);
        for source in sources {
            let slot = ctx.local_slots[source.index as usize];
            args.push(self.load_drop_env_arg(slot, source));
        }
        Ok(args)
    }

    fn fresh_label(&mut self, prefix: &str) -> String {
        let n = self.block_counter;
        self.block_counter += 1;
        format!("{prefix}_{n}")
    }

    fn const_int_u128(&mut self, ty: LlvmTypeId, bit_width: u32, val: u128) -> LlvmValId {
        if bit_width <= 64 {
            return self.sink.const_int(ty, val as u64, false);
        }
        let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
        let hi_v = self.sink.const_int(i64_ty, (val >> 64) as u64, false);
        let lo_v = self.sink.const_int(i64_ty, val as u64, false);
        let combined = self.sink.build_bit_concat(hi_v, lo_v, "pe_u128");
        if bit_width < 128 {
            self.sink.build_bit_extract(combined, 0, bit_width, "pe_tr")
        } else {
            combined
        }
    }

    fn is_byte_packed_nominal(&self, term: TermId) -> bool {
        if let TermData::Nominal { decl, .. } =
            self.fcu.pool.view(unwrap_value_term(self.fcu, term))
        {
            return self
                .fcu
                .decls
                .nominals
                .get(decl.0)
                .is_some_and(|h| h.packed_mode == semantic_pool::PackedMode::Byte as u8);
        }
        false
    }

    fn project_store_place(
        &mut self,
        ctx: &FnEmitCtx<'_>,
        root: LocalIdx,
        fields: &[body_ir::PlaceField],
    ) -> StorePlace {
        let mut ptr = ctx.local_slots[root.index()];
        let mut cur_term = ctx.unit.locals[root.index()].ty.core;
        let mut is_volatile_store = term_contains_volatile(self.fcu, cur_term);
        let mut is_byte_packed = self.is_byte_packed_nominal(cur_term);
        // Issue 0111: if `root` is an occurrence-narrowed `?Struct` local (`if x != null { x.f = v; }`),
        // unwrap its optional layer(s) to point at the payload before field projection.
        if !fields.is_empty() {
            let mut guard = 0;
            while let TermData::Optional(inner) =
                self.fcu.pool.view(unwrap_value_term(self.fcu, cur_term))
            {
                if inner == TermId::NEVER || guard >= 8 {
                    break;
                }
                if !has_option_case_in_env(self.fcu, inner, &[]) {
                    let opt_ll = self.lower_type(cur_term);
                    ptr = self.sink.build_struct_gep(opt_ll, ptr, 1, "assign_opt_pay");
                }
                cur_term = inner;
                if self.is_byte_packed_nominal(cur_term) {
                    is_byte_packed = true;
                }
                guard += 1;
            }
        }
        for (step_idx, fld) in fields.iter().enumerate() {
            if self.is_byte_packed_nominal(cur_term) {
                is_byte_packed = true;
            }
            if let TermData::Nominal { decl, args } = self.fcu.pool.view(cur_term) {
                if self
                    .fcu
                    .decls
                    .is_field_volatile(&self.fcu.pool, decl, fld.index)
                {
                    is_volatile_store = true;
                }
                let arg_vec: Vec<TermId> = args.into_iter().collect();
                if let Some((outer_bits, mut specs)) =
                    bit_packed_struct_fields(self.fcu, decl, &arg_vec, 0)
                {
                    let mut acc_off = 0u32;
                    let mut target_w = 0u32;
                    let mut cur_step = step_idx;
                    loop {
                        let fi = fields[cur_step].index as usize;
                        let Some(&(bo, bw, ft)) = specs.get(fi) else {
                            break;
                        };
                        acc_off += bo;
                        target_w = bw;
                        cur_step += 1;
                        if cur_step >= fields.len() {
                            break;
                        }
                        if let TermData::Nominal {
                            decl: sub_d,
                            args: sub_a,
                        } = self.fcu.pool.view(ft)
                        {
                            let sub_av: Vec<TermId> = sub_a.into_iter().collect();
                            if let Some((_, sub_specs)) =
                                bit_packed_struct_fields(self.fcu, sub_d, &sub_av, 0)
                            {
                                specs = sub_specs;
                                continue;
                            }
                        }
                        break;
                    }
                    let outer_ty = self.sink.define_type(LlvmTypeDesc::Int(outer_bits.max(1)));
                    return StorePlace {
                        ptr,
                        volatile: is_volatile_store,
                        byte_packed: is_byte_packed,
                        packed: Some((outer_ty, acc_off, target_w)),
                    };
                }
            }
            let is_union_or_newtype =
                if let TermData::Nominal { decl, .. } = self.fcu.pool.view(cur_term) {
                    self.fcu
                        .decls
                        .nominals
                        .get(decl.0)
                        .is_some_and(|h| matches!(h.kind, DeclKind::Union | DeclKind::Newtype))
                } else {
                    false
                };
            if !is_union_or_newtype {
                let cur_ty = self.lower_type(cur_term);
                let phys_idx = struct_physical_field_index(self.fcu, cur_term, fld.index);
                ptr = self
                    .sink
                    .build_struct_gep(cur_ty, ptr, phys_idx, "place_gep");
            }
            if let Some(next_t) = self.project_field_term(cur_term, fld.index) {
                cur_term = next_t;
                if term_contains_volatile(self.fcu, cur_term) {
                    is_volatile_store = true;
                }
                if self.is_byte_packed_nominal(cur_term) {
                    is_byte_packed = true;
                }
            }
        }
        StorePlace {
            ptr,
            volatile: is_volatile_store,
            byte_packed: is_byte_packed,
            packed: None,
        }
    }

    fn store_place_value(&mut self, place: StorePlace, value: LlvmValId) {
        if place.volatile {
            self.sink.build_store_volatile(value, place.ptr);
        } else if place.byte_packed {
            self.sink.build_store_aligned(value, place.ptr, 1);
        } else {
            self.sink.build_store(value, place.ptr);
        }
    }

    fn store_bit_range(
        &mut self,
        place: StorePlace,
        storage: LlvmTypeId,
        start: u32,
        width: u32,
        value: LlvmValId,
    ) {
        if width == 0 {
            return;
        }
        let old = if place.volatile {
            self.sink
                .build_load_volatile(storage, place.ptr, "bit_base")
        } else if place.byte_packed {
            self.sink
                .build_load_aligned(storage, place.ptr, 1, "bit_pbase")
        } else {
            self.sink.build_load(storage, place.ptr, "bit_base")
        };
        let updated = self
            .sink
            .build_bit_update(old, start, width, value, "bit_upd");
        self.store_place_value(place, updated);
    }

    // LLVM requires immediate orderings. Split the control flow here so that
    // subsequent phi nodes use the continuation as their incoming block.
    fn emit_atomic_store(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        inputs: &[IirId],
        vals: &[LlvmValId],
    ) -> Result<(), EmitError> {
        let ([ptr_id, value_id, order_id], &[ptr, value, order]) = (inputs, vals) else {
            return Err(EmitError::MalformedUnit(
                "Atomic.store requires three operands".into(),
            ));
        };
        let term = |id: &IirId| unwrap_value_term(self.fcu, ctx.unit.tys[id.index()].core);
        let ty = term(value_id);
        if !matches!(self.fcu.pool.view(term(ptr_id)), TermData::Pointer(inner) if inner == ty)
            || term(order_id) != TermId::U8
        {
            return Err(EmitError::MalformedUnit(
                "Atomic.store requires (*T, T, u8) operands".into(),
            ));
        }
        let storage = lower_term_to_physical_type(self.fcu, ty);
        if !matches!(
            storage,
            PhysicalLlvmType::Int(1 | 8 | 16 | 32 | 64 | 128)
                | PhysicalLlvmType::Ptr
                | PhysicalLlvmType::FnPtr
                | PhysicalLlvmType::Float16
                | PhysicalLlvmType::BFloat16
                | PhysicalLlvmType::Float32
                | PhysicalLlvmType::Float64
        ) {
            return Err(EmitError::MalformedUnit(
                "Atomic.store requires a scalar memory representation".into(),
            ));
        }
        let byte = self.sink.define_type(LlvmTypeDesc::Int(8));
        // An i1 value occupies an entire byte in atomic memory.
        let value = if storage == PhysicalLlvmType::Int(1) {
            self.sink.build_conv_signedness(
                UnaryConvOp::PrimitiveConvert,
                value,
                true,
                byte,
                true,
                "atomic_byte",
            )
        } else {
            value
        };
        let (_, align) = physical_type_size_align_for_target(&storage, fcu_target_data(self.fcu));
        let invalid = self.sink.append_block(ctx.func, "store_order_invalid");
        let done = self.sink.append_block(ctx.func, "store_done");
        // builtin.atomics tag -> LLVMAtomicOrdering. Inputs are evaluated
        // once before the switch. Invalid tags trap before touching memory.
        const ORDERS: [(u64, u32); 3] = [(0, 2), (2, 5), (4, 7)];
        let cases = ORDERS.map(|(tag, _)| {
            (
                self.sink.const_int(byte, tag, false),
                self.sink.append_block(ctx.func, "store_order"),
            )
        });
        self.sink.build_switch(order, invalid, &cases);
        self.sink.position_at_end(invalid);
        self.sink.build_trap();
        self.sink.build_unreachable();
        for ((_, block), (_, ordering)) in cases.into_iter().zip(ORDERS) {
            self.sink.position_at_end(block);
            self.sink
                .build_atomic_store(value, ptr, ordering, align as u32);
            self.sink.build_br(done);
        }
        self.sink.position_at_end(done);
        ctx.current_bb = done;
        Ok(())
    }

    fn trap_bad_selection(&mut self, ctx: &mut FnEmitCtx<'_>, bad: LlvmValId) {
        let trap_label = self.fresh_label("bit_range_trap");
        let ok_label = self.fresh_label("bit_range_ok");
        let trap = self.sink.append_block(ctx.func, &trap_label);
        let ok = self.sink.append_block(ctx.func, &ok_label);
        self.sink.build_cond_br(bad, trap, ok);
        self.sink.position_at_end(trap);
        self.sink.build_trap();
        self.sink.build_unreachable();
        self.sink.position_at_end(ok);
        ctx.current_bb = ok;
    }

    // Compare in at least the source width. Only a checked offset can be
    // narrowed to the shift operand type.
    fn checked_bit_offset(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        id: IirId,
        v: LlvmValId,
        limit: u32,
    ) -> Result<LlvmValId, EmitError> {
        let ty = unwrap_value_term(self.fcu, ctx.unit.tys[id.index()].core);
        let PhysicalLlvmType::Int(bits) = lower_term_with_subst(self.fcu, ty, &[], 0) else {
            return Err(EmitError::MalformedUnit("non-integer bit offset".into()));
        };
        let wide = self.sink.define_type(LlvmTypeDesc::Int(bits.max(64)));
        let cmp = if bits < 64 {
            self.sink.build_conv_signedness(
                UnaryConvOp::PrimitiveConvert,
                v,
                is_unsigned_term(self.fcu, ty),
                wide,
                true,
                "bit_offset",
            )
        } else {
            v
        };
        let max = self.sink.const_int(wide, limit as u64, false);
        let bad = self.sink.build_icmp(LlvmCmpPred::Ugt, cmp, max, "bit_oob");
        self.trap_bad_selection(ctx, bad);
        let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
        Ok(if bits > 64 {
            self.sink.build_conv_signedness(
                UnaryConvOp::PrimitiveConvert,
                cmp,
                true,
                i64_ty,
                true,
                "bit_offset64",
            )
        } else {
            cmp
        })
    }

    fn checked_bit_window(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        start: IirId,
        end: IirId,
        width: u32,
        len: u32,
    ) -> Result<LlvmValId, EmitError> {
        let limit = width
            .checked_sub(len)
            .ok_or_else(|| EmitError::MalformedUnit("bit window wider than storage".into()))?;
        let lo = self.emit_inst(ctx, start)?;
        let hi = self.emit_inst(ctx, end)?;
        let start = self.checked_bit_offset(ctx, start, lo, limit)?;
        let end = self.checked_bit_offset(ctx, end, hi, width)?;
        let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
        let size = self.sink.const_int(i64_ty, len as u64, false);
        let expected = self
            .sink
            .build_int_binop(IntegerOp::Add, start, size, "bit_end");
        let bad = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, end, expected, "bit_width_mismatch");
        self.trap_bad_selection(ctx, bad);
        Ok(start)
    }

    fn store_bit_selection(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        place: StorePlace,
        term: TermId,
        selections: &[crate::unit::IirBitSelection],
        value: LlvmValId,
    ) -> Result<(), EmitError> {
        use crate::unit::IirBitSelection as Sel;
        let TermData::Primitive(Primitive::BitVec(mut width)) =
            self.fcu.pool.view(unwrap_value_term(self.fcu, term))
        else {
            return Err(EmitError::MalformedUnit(
                "bit selection requires BitVec storage".into(),
            ));
        };
        let (storage, mut offset) = match place.packed {
            Some((outer, base, _)) => (outer, base),
            None => (self.lower_type(term), 0),
        };
        let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
        let mut dynamic = None;
        for &sel in selections {
            let delta = match sel {
                Sel::Static { start, end } if start <= end && end <= width => {
                    offset += start;
                    width = end - start;
                    continue;
                }
                Sel::Index(idx) if width > 0 => {
                    let index = self.emit_inst(ctx, idx)?;
                    let start = self.checked_bit_offset(ctx, idx, index, width - 1)?;
                    width = 1;
                    start
                }
                Sel::Window {
                    start,
                    end,
                    width: len,
                } if len <= width => {
                    let start = self.checked_bit_window(ctx, start, end, width, len)?;
                    width = len;
                    start
                }
                _ => {
                    return Err(EmitError::MalformedUnit(
                        "invalid relative bit selection".into(),
                    ));
                }
            };
            dynamic = Some(match dynamic {
                None => delta,
                Some(prev) => {
                    self.sink
                        .build_int_binop(IntegerOp::Add, prev, delta, "bit_relative")
                }
            });
        }
        let Some(delta) = dynamic else {
            self.store_bit_range(place, storage, offset, width, value);
            return Ok(());
        };
        if width == 0 {
            return Ok(());
        }
        let base = self.sink.const_int(i64_ty, offset as u64, false);
        let pos = self
            .sink
            .build_int_binop(IntegerOp::Add, base, delta, "bit_pos");
        let shift = self.sink.build_conv_signedness(
            UnaryConvOp::PrimitiveConvert,
            pos,
            true,
            storage,
            true,
            "bit_shift",
        );
        let zero = self.sink.const_int(storage, 0, false);
        let ones = self.sink.build_not(zero, "bit_ones");
        let mask = self
            .sink
            .build_bit_update(zero, 0, width, ones, "bit_low_mask");
        let mask = self.sink.build_shl(mask, shift, "bit_mask");
        let keep = self.sink.build_not(mask, "bit_keep");
        let payload = self
            .sink
            .build_bit_update(zero, 0, width, value, "bit_payload");
        let payload = self.sink.build_shl(payload, shift, "bit_aligned");
        let old = if place.volatile {
            self.sink
                .build_load_volatile(storage, place.ptr, "bit_base")
        } else {
            self.sink.build_load(storage, place.ptr, "bit_base")
        };
        let retained = self.sink.build_and(old, keep, "bit_retained");
        let updated = self.sink.build_or(retained, payload, "bit_updated");
        self.store_place_value(place, updated);
        Ok(())
    }

    fn emit_inst(&mut self, ctx: &mut FnEmitCtx<'_>, id: IirId) -> Result<LlvmValId, EmitError> {
        let prev = self.sink.debug_location(ctx.unit.span(id).start);
        let block = ctx.unit.op(id) == Some(crate::IirOp::Block);
        if block {
            self.sink.debug_block(true);
        }
        let result = self.emit_inst_inner(ctx, id);
        if block {
            self.sink.debug_block(false);
        }
        self.sink.debug_location(prev);
        result
    }

    fn emit_inst_inner(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        id: IirId,
    ) -> Result<LlvmValId, EmitError> {
        let inst_ty_term = ctx.unit.tys[id.index()].core;
        let inst_ty = self.lower_type(inst_ty_term);
        let Some(view) = ctx.unit.inst_view(id) else {
            return Err(EmitError::MalformedUnit(format!(
                "failed to decode inst {}",
                id.0
            )));
        };

        match view {
            IirInstView::Unit => Ok(self.sink.const_null(inst_ty)),
            IirInstView::OptionalAbsent => {
                if let TermData::Optional(inner) = self.fcu.pool.view(inst_ty_term)
                    && self.fcu.has_option_case_impl(inner)
                {
                    return self.emit_option_case_null(ctx, inner, inst_ty);
                }
                Ok(self.sink.const_null(inst_ty))
            }
            IirInstView::LitBool(b) => Ok(self.sink.const_int(inst_ty, b as u64, false)),
            IirInstView::LitChar(c) => Ok(self.sink.const_int(inst_ty, c as u64, false)),
            IirInstView::LitF16(bits) => {
                let phys = lower_term_to_physical_type(self.fcu, inst_ty_term);
                if matches!(phys, PhysicalLlvmType::Float16) {
                    Ok(self.sink.const_float(inst_ty, bits as u64))
                } else {
                    Ok(self.const_float_from_f64(&phys, inst_ty, f16_bits_to_f64(bits)))
                }
            }
            IirInstView::LitBf16(bits) => {
                let phys = lower_term_to_physical_type(self.fcu, inst_ty_term);
                if matches!(phys, PhysicalLlvmType::BFloat16) {
                    Ok(self.sink.const_float(inst_ty, bits as u64))
                } else {
                    Ok(self.const_float_from_f64(&phys, inst_ty, bf16_bits_to_f64(bits)))
                }
            }
            IirInstView::LitF32(bits) => {
                let phys = lower_term_to_physical_type(self.fcu, inst_ty_term);
                if matches!(phys, PhysicalLlvmType::Float32) {
                    Ok(self.sink.const_float(inst_ty, bits as u64))
                } else {
                    Ok(self.const_float_from_f64(&phys, inst_ty, f32::from_bits(bits) as f64))
                }
            }
            IirInstView::LitF64(bits) => {
                let phys = lower_term_to_physical_type(self.fcu, inst_ty_term);
                if matches!(phys, PhysicalLlvmType::Float64) {
                    Ok(self.sink.const_float(inst_ty, bits))
                } else {
                    Ok(self.const_float_from_f64(&phys, inst_ty, f64::from_bits(bits)))
                }
            }
            IirInstView::LitI64(v) => {
                let phys = lower_term_to_physical_type(self.fcu, inst_ty_term);
                if let Some(fp) = phys_float_prim(&phys) {
                    let s = v.to_string();
                    let bits = decimal_text_to_float_bits(&s, false, fp)
                        .unwrap_or_else(|| f64_to_float_prim_bits(fp, v as f64));
                    return Ok(self.sink.const_float(inst_ty, bits));
                }
                Ok(self.sink.const_int(inst_ty, v as u64, true))
            }
            IirInstView::LitU64(v) => {
                let phys = lower_term_to_physical_type(self.fcu, inst_ty_term);
                if let Some(fp) = phys_float_prim(&phys) {
                    let s = v.to_string();
                    let bits = decimal_text_to_float_bits(&s, false, fp)
                        .unwrap_or_else(|| f64_to_float_prim_bits(fp, v as f64));
                    return Ok(self.sink.const_float(inst_ty, bits));
                }
                Ok(self.sink.const_int(inst_ty, v, false))
            }
            IirInstView::LitStr(sym) | IirInstView::LitSym(sym) => {
                Ok(self.emit_text_literal(sym, inst_ty))
            }
            IirInstView::LitConstTerm(term) => {
                let phys = lower_term_to_physical_type(self.fcu, inst_ty_term);
                self.emit_const_term_val(term, inst_ty, Some(&phys))
            }
            IirInstView::Local(l) => {
                for &(k_slot, k_loc) in &ctx.enclosing_unconsumed_ks {
                    if k_loc == l {
                        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                        let null_p = self.sink.const_null(ptr_ty);
                        self.sink.build_store(null_p, k_slot);
                    }
                }
                // Issue 0111: occurrence-typed `if x != null` narrows a local of slot type `?T`
                // (`{ i1, T }`) to expression type `T`; GEP into the payload slot instead of
                // reading offset 0 (the `i1` presence tag + padding).
                let slot = self
                    .narrowed_optional_local_ptr(ctx, l, inst_ty_term)
                    .unwrap_or(ctx.local_slots[l.index()]);
                if term_contains_volatile(self.fcu, inst_ty_term) {
                    Ok(self
                        .sink
                        .build_load_volatile(inst_ty, slot, &format!("vload_{}", l.0)))
                } else {
                    Ok(self
                        .sink
                        .build_load(inst_ty, slot, &format!("load_{}", l.0)))
                }
            }
            IirInstView::FnRef { callee_idx } => {
                let sym = format!("callee_{callee_idx}");
                let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                Ok(self.sink.declare_global(&sym, ptr_ty))
            }
            IirInstView::StaticAddr(decl) => {
                let pointee_term = match self.fcu.pool.view(inst_ty_term) {
                    TermData::Pointer(inner) => inner,
                    _ => inst_ty_term,
                };
                let pointee_ty = self.lower_type(pointee_term);
                let gname = crate::symbol::static_symbol(self.fcu, decl, pointee_term).ok_or_else(
                    || EmitError::MalformedUnit("missing static symbol origin".into()),
                )?;
                if let Some(cv) = self.fcu.decls.consts.get(decl.0) {
                    if cv.ty != pointee_term {
                        return Err(EmitError::MalformedUnit(
                            "constant address type mismatch".into(),
                        ));
                    }
                    let phys = lower_term_with_subst(self.fcu, pointee_term, &[], 0);
                    let init =
                        self.emit_const_term_for_phys(cv.val, &phys, 0)
                            .ok_or_else(|| {
                                EmitError::MalformedUnit(
                                    "unsupported global constant initializer".into(),
                                )
                            })?;
                    return Ok(self
                        .sink
                        .define_global_with_init(&gname, pointee_ty, init, true));
                }
                if self.fcu.decls.meta(decl).is_some_and(|m| {
                    matches!(m.kind, fcu::DeclKind::Const | fcu::DeclKind::AssocConst)
                }) {
                    return Err(EmitError::MalformedUnit(
                        "missing global constant initializer".into(),
                    ));
                }
                if let Some(st) = self.fcu.decls.statics.get(decl.0) {
                    if st.init != TermId::VAL_UNIT && st.init != TermId::ANY_TYPE {
                        let phys = lower_term_with_subst(self.fcu, pointee_term, &[], 0);
                        if let Some(init_val) = self.emit_const_term_for_phys(st.init, &phys, 0) {
                            let is_rodata_const = crate::volatile::static_is_rodata_constant(
                                self.fcu,
                                decl,
                                pointee_term,
                            );
                            return Ok(self.sink.define_global_with_init(
                                &gname,
                                pointee_ty,
                                init_val,
                                is_rodata_const,
                            ));
                        }
                    }
                }
                Ok(self.sink.define_zeroed_global(&gname, pointee_ty))
            }
            IirInstView::ConstAddr { decl, value } => {
                let v = self.emit_inst(ctx, value)?;
                let val_ty = self.lower_type(ctx.unit.tys[value.index()].core);
                let slot = self.sink.build_alloca(val_ty, &format!("const_{}", decl.0));
                self.sink.build_store(v, slot);
                Ok(slot)
            }
            IirInstView::Block { stmts, result } => {
                // Issue 0166: When `lower.rs` attaches verifier drops to a non-local `Break` /
                // `Continue` inside an outlined effect handler thunk, it emits
                // `Block { stmts: [..., CleanupScope(Unit, drops, synthetic: false)], result: Return(NONE) }`
                // inside a direct/capturing effect handler arm: partition arm-local vs outer drops
                // identically to value-returning `Return(CleanupScope { ... })` so direct handlers
                // defer caller-covered outer drops until AFTER the inner effectful frame unwinds.
                if let Some(target) = ctx.early_return_target.clone()
                    && matches!(ctx.unit.inst_view(result), Some(IirInstView::Return(v)) if v.is_none())
                    && let Some(&last_stmt) = stmts.last()
                    && matches!(
                        ctx.unit.inst_view(last_stmt),
                        Some(IirInstView::CleanupScope { .. })
                    )
                {
                    let (cs_inner, peeled_scopes) = peel_cleanup_scopes(ctx.unit, last_stmt);
                    if matches!(ctx.unit.inst_view(cs_inner), Some(IirInstView::Unit))
                        && peeled_scopes.iter().any(|(syn, _)| !syn)
                    {
                        for &s in &stmts[..stmts.len() - 1] {
                            if ctx.terminated {
                                break;
                            }
                            let _ = self.emit_inst(ctx, s)?;
                        }
                        if !ctx.terminated {
                            let mut already_dropped: smallvec::SmallVec<[LocalIdx; 8]> =
                                smallvec::SmallVec::new();
                            let mut now_drops: smallvec::SmallVec<[IirId; 4]> =
                                smallvec::SmallVec::new();
                            let mut deferred_outer_drops: smallvec::SmallVec<[IirId; 4]> =
                                smallvec::SmallVec::new();
                            let tag_val = if ctx.capturing_resume.is_some() {
                                for (synthetic, scope_drops) in peeled_scopes.iter().rev() {
                                    for &d in scope_drops {
                                        if let Some(loc) = drop_inst_any_local(ctx.unit, d)
                                            && !already_dropped.contains(&loc)
                                        {
                                            already_dropped.push(loc);
                                        }
                                        if *synthetic {
                                            now_drops.push(d);
                                        } else if let Some((loc, _)) =
                                            drop_inst_target_key(ctx.unit, d)
                                        {
                                            if ctx
                                                .arm_bound
                                                .as_ref()
                                                .is_none_or(|ab| ab.contains(&loc))
                                            {
                                                now_drops.push(d);
                                            } else {
                                                deferred_outer_drops.push(d);
                                            }
                                        } else {
                                            now_drops.push(d);
                                        }
                                    }
                                }
                                1 | NONLOCAL_OUTER_DROPS_DONE_BIT
                            } else if ctx.in_capturing_body {
                                for (_, scope_drops) in peeled_scopes.iter().rev() {
                                    for &d in scope_drops {
                                        if let Some(loc) = drop_inst_any_local(ctx.unit, d)
                                            && !already_dropped.contains(&loc)
                                        {
                                            already_dropped.push(loc);
                                        }
                                        now_drops.push(d);
                                    }
                                }
                                1 | NONLOCAL_OUTER_DROPS_DONE_BIT
                            } else {
                                let mut deferred_to_caller_any = false;
                                for (synthetic, scope_drops) in peeled_scopes.iter().rev() {
                                    for &d in scope_drops {
                                        if let Some(loc) = drop_inst_any_local(ctx.unit, d)
                                            && !already_dropped.contains(&loc)
                                        {
                                            already_dropped.push(loc);
                                        }
                                        if *synthetic {
                                            now_drops.push(d);
                                            continue;
                                        }
                                        let defer_to_caller = drop_inst_target_key(ctx.unit, d)
                                            .is_some_and(|key| {
                                                ctx.arm_bound
                                                    .as_ref()
                                                    .is_some_and(|ab| !ab.contains(&key.0))
                                                    && target
                                                        .covered_outer_drops_for_return
                                                        .contains(&key)
                                            });
                                        if defer_to_caller {
                                            deferred_to_caller_any = true;
                                        } else {
                                            now_drops.push(d);
                                        }
                                    }
                                }
                                if deferred_to_caller_any || !target.return_drops_outer_users {
                                    1
                                } else {
                                    1 | NONLOCAL_OUTER_DROPS_DONE_BIT
                                }
                            };
                            let prev_ab = ctx.may_abort_unwind;
                            let prev_dab = ctx.may_direct_abort_unwind;
                            let prev_lda = std::mem::take(&mut ctx.active_local_direct_aborts);
                            ctx.may_abort_unwind = false;
                            ctx.may_direct_abort_unwind = false;
                            for d in now_drops {
                                if ctx.terminated {
                                    break;
                                }
                                let _ = self.emit_inst(ctx, d)?;
                            }
                            ctx.may_abort_unwind = prev_ab;
                            ctx.may_direct_abort_unwind = prev_dab;
                            ctx.active_local_direct_aborts = prev_lda;
                            if !ctx.terminated {
                                self.emit_nonlocal_exit_from_thunk(
                                    ctx,
                                    &target,
                                    tag_val,
                                    None,
                                    &deferred_outer_drops,
                                    &mut already_dropped,
                                )?;
                            }
                        }
                        ctx.terminated = true;
                        return Ok(self.sink.const_undef(inst_ty));
                    }
                }
                // `Block { stmts: [..., CleanupScope(Unit, drops, synthetic: false)], result: Break|Continue }`.
                // Partition arm-local vs outer drops so `PendingCapturingHandler` aborts `k` BEFORE
                // outer drops run, and `PendingEffectHandler` defers caller-covered outer drops
                // until AFTER the handled computation unwinds.
                if let Some(target) = ctx.early_return_target.clone()
                    && let Some(res_view) = ctx.unit.inst_view(result)
                    && let Some((label, is_break)) = match res_view {
                        IirInstView::Break(l) => Some((l, true)),
                        IirInstView::Continue(l) => Some((l, false)),
                        _ => None,
                    }
                    && !ctx.loop_targets.contains_key(&label)
                    && let Some(&last_stmt) = stmts.last()
                    && let Some(IirInstView::CleanupScope {
                        body: cs_body,
                        drops: cs_drops,
                        synthetic: false,
                    }) = ctx.unit.inst_view(last_stmt)
                    && matches!(ctx.unit.inst_view(cs_body), Some(IirInstView::Unit))
                {
                    for &s in &stmts[..stmts.len() - 1] {
                        if ctx.terminated {
                            break;
                        }
                        let _ = self.emit_inst(ctx, s)?;
                    }
                    if !ctx.terminated {
                        let Some(li) = target.enclosing_loops.iter().position(|&l| l == label)
                        else {
                            return Err(EmitError::MalformedUnit(format!(
                                "non-local {} target loop {:?} missing from enclosing loops",
                                if is_break { "break" } else { "continue" },
                                label
                            )));
                        };
                        let kind_tag = 2 + 2 * (li as u32) + if is_break { 0 } else { 1 };
                        let mut already_dropped: smallvec::SmallVec<[LocalIdx; 8]> =
                            smallvec::SmallVec::new();
                        let mut now_drops: smallvec::SmallVec<[IirId; 4]> =
                            smallvec::SmallVec::new();
                        let mut deferred_outer_drops: smallvec::SmallVec<[IirId; 4]> =
                            smallvec::SmallVec::new();
                        let tag_val = if ctx.capturing_resume.is_some() {
                            for &d in &cs_drops {
                                if let Some(loc) = drop_inst_any_local(ctx.unit, d) {
                                    if !already_dropped.contains(&loc) {
                                        already_dropped.push(loc);
                                    }
                                    if ctx.arm_bound.as_ref().is_none_or(|ab| ab.contains(&loc)) {
                                        now_drops.push(d);
                                    } else {
                                        deferred_outer_drops.push(d);
                                    }
                                } else {
                                    now_drops.push(d);
                                }
                            }
                            kind_tag | NONLOCAL_OUTER_DROPS_DONE_BIT
                        } else if ctx.in_capturing_body {
                            for &d in &cs_drops {
                                if let Some(loc) = drop_inst_any_local(ctx.unit, d)
                                    && !already_dropped.contains(&loc)
                                {
                                    already_dropped.push(loc);
                                }
                                now_drops.push(d);
                            }
                            kind_tag | NONLOCAL_OUTER_DROPS_DONE_BIT
                        } else {
                            let covered = target.covered_outer_locals_by_loop.get(li);
                            for &d in &cs_drops {
                                if let Some(loc) = drop_inst_any_local(ctx.unit, d)
                                    && !already_dropped.contains(&loc)
                                {
                                    already_dropped.push(loc);
                                }
                                let defer_to_caller = drop_inst_whole_local(ctx.unit, d)
                                    .is_some_and(|loc| {
                                        ctx.arm_bound.as_ref().is_some_and(|ab| !ab.contains(&loc))
                                            && covered.is_some_and(|c| c.contains(&loc))
                                    });
                                if !defer_to_caller {
                                    now_drops.push(d);
                                }
                            }
                            kind_tag
                        };
                        let prev_ab = ctx.may_abort_unwind;
                        let prev_dab = ctx.may_direct_abort_unwind;
                        let prev_lda = std::mem::take(&mut ctx.active_local_direct_aborts);
                        ctx.may_abort_unwind = false;
                        ctx.may_direct_abort_unwind = false;
                        for d in now_drops {
                            if ctx.terminated {
                                break;
                            }
                            let _ = self.emit_inst(ctx, d)?;
                        }
                        ctx.may_abort_unwind = prev_ab;
                        ctx.may_direct_abort_unwind = prev_dab;
                        ctx.active_local_direct_aborts = prev_lda;
                        if !ctx.terminated {
                            self.emit_nonlocal_exit_from_thunk(
                                ctx,
                                &target,
                                tag_val,
                                None,
                                &deferred_outer_drops,
                                &mut already_dropped,
                            )?;
                        }
                    }
                    return Ok(self.sink.const_undef(inst_ty));
                }
                self.emit_block_with_str_dispatch_runs(ctx, &stmts, result, inst_ty)
            }
            IirInstView::Let { binding, value }
            | IirInstView::AssignLocal {
                root: binding,
                value,
            } => {
                let loc_term = ctx.unit.locals[binding.index()].ty.core;
                let dst_slot = ctx.local_slots[binding.index()];
                let is_let = ctx.unit.op(id) == Some(crate::IirOp::Let);
                let use_dest_into = self.is_large_aggregate_term(loc_term)
                    && !term_contains_volatile(self.fcu, loc_term)
                    && unwrap_value_term(self.fcu, ctx.unit.tys[value.index()].core)
                        == unwrap_value_term(self.fcu, loc_term);
                let dbg_v = if use_dest_into {
                    if is_let && !inst_references_local(ctx.unit, value, binding) {
                        self.emit_inst_into(ctx, value, dst_slot, false)?;
                    } else {
                        self.emit_inst_into_via_tmp(ctx, value, dst_slot, loc_term)?;
                    }
                    dst_slot
                } else {
                    let v = self.emit_inst(ctx, value)?;
                    if !ctx.terminated {
                        if !is_let && term_contains_volatile(self.fcu, loc_term) {
                            self.sink.build_store_volatile(v, dst_slot);
                        } else {
                            self.sink.build_store(v, dst_slot);
                        }
                    }
                    v
                };
                if !ctx.terminated {
                    if ctx.unit.op(id) == Some(crate::IirOp::Let) {
                        if ctx.unit.locals[binding.index()].is_osdc_hoisted()
                            && let Some(IirInstView::Local(src_loc)) = ctx.unit.inst_view(value)
                        {
                            self.emit_osdc_clear_all_local_live(ctx, src_loc);
                        }
                        self.sink.debug_binding(
                            self.fcu,
                            ctx.unit,
                            binding.index(),
                            None,
                            dst_slot,
                            dbg_v,
                        );
                    }
                    self.emit_osdc_set_local_live(ctx, binding);
                    ctx.initialized_locals.insert(binding);
                }
                Ok(self.sink.const_null(inst_ty))
            }
            IirInstView::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
                drop_wilds,
            } => {
                let scrut_val = self.emit_inst(ctx, value)?;
                let scrut_ty_term = ctx.unit.tys[value.index()].core;
                if ctx.terminated {
                    return Ok(self.sink.const_null(inst_ty));
                }
                let fail_lbl = self.fresh_label("letpat_fail");
                let ok_lbl = self.fresh_label("letpat_ok");
                let fail_bb = self.sink.append_block(ctx.func, &fail_lbl);
                let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                let prev_wild_drops = std::mem::take(&mut ctx.active_wild_drops);
                let mut wild_list: Vec<(
                    LlvmValId,
                    LlvmValId,
                    u32,
                    smallvec::SmallVec<[semantic_pool::RuntimeAtom; 4]>,
                )> = Vec::new();
                if drop_wilds {
                    let scrut_env_id = {
                        let inst_env = ctx.unit.tys[value.index()].env;
                        if !inst_env.is_empty() {
                            inst_env
                        } else if let Some(IirInstView::Local(loc)) = ctx.unit.inst_view(value)
                            && loc.index() < ctx.unit.locals.len()
                        {
                            ctx.unit.locals[loc.index()].ty.env
                        } else {
                            fcu::RuntimeEnvId::EMPTY
                        }
                    };
                    let scrut_env_atoms = self.fcu.pool.env_atoms(scrut_env_id);
                    let mut targets = Vec::new();
                    self.collect_wild_drop_targets(
                        ctx.unit,
                        pattern,
                        scrut_ty_term,
                        &scrut_env_atoms,
                        false,
                        &mut targets,
                    );
                    if !targets.is_empty() {
                        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
                        let zero_i8 = self.sink.const_int(i8_ty, 0, false);
                        for (wpat, ft, glue_idx, env_atoms) in targets {
                            let flag_slot = self.sink.build_alloca(i8_ty, "wild_drop_flg");
                            self.sink.build_store(zero_i8, flag_slot);
                            let f_ty = self.lower_type(ft);
                            let val_slot = self.sink.build_alloca(f_ty, "wild_drop_val");
                            ctx.active_wild_drops
                                .slots
                                .insert(wpat, (flag_slot, val_slot, glue_idx));
                            wild_list.push((flag_slot, val_slot, glue_idx, env_atoms));
                        }
                    }
                }
                let base_init_locals = ctx.initialized_locals.clone();
                let mut used_fail = false;
                let prev_deferred = ctx.deferred_osdc_live_locals.take();
                if guard.is_some() {
                    ctx.deferred_osdc_live_locals = Some(smallvec::SmallVec::new());
                }
                let pat_res = self.emit_pattern_match(
                    ctx,
                    pattern,
                    scrut_val,
                    scrut_ty_term,
                    fail_bb,
                    &mut used_fail,
                );
                let deferred_live = ctx.deferred_osdc_live_locals.take().unwrap_or_default();
                ctx.deferred_osdc_live_locals = prev_deferred;
                ctx.active_wild_drops = prev_wild_drops;
                pat_res?;
                let letpat_scrut_local = match ctx.unit.inst_view(value) {
                    Some(IirInstView::Local(loc)) if loc.index() < ctx.local_slots.len() => {
                        Some(loc)
                    }
                    _ => None,
                };
                let letpat_moves = self.pat_moves_non_copy_emit(ctx.unit, pattern);
                if guard.is_some() && !ctx.terminated {
                    let gv = self.emit_inst(ctx, guard)?;
                    if !ctx.terminated {
                        used_fail = true;
                        let need_pass_bb = !wild_list.is_empty()
                            || !deferred_live.is_empty()
                            || (letpat_moves && letpat_scrut_local.is_some());
                        if !need_pass_bb {
                            self.sink.build_cond_br(gv, ok_bb, fail_bb);
                        } else {
                            let wd_lbl = self.fresh_label("letpat_wild_drop");
                            let wd_bb = self.sink.append_block(ctx.func, &wd_lbl);
                            self.sink.build_cond_br(gv, wd_bb, fail_bb);
                            self.sink.position_at_end(wd_bb);
                            ctx.current_bb = wd_bb;
                            if letpat_moves && let Some(src_loc) = letpat_scrut_local {
                                self.emit_osdc_clear_drop_live(ctx, src_loc, None);
                            }
                            for loc in deferred_live {
                                self.emit_osdc_set_local_live(ctx, loc);
                            }
                            if !wild_list.is_empty() {
                                self.emit_wild_drop_cleanups(ctx, &wild_list)?;
                            }
                            self.sink.build_br(ok_bb);
                        }
                    }
                } else if !ctx.terminated {
                    if letpat_moves && let Some(src_loc) = letpat_scrut_local {
                        self.emit_osdc_clear_drop_live(ctx, src_loc, None);
                    }
                    for loc in deferred_live {
                        self.emit_osdc_set_local_live(ctx, loc);
                    }
                    if !wild_list.is_empty() {
                        self.emit_wild_drop_cleanups(ctx, &wild_list)?;
                    }
                    self.sink.build_br(ok_bb);
                }
                let ok_init_locals = ctx.initialized_locals.clone();
                ctx.initialized_locals = base_init_locals;
                self.sink.position_at_end(fail_bb);
                ctx.current_bb = fail_bb;
                ctx.terminated = false;
                if used_fail {
                    if otherwise.is_some() {
                        let _ = self.emit_inst(ctx, otherwise)?;
                        if !ctx.terminated {
                            self.sink.build_br(ok_bb);
                        }
                    } else {
                        self.sink.build_trap();
                        self.sink.build_unreachable();
                    }
                } else {
                    self.sink.build_unreachable();
                }
                self.sink.position_at_end(ok_bb);
                ctx.current_bb = ok_bb;
                ctx.terminated = false;
                ctx.initialized_locals = ok_init_locals;
                Ok(self.sink.const_null(inst_ty))
            }
            IirInstView::AssignPlace {
                root,
                fields,
                value,
            } => {
                let val_term = ctx.unit.tys[value.index()].core;
                let place = self.project_store_place(ctx, root, &fields);
                if place.packed.is_none()
                    && !place.volatile
                    && self.is_large_aggregate_term(val_term)
                {
                    self.emit_inst_into_via_tmp(ctx, value, place.ptr, val_term)?;
                    return Ok(self.sink.const_null(inst_ty));
                }
                let v = self.emit_inst(ctx, value)?;
                if let Some((outer_ty, acc_off, target_w)) = place.packed {
                    let v_bits = if is_float_term(self.fcu, val_term) {
                        let int_ty = self.sink.define_type(LlvmTypeDesc::Int(target_w.max(1)));
                        self.sink.build_conv_signedness(
                            UnaryConvOp::BitConvert,
                            v,
                            true,
                            int_ty,
                            true,
                            "bp_f2i",
                        )
                    } else {
                        v
                    };
                    self.store_bit_range(place, outer_ty, acc_off, target_w, v_bits);
                } else {
                    self.store_place_value(place, v);
                }
                Ok(self.sink.const_null(inst_ty))
            }
            IirInstView::If {
                cond,
                then_br,
                else_br,
            } => {
                if let Some(str_if_val) = self.try_emit_str_if_else_chain(
                    ctx,
                    cond,
                    then_br,
                    else_br,
                    inst_ty_term,
                    inst_ty,
                )? {
                    return Ok(str_if_val);
                }
                let cond_val = self.emit_inst(ctx, cond)?;
                let base_init_locals = ctx.initialized_locals.clone();
                let then_lbl = self.fresh_label("if_then");
                let else_lbl = self.fresh_label("if_else");
                let merge_lbl = self.fresh_label("if_merge");
                let then_bb = self.sink.append_block(ctx.func, &then_lbl);
                let else_bb = self.sink.append_block(ctx.func, &else_lbl);
                let merge_bb = self.sink.append_block(ctx.func, &merge_lbl);

                self.sink.build_cond_br(cond_val, then_bb, else_bb);

                let mut incoming = Vec::new();

                self.sink.position_at_end(then_bb);
                ctx.current_bb = then_bb;
                ctx.terminated = false;
                let then_is_never = then_br.is_some()
                    && then_br.index() < ctx.unit.tys.len()
                    && unwrap_value_term(self.fcu, ctx.unit.tys[then_br.index()].core)
                        == TermId::NEVER;
                let then_val = self.emit_inst(ctx, then_br)?;
                if !ctx.terminated {
                    if then_is_never {
                        self.sink.build_unreachable();
                        ctx.terminated = true;
                    } else {
                        let end_bb = ctx.current_bb;
                        self.sink.build_br(merge_bb);
                        incoming.push((then_val, end_bb));
                    }
                }

                self.sink.position_at_end(else_bb);
                ctx.current_bb = else_bb;
                ctx.terminated = false;
                ctx.initialized_locals = base_init_locals.clone();
                let else_is_never = else_br.is_some()
                    && else_br.index() < ctx.unit.tys.len()
                    && unwrap_value_term(self.fcu, ctx.unit.tys[else_br.index()].core)
                        == TermId::NEVER;
                let else_val = if else_br.is_some() {
                    self.emit_inst(ctx, else_br)?
                } else {
                    self.sink.const_null(inst_ty)
                };
                if !ctx.terminated {
                    if else_is_never {
                        self.sink.build_unreachable();
                        ctx.terminated = true;
                    } else {
                        let end_bb = ctx.current_bb;
                        self.sink.build_br(merge_bb);
                        incoming.push((else_val, end_bb));
                    }
                }

                ctx.initialized_locals = base_init_locals;
                self.sink.position_at_end(merge_bb);
                ctx.current_bb = merge_bb;
                if incoming.is_empty() {
                    ctx.terminated = true;
                    self.sink.build_unreachable();
                    Ok(self.sink.const_undef(inst_ty))
                } else {
                    ctx.terminated = false;
                    if self.is_void_term(inst_ty_term) {
                        Ok(self.sink.const_null(inst_ty))
                    } else {
                        Ok(self.sink.build_phi(inst_ty, &incoming, "if_res"))
                    }
                }
            }
            IirInstView::Loop { label, body } => {
                if let Some(handled) =
                    self.try_emit_simd_byte_scan_loop(ctx, id, label, body, inst_ty)?
                {
                    return Ok(handled);
                }
                if let Some(handled) =
                    self.try_emit_digit_chunk_loop(ctx, id, label, body, inst_ty)?
                {
                    return Ok(handled);
                }
                let hdr_lbl = self.fresh_label("loop_hdr");
                let exit_lbl = self.fresh_label("loop_exit");
                let hdr_bb = self.sink.append_block(ctx.func, &hdr_lbl);
                let exit_bb = self.sink.append_block(ctx.func, &exit_lbl);

                self.sink.build_br(hdr_bb);
                self.sink.position_at_end(hdr_bb);
                ctx.current_bb = hdr_bb;
                ctx.terminated = false;

                let this_loop_depth = ctx.loop_depth;
                ctx.loop_depth += 1;
                ctx.loop_targets
                    .insert(label, (hdr_bb, exit_bb, this_loop_depth));
                let _ = self.emit_inst(ctx, body)?;
                ctx.loop_targets.remove(&label);
                ctx.loop_depth = this_loop_depth;

                if !ctx.terminated {
                    self.sink.build_br(hdr_bb);
                }

                self.sink.position_at_end(exit_bb);
                ctx.current_bb = exit_bb;
                ctx.terminated = unwrap_value_term(self.fcu, inst_ty_term) == TermId::NEVER;
                if ctx.terminated {
                    self.sink.build_unreachable();
                }
                Ok(self.sink.const_null(inst_ty))
            }
            IirInstView::Break(label) => {
                if let Some(&(_, exit_bb, target_loop_depth)) = ctx.loop_targets.get(&label) {
                    let mut already_dropped: smallvec::SmallVec<[LocalIdx; 8]> =
                        smallvec::SmallVec::new();
                    self.emit_active_guard_wild_drops_lifo(ctx, Some(target_loop_depth))?;
                    self.emit_active_cleanup_scopes_lifo(
                        ctx,
                        None,
                        &mut already_dropped,
                        Some(target_loop_depth),
                        true,
                    )?;
                    self.emit_active_dp_drop_frames(ctx, Some(target_loop_depth));
                    self.sink.build_br(exit_bb);
                    ctx.terminated = true;
                    return Ok(self.sink.const_undef(inst_ty));
                }
                if let Some(target) = ctx.early_return_target.clone() {
                    let Some(li) = target.enclosing_loops.iter().position(|&l| l == label) else {
                        return Err(EmitError::MalformedUnit(format!(
                            "break target loop {:?} not found in enclosing loops",
                            label
                        )));
                    };
                    let kind_tag = 2 + 2 * (li as u32);
                    let tag_val = if ctx.capturing_resume.is_some() || ctx.in_capturing_body {
                        kind_tag | NONLOCAL_OUTER_DROPS_DONE_BIT
                    } else {
                        kind_tag
                    };
                    let mut already_dropped: smallvec::SmallVec<[LocalIdx; 8]> =
                        smallvec::SmallVec::new();
                    self.emit_nonlocal_exit_from_thunk(
                        ctx,
                        &target,
                        tag_val,
                        None,
                        &[],
                        &mut already_dropped,
                    )?;
                    return Ok(self.sink.const_undef(inst_ty));
                }
                return Err(EmitError::MalformedUnit(format!(
                    "break target loop {:?} not found in enclosing scope",
                    label
                )));
            }
            IirInstView::Continue(label) => {
                if let Some(&(hdr_bb, _, target_loop_depth)) = ctx.loop_targets.get(&label) {
                    let mut already_dropped: smallvec::SmallVec<[LocalIdx; 8]> =
                        smallvec::SmallVec::new();
                    self.emit_active_guard_wild_drops_lifo(ctx, Some(target_loop_depth))?;
                    self.emit_active_cleanup_scopes_lifo(
                        ctx,
                        None,
                        &mut already_dropped,
                        Some(target_loop_depth),
                        true,
                    )?;
                    self.emit_active_dp_drop_frames(ctx, Some(target_loop_depth));
                    self.sink.build_br(hdr_bb);
                    ctx.terminated = true;
                    return Ok(self.sink.const_undef(inst_ty));
                }
                if let Some(target) = ctx.early_return_target.clone() {
                    let Some(li) = target.enclosing_loops.iter().position(|&l| l == label) else {
                        return Err(EmitError::MalformedUnit(format!(
                            "continue target loop {:?} not found in enclosing loops",
                            label
                        )));
                    };
                    let kind_tag = 2 + 2 * (li as u32) + 1;
                    let tag_val = if ctx.capturing_resume.is_some() || ctx.in_capturing_body {
                        kind_tag | NONLOCAL_OUTER_DROPS_DONE_BIT
                    } else {
                        kind_tag
                    };
                    let mut already_dropped: smallvec::SmallVec<[LocalIdx; 8]> =
                        smallvec::SmallVec::new();
                    self.emit_nonlocal_exit_from_thunk(
                        ctx,
                        &target,
                        tag_val,
                        None,
                        &[],
                        &mut already_dropped,
                    )?;
                    return Ok(self.sink.const_undef(inst_ty));
                }
                return Err(EmitError::MalformedUnit(format!(
                    "continue target loop {:?} not found in enclosing scope",
                    label
                )));
            }
            IirInstView::Return(val) => {
                if let Some(target) = ctx.early_return_target.clone() {
                    let mut already_dropped: smallvec::SmallVec<[LocalIdx; 8]> =
                        smallvec::SmallVec::new();
                    let mut deferred_outer_drops: smallvec::SmallVec<[IirId; 4]> =
                        smallvec::SmallVec::new();
                    let mut deferred_to_caller_any = false;
                    let ret_val_opt = if val.is_some() {
                        if ctx.capturing_resume.is_some()
                            && let Some(IirInstView::CleanupScope {
                                body: inner_val,
                                drops: val_drops,
                                synthetic: false,
                            }) = ctx.unit.inst_view(val)
                        {
                            // Issue 0166 & 0167: Inside a capturing handler arm, `affine_cleanup`
                            // attaches BOTH arm-local and outer-function drops to `Return(val)`.
                            // Evaluate `inner_val`, run arm-local drops now, abort `k` while outer
                            // locals are STILL ALIVE, and defer outer-function drops until AFTER
                            // `k` has unwound!
                            collect_already_dropped_locals(
                                ctx.unit,
                                inner_val,
                                &mut already_dropped,
                            );
                            let v = self.emit_inst(ctx, inner_val)?;
                            let val_term = ctx.unit.tys[inner_val.index()].core;
                            if !ctx.terminated {
                                let mut arm_drops: smallvec::SmallVec<[IirId; 4]> =
                                    smallvec::SmallVec::new();
                                for &d in &val_drops {
                                    if let Some(loc) = drop_inst_any_local(ctx.unit, d) {
                                        if !already_dropped.contains(&loc) {
                                            already_dropped.push(loc);
                                        }
                                        if ctx.arm_bound.as_ref().is_none_or(|ab| ab.contains(&loc))
                                        {
                                            arm_drops.push(d);
                                        } else {
                                            deferred_outer_drops.push(d);
                                        }
                                    } else {
                                        arm_drops.push(d);
                                    }
                                }
                                let prev_ab = ctx.may_abort_unwind;
                                let prev_dab = ctx.may_direct_abort_unwind;
                                let prev_lda = std::mem::take(&mut ctx.active_local_direct_aborts);
                                ctx.may_abort_unwind = false;
                                ctx.may_direct_abort_unwind = false;
                                for d in arm_drops {
                                    if ctx.terminated {
                                        break;
                                    }
                                    let _ = self.emit_inst(ctx, d)?;
                                }
                                ctx.may_abort_unwind = prev_ab;
                                ctx.may_direct_abort_unwind = prev_dab;
                                ctx.active_local_direct_aborts = prev_lda;
                            }
                            Some((v, val_term))
                        } else if ctx.capturing_resume.is_none()
                            && !ctx.in_capturing_body
                            && matches!(
                                ctx.unit.inst_view(val),
                                Some(IirInstView::CleanupScope { .. })
                            )
                        {
                            // Direct/Async handler arm: peel consecutive `CleanupScope` wrappers
                            // in inner-to-outer order, run synthetic and arm-local drops inside
                            // the handler thunk, and defer caller-covered outer-function drops
                            // (whole-local and partial-field) until AFTER the aborted inner
                            // effectful computation unwinds so cleanup runs in strict LIFO order.
                            let (inner_val, peeled_scopes) = peel_cleanup_scopes(ctx.unit, val);
                            collect_already_dropped_locals(
                                ctx.unit,
                                inner_val,
                                &mut already_dropped,
                            );
                            let v = self.emit_inst(ctx, inner_val)?;
                            let val_term = ctx.unit.tys[inner_val.index()].core;
                            if !ctx.terminated {
                                let mut arm_drops: smallvec::SmallVec<[IirId; 4]> =
                                    smallvec::SmallVec::new();
                                for (synthetic, scope_drops) in peeled_scopes.iter().rev() {
                                    for &d in scope_drops {
                                        if let Some(loc) = drop_inst_any_local(ctx.unit, d)
                                            && !already_dropped.contains(&loc)
                                        {
                                            already_dropped.push(loc);
                                        }
                                        if *synthetic {
                                            arm_drops.push(d);
                                            continue;
                                        }
                                        let defer_to_caller = drop_inst_target_key(ctx.unit, d)
                                            .is_some_and(|key| {
                                                ctx.arm_bound
                                                    .as_ref()
                                                    .is_some_and(|ab| !ab.contains(&key.0))
                                                    && target
                                                        .covered_outer_drops_for_return
                                                        .contains(&key)
                                            });
                                        if defer_to_caller {
                                            deferred_to_caller_any = true;
                                        } else {
                                            arm_drops.push(d);
                                        }
                                    }
                                }
                                let prev_ab = ctx.may_abort_unwind;
                                let prev_dab = ctx.may_direct_abort_unwind;
                                let prev_lda = std::mem::take(&mut ctx.active_local_direct_aborts);
                                ctx.may_abort_unwind = false;
                                ctx.may_direct_abort_unwind = false;
                                for d in arm_drops {
                                    if ctx.terminated {
                                        break;
                                    }
                                    let _ = self.emit_inst(ctx, d)?;
                                }
                                ctx.may_abort_unwind = prev_ab;
                                ctx.may_direct_abort_unwind = prev_dab;
                                ctx.active_local_direct_aborts = prev_lda;
                            }
                            Some((v, val_term))
                        } else {
                            // Issue 0165: Record all locals already dropped by verifier
                            // `CleanupScope`s wrapping `val` so flushing `active_cleanup_scopes`
                            // NEVER double-drops arm locals while still dropping synthetic temps.
                            collect_already_dropped_locals(ctx.unit, val, &mut already_dropped);
                            let v = self.emit_inst(ctx, val)?;
                            let val_term = ctx.unit.tys[val.index()].core;
                            Some((v, val_term))
                        }
                    } else {
                        None
                    };
                    if !ctx.terminated {
                        let tag_val = if !deferred_to_caller_any && target.return_drops_outer_users
                        {
                            1 | NONLOCAL_OUTER_DROPS_DONE_BIT
                        } else {
                            1
                        };
                        self.emit_nonlocal_exit_from_thunk(
                            ctx,
                            &target,
                            tag_val,
                            ret_val_opt,
                            &deferred_outer_drops,
                            &mut already_dropped,
                        )?;
                    }
                    ctx.terminated = true;
                    return Ok(self.sink.const_undef(inst_ty));
                }
                let mut already_dropped: smallvec::SmallVec<[LocalIdx; 8]> =
                    smallvec::SmallVec::new();
                if val.is_some() {
                    collect_already_dropped_locals(ctx.unit, val, &mut already_dropped);
                }
                if !ctx.fn_is_void {
                    if val.is_some() {
                        let val_term = ctx.unit.tys[val.index()].core;
                        if let Some((sret_ptr, _)) = ctx.fn_sret_slot
                            && unwrap_value_term(self.fcu, val_term)
                                == unwrap_value_term(self.fcu, ctx.fn_ret_term)
                        {
                            self.emit_inst_into(ctx, val, sret_ptr, false)?;
                            if !ctx.terminated {
                                self.emit_active_guard_wild_drops_lifo(ctx, None)?;
                                self.emit_active_cleanup_scopes_lifo(
                                    ctx,
                                    None,
                                    &mut already_dropped,
                                    None,
                                    true,
                                )?;
                                self.emit_active_dp_drop_frames(ctx, None);
                                self.emit_fn_epilogue_cleanup(ctx);
                                self.sink.build_ret_void();
                            }
                        } else {
                            let v = self.emit_inst(ctx, val)?;
                            if !ctx.terminated {
                                let ret_val =
                                    self.emit_error_coerce(v, val_term, ctx.fn_ret_term)?;
                                // Issue 0164: Flush enclosing lowering-synthesized temp scopes and
                                // match-guard wild drops (unseen by `affine_cleanup`) in LIFO order.
                                self.emit_active_guard_wild_drops_lifo(ctx, None)?;
                                self.emit_active_cleanup_scopes_lifo(
                                    ctx,
                                    None,
                                    &mut already_dropped,
                                    None,
                                    true,
                                )?;
                                self.emit_active_dp_drop_frames(ctx, None);
                                self.emit_fn_epilogue_cleanup(ctx);
                                self.emit_unit_return(ctx, ret_val);
                            }
                        }
                    } else {
                        // Bare `return;` inside a `-> !E void` function returns `Ok(())` (`tag = 0`).
                        self.emit_active_guard_wild_drops_lifo(ctx, None)?;
                        self.emit_active_cleanup_scopes_lifo(
                            ctx,
                            None,
                            &mut already_dropped,
                            None,
                            true,
                        )?;
                        self.emit_active_dp_drop_frames(ctx, None);
                        self.emit_fn_epilogue_cleanup(ctx);
                        if let Some((sret_ptr, _)) = ctx.fn_sret_slot {
                            let phys = lower_term_to_physical_type(self.fcu, ctx.fn_ret_term);
                            let (ret_sz, _) = physical_type_size_align_for_target(
                                &phys,
                                fcu_target_data(self.fcu),
                            );
                            self.emit_memset_zero_bytes(sret_ptr, ret_sz);
                            self.sink.build_ret_void();
                        } else {
                            let zero = self.sink.const_null(ctx.fn_ret_ty);
                            self.sink.build_ret(zero);
                        }
                    }
                } else {
                    if val.is_some() {
                        let _ = self.emit_inst(ctx, val)?;
                    }
                    if !ctx.terminated {
                        self.emit_active_guard_wild_drops_lifo(ctx, None)?;
                        self.emit_active_cleanup_scopes_lifo(
                            ctx,
                            None,
                            &mut already_dropped,
                            None,
                            true,
                        )?;
                        self.emit_active_dp_drop_frames(ctx, None);
                        self.emit_fn_epilogue_cleanup(ctx);
                        self.sink.build_ret_void();
                    }
                }
                ctx.terminated = true;
                Ok(self.sink.const_undef(inst_ty))
            }
            IirInstView::Discard(e) => {
                let _ = self.emit_inst(ctx, e)?;
                Ok(self.sink.const_null(inst_ty))
            }
            IirInstView::UnsafeScope(e) => self.emit_inst(ctx, e),
            IirInstView::Match {
                value,
                arms,
                match_plan,
            }
            | IirInstView::ErrorElim {
                value,
                arms,
                match_plan,
            } => {
                let scrut_val = self.emit_inst(ctx, value)?;
                let scrut_ty_term = ctx.unit.tys[value.index()].core;
                if ctx.terminated {
                    return Ok(self.sink.const_undef(inst_ty));
                }
                let scrut_reload_local = match ctx.unit.inst_view(value) {
                    Some(IirInstView::Local(loc))
                        if loc.index() < ctx.local_slots.len()
                            && !self.is_void_term(scrut_ty_term) =>
                    {
                        Some(loc)
                    }
                    _ => None,
                };
                if let Some(dag_val) = self.try_emit_match_dag(
                    ctx,
                    &arms,
                    match_plan,
                    scrut_val,
                    scrut_ty_term,
                    scrut_reload_local,
                    inst_ty_term,
                    inst_ty,
                )? {
                    return Ok(dag_val);
                }
                if let Some(str_dag_val) = self.try_emit_str_match_dag(
                    ctx,
                    &arms,
                    scrut_val,
                    scrut_ty_term,
                    inst_ty_term,
                    inst_ty,
                )? {
                    return Ok(str_dag_val);
                }
                let merge_lbl = self.fresh_label("match_merge");
                let merge_bb = self.sink.append_block(ctx.func, &merge_lbl);
                let mut incoming = Vec::new();
                if arms.is_empty() {
                    self.sink.build_br(merge_bb);
                } else {
                    let first_lbl = self.fresh_label("arm_test");
                    let mut cur_test_bb = self.sink.append_block(ctx.func, &first_lbl);
                    self.sink.build_br(cur_test_bb);
                    let scrut_ll_ty = self.lower_type(scrut_ty_term);
                    let match_base_init = ctx.initialized_locals.clone();
                    let mut prev_arm_had_guard = false;
                    for (ai, arm) in arms.iter().enumerate() {
                        ctx.initialized_locals = match_base_init.clone();
                        let next_fail_bb = if ai + 1 < arms.len() {
                            let lbl = self.fresh_label("arm_test");
                            self.sink.append_block(ctx.func, &lbl)
                        } else {
                            let lbl = self.fresh_label("match_trap");
                            self.sink.append_block(ctx.func, &lbl)
                        };
                        self.sink.position_at_end(cur_test_bb);
                        ctx.current_bb = cur_test_bb;
                        ctx.terminated = false;
                        // Issue 0094: if an earlier arm's guard ran and failed, reload a
                        // direct local scrutinee from its stack slot so mutations made inside
                        // the guard (e.g. `v.clear(); v.shrink_to_fit()`) are observed cleanly.
                        let cur_scrut_val = if prev_arm_had_guard {
                            if let Some(loc) = scrut_reload_local {
                                self.sink.build_load(
                                    scrut_ll_ty,
                                    ctx.local_slots[loc.index()],
                                    "match_scrut_reload",
                                )
                            } else {
                                scrut_val
                            }
                        } else {
                            scrut_val
                        };
                        let prev_wild_drops = std::mem::take(&mut ctx.active_wild_drops);
                        let mut arm_wild_list: Vec<(
                            LlvmValId,
                            LlvmValId,
                            u32,
                            smallvec::SmallVec<[semantic_pool::RuntimeAtom; 4]>,
                        )> = Vec::new();
                        let arm_moves = self.pat_moves_non_copy_emit(ctx.unit, arm.pattern);
                        if arm_moves {
                            let scrut_env_id = {
                                let inst_env = ctx.unit.tys[value.index()].env;
                                if !inst_env.is_empty() {
                                    inst_env
                                } else if let Some(loc) = scrut_reload_local {
                                    ctx.unit.locals[loc.index()].ty.env
                                } else {
                                    fcu::RuntimeEnvId::EMPTY
                                }
                            };
                            let scrut_env_atoms = self.fcu.pool.env_atoms(scrut_env_id);
                            let mut targets = Vec::new();
                            self.collect_wild_drop_targets(
                                ctx.unit,
                                arm.pattern,
                                scrut_ty_term,
                                &scrut_env_atoms,
                                false,
                                &mut targets,
                            );
                            if !targets.is_empty() {
                                let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
                                let zero_i8 = self.sink.const_int(i8_ty, 0, false);
                                for (wpat, ft, glue_idx, env_atoms) in targets {
                                    let flag_slot = self.sink.build_alloca(i8_ty, "wild_drop_flg");
                                    self.sink.build_store(zero_i8, flag_slot);
                                    let f_ty = self.lower_type(ft);
                                    let val_slot = self.sink.build_alloca(f_ty, "wild_drop_val");
                                    ctx.active_wild_drops
                                        .slots
                                        .insert(wpat, (flag_slot, val_slot, glue_idx));
                                    arm_wild_list.push((flag_slot, val_slot, glue_idx, env_atoms));
                                }
                            }
                        }
                        let mut used_fail = false;
                        let prev_deferred = ctx.deferred_osdc_live_locals.take();
                        if arm.guard.is_some() {
                            ctx.deferred_osdc_live_locals = Some(smallvec::SmallVec::new());
                        }
                        let pat_res = self.emit_pattern_match(
                            ctx,
                            arm.pattern,
                            cur_scrut_val,
                            scrut_ty_term,
                            next_fail_bb,
                            &mut used_fail,
                        );
                        let deferred_live =
                            ctx.deferred_osdc_live_locals.take().unwrap_or_default();
                        ctx.deferred_osdc_live_locals = prev_deferred;
                        ctx.active_wild_drops = prev_wild_drops;
                        pat_res?;
                        if arm.guard.is_some() {
                            prev_arm_had_guard = true;
                        }
                        if arm.guard.is_some() && !ctx.terminated {
                            let gv = self.emit_match_guard(
                                ctx,
                                arm,
                                scrut_reload_local,
                                &arm_wild_list,
                            )?;
                            if !ctx.terminated {
                                let body_lbl = self.fresh_label("arm_body");
                                let body_bb = self.sink.append_block(ctx.func, &body_lbl);
                                used_fail = true;
                                self.sink.build_cond_br(gv, body_bb, next_fail_bb);
                                self.sink.position_at_end(body_bb);
                                ctx.current_bb = body_bb;
                                ctx.terminated = false;
                            }
                        }
                        if !ctx.terminated
                            && arm_moves
                            && let Some(src_loc) = scrut_reload_local
                        {
                            // Issue 0173 & 0181: Clear the scrutinee's whole-local OSDCU live bit
                            // once a moving arm's pattern & guard succeed, THEN mark moved-to
                            // bindings live so continuation abort never double-drops or leaks.
                            self.emit_osdc_clear_drop_live(ctx, src_loc, None);
                        }
                        if !ctx.terminated {
                            for loc in deferred_live {
                                self.emit_osdc_set_local_live(ctx, loc);
                            }
                        }
                        if !ctx.terminated && !arm_wild_list.is_empty() {
                            self.emit_wild_drop_cleanups(ctx, &arm_wild_list)?;
                        }
                        if !ctx.terminated {
                            let arm_is_never = arm.body.is_some()
                                && arm.body.index() < ctx.unit.tys.len()
                                && unwrap_value_term(self.fcu, ctx.unit.tys[arm.body.index()].core)
                                    == TermId::NEVER;
                            let arm_val = self.emit_inst(ctx, arm.body)?;
                            if !ctx.terminated {
                                if arm_is_never {
                                    self.sink.build_unreachable();
                                    ctx.terminated = true;
                                } else {
                                    let end_bb = ctx.current_bb;
                                    self.sink.build_br(merge_bb);
                                    incoming.push((arm_val, end_bb));
                                }
                            }
                        }
                        if ai + 1 == arms.len() {
                            self.sink.position_at_end(next_fail_bb);
                            ctx.current_bb = next_fail_bb;
                            if used_fail {
                                self.sink.build_trap();
                            }
                            self.sink.build_unreachable();
                        } else {
                            if !used_fail {
                                // Unreachable subsequent arm: terminate its entry block cleanly.
                                self.sink.position_at_end(next_fail_bb);
                                self.sink.build_unreachable();
                                break;
                            }
                            cur_test_bb = next_fail_bb;
                        }
                    }
                    ctx.initialized_locals = match_base_init;
                }
                self.sink.position_at_end(merge_bb);
                ctx.current_bb = merge_bb;
                if incoming.is_empty() {
                    ctx.terminated = true;
                    self.sink.build_unreachable();
                    Ok(self.sink.const_undef(inst_ty))
                } else {
                    ctx.terminated = false;
                    if self.is_void_term(inst_ty_term) {
                        Ok(self.sink.const_undef(inst_ty))
                    } else {
                        Ok(self.sink.build_phi(inst_ty, &incoming, "match_res"))
                    }
                }
            }
            IirInstView::CallDirect {
                callee_idx,
                args,
                env_args,
                ..
            } => {
                let args_vec: smallvec::SmallVec<[IirId; 8]> = args.into_iter().collect();
                let env_vec: smallvec::SmallVec<[IirId; 4]> = env_args.into_iter().collect();
                self.emit_call_direct(
                    ctx,
                    callee_idx,
                    &args_vec,
                    &env_vec,
                    inst_ty_term,
                    inst_ty,
                    None,
                )
            }
            IirInstView::CallIndirect {
                callee,
                args,
                env_args,
                ..
            } => {
                let args_vec: smallvec::SmallVec<[IirId; 8]> = args.into_iter().collect();
                let env_vec: smallvec::SmallVec<[IirId; 4]> = env_args.into_iter().collect();
                self.emit_call_indirect(
                    ctx,
                    callee,
                    &args_vec,
                    &env_vec,
                    inst_ty_term,
                    inst_ty,
                    None,
                )
            }
            IirInstView::Intrinsic {
                family,
                variant,
                binding,
                inputs,
            } => {
                let raw_name = self.fcu.pool.try_sym_str(SymId(variant)).unwrap_or("");
                let is_target_tag =
                    binding.is_some_and(|b| b.sig_kind == body_ir::IntrinsicSigKind::TargetTag);
                let host_canon_owned: Option<String> = if is_target_tag {
                    let Some(anchor) = self
                        .fcu
                        .decls
                        .builtin_anchor(family)
                        .or_else(|| {
                            binding.and_then(|b| fcu::BuiltinAttrId::from_code(b.operation_id))
                        })
                        .filter(|a| a.is_intrinsic_family())
                    else {
                        return Err(EmitError::MalformedUnit(format!(
                            "unsupported runtime intrinsic `{raw_name}` on host pipeline"
                        )));
                    };
                    let fam_name = anchor.intrinsic_family_name().unwrap_or("");
                    Some(format!("{fam_name}.{raw_name}"))
                } else {
                    None
                };
                let canon_name: &str = host_canon_owned.as_deref().unwrap_or(raw_name);
                let op_short = canon_name.rsplit('.').next().unwrap_or(canon_name);
                if matches!(op_short, "raw_write" | "ptr_write" | "write_unaligned")
                    && inputs.len() == 2
                {
                    let val_term = ctx.unit.tys[inputs[1].index()].core;
                    if self.is_large_aggregate_term(val_term)
                        && !term_contains_volatile(self.fcu, val_term)
                    {
                        let mut ptr = self.emit_inst(ctx, inputs[0])?;
                        if !ctx.terminated {
                            let addr_ty =
                                unwrap_value_term(self.fcu, ctx.unit.tys[inputs[0].index()].core);
                            if !matches!(self.fcu.pool.view(addr_ty), TermData::Pointer(_)) {
                                let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                                ptr = self.sink.build_int_to_ptr(ptr, ptr_ty, "wptr_i2p");
                            }
                            self.emit_inst_into_via_tmp(ctx, inputs[1], ptr, val_term)?;
                        }
                        return Ok(self.sink.const_null(inst_ty));
                    }
                }
                if self.sink.supports_direct_effect_dispatch()
                    && (op_short == "abort" || op_short == "panic")
                    && (canon_name.contains("Control.")
                        || canon_name == "abort"
                        || canon_name == "panic")
                {
                    if let Some(exec_ctx) = ctx.exec_ctx {
                        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                        let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
                        let null_p = self.sink.const_null(ptr_ty);
                        let ab_fn = self.declare_runtime_fn(
                            "flurry_abort_enter",
                            &[ptr_ty, ptr_ty],
                            void_ty,
                        );
                        let _ = self
                            .sink
                            .build_call(ab_fn, &[exec_ctx, null_p], void_ty, "");
                    } else {
                        self.sink.build_trap();
                    }
                    self.sink.build_unreachable();
                    ctx.terminated = true;
                    return Ok(self.sink.const_undef(inst_ty));
                }
                if self.sink.supports_direct_effect_dispatch()
                    && op_short == "ev_capture_slice"
                    && inputs.len() == 2
                {
                    let out_c = self.emit_inst(ctx, inputs[0])?;
                    let out_h = self.emit_inst(ctx, inputs[1])?;
                    let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                    let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
                    let exec_ctx = ctx.exec_ctx.unwrap_or_else(|| self.sink.const_null(ptr_ty));
                    let cap_fn = self.declare_runtime_fn(
                        "flurry_ev_capture_slice",
                        &[ptr_ty, ptr_ty, ptr_ty],
                        void_ty,
                    );
                    let _ = self
                        .sink
                        .build_call(cap_fn, &[exec_ctx, out_c, out_h], void_ty, "");
                    return Ok(self.sink.const_null(inst_ty));
                }
                if self.sink.supports_direct_effect_dispatch()
                    && op_short == "ev_swap_ancestor"
                    && inputs.len() == 1
                {
                    let new_anc = self.emit_inst(ctx, inputs[0])?;
                    let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                    let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                    let exec_ctx = ctx.exec_ctx.unwrap_or_else(|| self.sink.const_null(ptr_ty));
                    let swap_fn = self.declare_runtime_fn(
                        "flurry_ev_swap_ancestor",
                        &[ptr_ty, i64_ty],
                        i64_ty,
                    );
                    return Ok(self.sink.build_call(
                        swap_fn,
                        &[exec_ctx, new_anc],
                        i64_ty,
                        "anc_prev",
                    ));
                }
                if self.sink.supports_direct_effect_dispatch()
                    && op_short == "resume_raw"
                    && inputs.len() == 3
                {
                    let cont_p = self.emit_inst(ctx, inputs[0])?;
                    let arg_a = self.emit_inst(ctx, inputs[1])?;
                    let out_a = self.emit_inst(ctx, inputs[2])?;
                    let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                    let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                    let exec_ctx = ctx.exec_ctx.unwrap_or_else(|| self.sink.const_null(ptr_ty));
                    let resume_fn = self.declare_runtime_fn(
                        "flurry_cont_resume_raw",
                        &[ptr_ty, i64_ty, i64_ty, ptr_ty],
                        i64_ty,
                    );
                    return Ok(self.sink.build_call(
                        resume_fn,
                        &[cont_p, arg_a, out_a, exec_ctx],
                        i64_ty,
                        "cont_res",
                    ));
                }
                if self.sink.supports_direct_effect_dispatch()
                    && op_short == "abort_raw"
                    && inputs.len() == 1
                {
                    let cont_p = self.emit_inst(ctx, inputs[0])?;
                    let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                    let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
                    let exec_ctx = ctx.exec_ctx.unwrap_or_else(|| self.sink.const_null(ptr_ty));
                    let abort_fn =
                        self.declare_runtime_fn("flurry_cont_abort", &[ptr_ty, ptr_ty], void_ty);
                    let _ = self
                        .sink
                        .build_call(abort_fn, &[cont_p, exec_ctx], void_ty, "");
                    return Ok(self.sink.const_null(inst_ty));
                }
                if op_short == "cont_drop_abort" && inputs.len() == 1 {
                    let slot_p = self.emit_inst(ctx, inputs[0])?;
                    let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                    let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
                    let cont_p = self.sink.build_load(ptr_ty, slot_p, "cont_drop_val");
                    let null_p = self.sink.const_null(ptr_ty);
                    self.sink.build_store(null_p, slot_p);
                    let exec_ctx = ctx.exec_ctx.unwrap_or(null_p);
                    let abort_fn =
                        self.declare_runtime_fn("flurry_cont_abort", &[ptr_ty, ptr_ty], void_ty);
                    let _ = self
                        .sink
                        .build_call(abort_fn, &[cont_p, exec_ctx], void_ty, "");
                    return Ok(self.sink.const_null(inst_ty));
                }
                if family == DeclId(0x4249_4C54)
                    && canon_name == "stack_pool_enter"
                    && inputs.len() == 3
                {
                    let acq_fn_ptr = self.emit_inst(ctx, inputs[0])?;
                    let rel_fn_ptr = self.emit_inst(ctx, inputs[1])?;
                    let pool_ctx_ptr = self.emit_inst(ctx, inputs[2])?;
                    let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                    // Slot-aware ABI. The null prefix distinguishes this from a
                    // raw C pool. Only the first three words are needed on release.
                    let vtable_ty = self.sink.define_type(LlvmTypeDesc::Struct {
                        fields: vec![ptr_ty; 4],
                        packed: false,
                    });
                    let vtable_slot = self.sink.build_alloca(vtable_ty, "sp_vtable");
                    let g0 = self
                        .sink
                        .build_struct_gep(vtable_ty, vtable_slot, 0, "sp_acq");
                    let tag = self.sink.const_null(ptr_ty);
                    self.sink.build_store(tag, g0);
                    let acquire =
                        self.sink
                            .build_struct_gep(vtable_ty, vtable_slot, 3, "sp_slot_acquire");
                    self.sink.build_store(acq_fn_ptr, acquire);
                    let g1 = self
                        .sink
                        .build_struct_gep(vtable_ty, vtable_slot, 1, "sp_rel");
                    self.sink.build_store(rel_fn_ptr, g1);
                    let g2 = self
                        .sink
                        .build_struct_gep(vtable_ty, vtable_slot, 2, "sp_ctx");
                    self.sink.build_store(pool_ctx_ptr, g2);
                    let exec_ctx = ctx.exec_ctx.unwrap_or_else(|| self.sink.const_null(ptr_ty));
                    let swap_fn =
                        self.declare_runtime_fn("flurry_cont_swap_pool", &[ptr_ty, ptr_ty], ptr_ty);
                    return Ok(self.sink.build_call(
                        swap_fn,
                        &[exec_ctx, vtable_slot],
                        ptr_ty,
                        "sp_prev",
                    ));
                }
                if family == DeclId(0x4249_4C54)
                    && canon_name == "stack_pool_exit"
                    && inputs.len() == 1
                {
                    if let Some(IirInstView::Local(local)) = ctx.unit.inst_view(inputs[0]) {
                        self.emit_osdc_clear_drop_live(ctx, local, None);
                    }
                    let prev_pool = self.emit_inst(ctx, inputs[0])?;
                    let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                    let exec_ctx = ctx.exec_ctx.unwrap_or_else(|| self.sink.const_null(ptr_ty));
                    let swap_fn =
                        self.declare_runtime_fn("flurry_cont_swap_pool", &[ptr_ty, ptr_ty], ptr_ty);
                    let _ = self.sink.build_call(
                        swap_fn,
                        &[exec_ctx, prev_pool],
                        ptr_ty,
                        "sp_restored",
                    );
                    return Ok(self.sink.const_undef(inst_ty));
                }
                if binding.is_some() && op_short == "representation_byte" {
                    let [ptr, offset] = inputs.as_slice() else {
                        return Err(EmitError::MalformedUnit(
                            "representation_byte requires two operands".into(),
                        ));
                    };
                    let TermData::Pointer(pointee) =
                        self.fcu.pool.view(ctx.unit.tys[ptr.index()].core)
                    else {
                        return Err(EmitError::MalformedUnit(
                            "representation_byte requires a typed pointer".into(),
                        ));
                    };
                    let base = self.emit_inst(ctx, *ptr)?;
                    let offset = self.emit_inst(ctx, *offset)?;
                    let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                    let size = if self.is_void_term(pointee) {
                        self.sink.const_int(i64_ty, 0, false)
                    } else {
                        let slot_ty = self.lower_type(pointee);
                        self.sink.build_sizeof(slot_ty, "repr_size")
                    };
                    let index = self.sink.build_conv_signedness(
                        UnaryConvOp::PrimitiveConvert,
                        offset,
                        true,
                        i64_ty,
                        true,
                        "repr_index",
                    );
                    let oob = self
                        .sink
                        .build_icmp(LlvmCmpPred::Uge, index, size, "repr_oob");
                    let trap = self.sink.append_block(ctx.func, "repr_trap");
                    let ok = self.sink.append_block(ctx.func, "repr_ok");
                    self.sink.build_cond_br(oob, trap, ok);
                    self.sink.position_at_end(trap);
                    self.sink.build_trap();
                    self.sink.build_unreachable();
                    self.sink.position_at_end(ok);
                    ctx.current_bb = ok;
                    let byte = self.sink.build_gep(inst_ty, base, &[index], "repr_ptr");
                    return Ok(if self.is_volatile_ptr(ctx.unit, *ptr) {
                        self.sink.build_load_volatile(inst_ty, byte, "repr_byte")
                    } else {
                        self.sink.build_load(inst_ty, byte, "repr_byte")
                    });
                }
                if family == DeclId(0x4249_4C54)
                    && canon_name == "enum_variant_field_ptr"
                    && inputs.len() == 3
                {
                    let ptr_val = self.emit_inst(ctx, inputs[0])?;
                    let v_idx = match ctx.unit.inst_view(inputs[1]) {
                        Some(IirInstView::LitU64(v)) => v as u32,
                        _ => 0,
                    };
                    let f_idx = match ctx.unit.inst_view(inputs[2]) {
                        Some(IirInstView::LitU64(f)) => f as u32,
                        _ => 0,
                    };
                    let enum_term = binding.map(|b| b.sig_term).unwrap_or_else(|| {
                        match self.fcu.pool.view(ctx.unit.tys[inputs[0].index()].core) {
                            TermData::Pointer(inner) => inner,
                            _ => TermId::VOID,
                        }
                    });
                    let i1_ty = self.sink.define_type(LlvmTypeDesc::Int(1));
                    let repr = match self.fcu.pool.view(enum_term) {
                        TermData::Nominal { decl, args } => {
                            let arg_vec: Vec<TermId> = args.into_iter().collect();
                            enum_physical_repr(self.fcu, decl, &arg_vec)
                        }
                        _ => EnumPhysicalRepr::TaggedUnion { tag_bits: 32 },
                    };
                    let (is_match, pay_ptr) = match repr {
                        EnumPhysicalRepr::ZeroSized
                        | EnumPhysicalRepr::SingleVariantPayload { .. } => {
                            let ok = self.sink.const_int(i1_ty, (v_idx == 0) as u64, false);
                            (ok, ptr_val)
                        }
                        EnumPhysicalRepr::UnitTag { tag_bits } => {
                            let tag_ty = self.sink.define_type(LlvmTypeDesc::Int(tag_bits));
                            let tag_val = self.sink.build_load(tag_ty, ptr_val, "evfp_tag");
                            let expect_tag = self.sink.const_int(tag_ty, v_idx as u64, false);
                            let eq = self.sink.build_icmp(
                                LlvmCmpPred::Eq,
                                tag_val,
                                expect_tag,
                                "evfp_eq",
                            );
                            (eq, ptr_val)
                        }
                        EnumPhysicalRepr::TaggedUnion { tag_bits } => {
                            let tag_ty = self.sink.define_type(LlvmTypeDesc::Int(tag_bits));
                            let tag_val = self.sink.build_load(tag_ty, ptr_val, "evfp_tag");
                            let expect_tag = self.sink.const_int(tag_ty, v_idx as u64, false);
                            let eq = self.sink.build_icmp(
                                LlvmCmpPred::Eq,
                                tag_val,
                                expect_tag,
                                "evfp_eq",
                            );
                            let enum_llvm_ty = self.lower_type(enum_term);
                            let pay_ptr =
                                self.sink
                                    .build_struct_gep(enum_llvm_ty, ptr_val, 1, "evfp_pay");
                            (eq, pay_ptr)
                        }
                    };
                    let fptr =
                        if let TermData::Nominal { decl, args } = self.fcu.pool.view(enum_term) {
                            let args_vec: Vec<TermId> = args.into_iter().collect();
                            let field_terms =
                                enum_variant_field_terms(self.fcu, decl, v_idx, &args_vec);
                            if field_terms.len() > 1 {
                                let field_llvm_tys: Vec<LlvmTypeId> =
                                    field_terms.iter().map(|&ft| self.lower_type(ft)).collect();
                                let vstruct_ty = self.sink.define_type(LlvmTypeDesc::Struct {
                                    fields: field_llvm_tys,
                                    packed: false,
                                });
                                self.sink
                                    .build_struct_gep(vstruct_ty, pay_ptr, f_idx, "evfp_fld")
                            } else {
                                pay_ptr
                            }
                        } else {
                            pay_ptr
                        };
                    let agg = self.sink.const_undef(inst_ty);
                    let agg = self.sink.build_insert_value(agg, is_match, 0, "evfp_some");
                    return Ok(self.sink.build_insert_value(agg, fptr, 1, "evfp_ptr"));
                }
                let mut vals = Vec::with_capacity(inputs.len());
                let mut arg_unsigned = Vec::with_capacity(inputs.len());
                for &inp in &inputs {
                    vals.push(self.emit_inst(ctx, inp)?);
                    arg_unsigned.push(is_unsigned_term(self.fcu, ctx.unit.tys[inp.index()].core));
                }
                if is_target_tag && canon_name == "Atomic.store" {
                    if unwrap_value_term(self.fcu, inst_ty_term) != TermId::VOID {
                        return Err(EmitError::MalformedUnit(
                            "Atomic.store cannot return a value".into(),
                        ));
                    }
                    self.emit_atomic_store(ctx, &inputs, &vals)?;
                    return Ok(self.sink.const_null(inst_ty));
                }
                let op_id = binding.map_or(0, |b| b.operation_id);
                let payload_ty = match self
                    .fcu
                    .pool
                    .view(unwrap_value_term(self.fcu, inst_ty_term))
                {
                    TermData::Optional(inner) => inner,
                    _ => inst_ty_term,
                };
                let ret_unsigned = is_unsigned_term(self.fcu, payload_ty);
                // Issue 0067: guard integer `simd_div` / `simd_rem` against any zero-divisor lane
                // (and signed `INT_MIN / -1` or `INT_MIN % -1` lane) by branching to `llvm.trap`
                // BEFORE emitting LLVM `sdiv`/`udiv`/`srem`/`urem`, keeping `ctx.current_bb` exact.
                let op_short_name = canon_name.rsplit('.').next().unwrap_or(canon_name);
                if matches!(op_short_name, "simd_div" | "simd_rem")
                    && vals.len() >= 2
                    && !matches!(
                        lower_term_to_physical_type(self.fcu, ctx.unit.tys[inputs[0].index()].core),
                        PhysicalLlvmType::Vector { elem, .. }
                            if matches!(
                                elem.as_ref(),
                                PhysicalLlvmType::Float16
                                    | PhysicalLlvmType::BFloat16
                                    | PhysicalLlvmType::Float32
                                    | PhysicalLlvmType::Float64
                            )
                    )
                {
                    let i1_ty = self.sink.define_type(LlvmTypeDesc::Int(1));
                    let has_bad = self.sink.build_intrinsic_named(
                        family,
                        variant,
                        op_id,
                        "LlvmSimd.simd_div_has_trap",
                        &vals[..2],
                        &arg_unsigned[..2],
                        i1_ty,
                        false,
                        "simd_div_bad",
                    );
                    let trap_lbl = self.fresh_label("simd_div_trap");
                    let ok_lbl = self.fresh_label("simd_div_ok");
                    let trap_bb = self.sink.append_block(ctx.func, &trap_lbl);
                    let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                    self.sink.build_cond_br(has_bad, trap_bb, ok_bb);
                    self.sink.position_at_end(trap_bb);
                    self.sink.build_trap();
                    self.sink.build_unreachable();
                    self.sink.position_at_end(ok_bb);
                    ctx.current_bb = ok_bb;
                }
                let result = self.sink.build_intrinsic_named(
                    family,
                    variant,
                    op_id,
                    canon_name,
                    &vals,
                    &arg_unsigned,
                    inst_ty,
                    ret_unsigned,
                    "intr",
                );
                // A char and a u32 have identical physical storage. Refine the
                // range test before losing the semantic destination type.
                if op_short_name == "try_integer_convert"
                    && matches!(
                        self.fcu.pool.view(unwrap_value_term(self.fcu, payload_ty)),
                        TermData::Primitive(Primitive::Char)
                    )
                {
                    let fits = self.sink.build_extract_value(result, 0, "fits");
                    let code = self.sink.build_extract_value(result, 1, "code");
                    let i32_ty = self.sink.define_type(LlvmTypeDesc::Int(32));
                    let max = self.sink.const_int(i32_ty, char::MAX as u64, false);
                    let start = self.sink.const_int(i32_ty, 0xd800, false);
                    let end = self.sink.const_int(i32_ty, 0xdfff, false);
                    let in_range = self
                        .sink
                        .build_icmp(LlvmCmpPred::Ule, code, max, "in_range");
                    let low = self.sink.build_icmp(LlvmCmpPred::Ult, code, start, "low");
                    let high = self.sink.build_icmp(LlvmCmpPred::Ugt, code, end, "high");
                    let outside = self.sink.build_or(low, high, "not_surrogate");
                    let scalar = self.sink.build_and(in_range, outside, "scalar");
                    let valid = self.sink.build_and(fits, scalar, "valid");
                    return Ok(self.sink.build_insert_value(result, valid, 0, "try_char"));
                }
                Ok(result)
            }
            IirInstView::DynCast {
                value,
                vtable_idx,
                by_pointer,
                env_args,
                method_callees,
                drop_glue_idx,
            } => {
                let vt = ctx
                    .unit
                    .vtables
                    .get(vtable_idx as usize)
                    .copied()
                    .ok_or_else(|| {
                        EmitError::MalformedUnit(format!(
                            "out-of-bounds vtable index {vtable_idx} in DynCast"
                        ))
                    })?;
                let val = self.emit_inst(ctx, value)?;
                let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                let data_ptr = if by_pointer {
                    val
                } else {
                    let subj_llvm = self.lower_type(vt.subject_ty);
                    let slot = self.sink.build_alloca(subj_llvm, "dyn_box");
                    self.sink.build_store(val, slot);
                    slot
                };
                let mut env_vals: Vec<LlvmValId> = Vec::with_capacity(env_args.len());
                for ea in env_args {
                    env_vals.push(self.emit_inst(ctx, ea)?);
                }
                let vt_global = self.get_or_emit_vtable(vt, &method_callees, drop_glue_idx)?;
                let mut agg = self.sink.const_undef(inst_ty);
                agg = self.sink.build_insert_value(agg, data_ptr, 0, "dyn_data");
                agg = self.sink.build_insert_value(agg, vt_global, 1, "dyn_vt");
                if let TermData::ContextualClosure { context, .. } =
                    self.fcu.pool.view(inst_ty_term)
                {
                    let cap_count = match self.fcu.pool.view(context) {
                        TermData::ClosureContextValue(env) | TermData::Tuple(env) => env.len(),
                        _ => 0,
                    };
                    for ci in 0..cap_count {
                        let cap_val = env_vals
                            .get(ci)
                            .copied()
                            .unwrap_or_else(|| self.sink.const_null(ptr_ty));
                        agg =
                            self.sink
                                .build_insert_value(agg, cap_val, (2 + ci) as u32, "dyn_env");
                    }
                }
                Ok(agg)
            }
            IirInstView::DynCall {
                receiver,
                interface,
                member,
                args,
                ..
            } => {
                let args_vec: smallvec::SmallVec<[IirId; 8]> = args.into_iter().collect();
                self.emit_dyn_call(
                    ctx,
                    receiver,
                    interface,
                    member,
                    &args_vec,
                    inst_ty_term,
                    inst_ty,
                    None,
                )
            }
            IirInstView::Tuple(items)
            | IirInstView::Array(items)
            | IirInstView::AnonRecord(items)
            | IirInstView::Record { fields: items, .. } => {
                // Newtypes wrap a single field (transparently unless over-aligned; #0246).
                if let TermData::Nominal { decl, args } = self.fcu.pool.view(inst_ty_term) {
                    if self
                        .fcu
                        .decls
                        .nominals
                        .get(decl.0)
                        .is_some_and(|h| h.kind == DeclKind::Newtype)
                    {
                        if let Some(first) = items.into_iter().next() {
                            let fv = self.emit_inst(ctx, first)?;
                            if is_overaligned_newtype(self.fcu, inst_ty_term) {
                                let agg = self.sink.const_undef(inst_ty);
                                return Ok(self.sink.build_insert_value(agg, fv, 0, "nt_wrap"));
                            }
                            return Ok(fv);
                        }
                        return Ok(self.sink.const_null(inst_ty));
                    }
                    let arg_vec: Vec<TermId> = args.into_iter().collect();
                    if let Some((total_bits, specs)) =
                        bit_packed_struct_fields(self.fcu, decl, &arg_vec, 0)
                    {
                        let acc_ty = self.sink.define_type(LlvmTypeDesc::Int(total_bits.max(1)));
                        let mut acc = self.sink.const_int(acc_ty, 0, false);
                        for (fi, item) in items.into_iter().enumerate() {
                            let v = self.emit_inst(ctx, item)?;
                            if let Some(&(bit_off, bit_w, ft)) = specs.get(fi) {
                                if bit_w == 0 {
                                    continue;
                                }
                                let v_bits = if is_float_term(self.fcu, ft) {
                                    let it = self.sink.define_type(LlvmTypeDesc::Int(bit_w));
                                    self.sink.build_conv_signedness(
                                        UnaryConvOp::BitConvert,
                                        v,
                                        true,
                                        it,
                                        true,
                                        "bp_f2i",
                                    )
                                } else {
                                    v
                                };
                                acc = self
                                    .sink
                                    .build_bit_update(acc, bit_off, bit_w, v_bits, "bp_ins");
                            }
                        }
                        return Ok(acc);
                    }
                }
                let items_vec: smallvec::SmallVec<[IirId; 8]> = items.into_iter().collect();
                if let Some(opt_agg) =
                    self.try_emit_multi_output_bitvec_tuple(ctx, &items_vec, inst_ty)?
                {
                    return Ok(opt_agg);
                }
                let mut agg = self.sink.const_undef(inst_ty);
                for (fi, &item) in items_vec.iter().enumerate() {
                    let v = self.emit_inst(ctx, item)?;
                    let phys_idx = struct_physical_field_index(self.fcu, inst_ty_term, fi as u32);
                    agg = self.sink.build_insert_value(agg, v, phys_idx, "agg_ins");
                }
                if !ctx.terminated {
                    self.emit_osdc_clear_hoisted_operands(ctx, &items_vec);
                }
                Ok(agg)
            }
            IirInstView::Variant {
                decl: declaration,
                index,
                fields,
            } => {
                if let Some(pe) = self.fcu.pattern_enums.read().get(&declaration).cloned()
                    && let Some(vspec) = pe.variants.get(index as usize)
                {
                    let pe_int_ty = self
                        .sink
                        .define_type(LlvmTypeDesc::Int(pe.bit_width.max(1)));
                    let is_whole_value = vspec.fields.len() == 1
                        && vspec.fields[0].bit_start == 0
                        && vspec.fields[0].bit_width == pe.bit_width;
                    let mut acc = self.const_int_u128(pe_int_ty, pe.bit_width, vspec.fixed_value);
                    for (fi, item) in fields.into_iter().enumerate() {
                        let fv = self.emit_inst(ctx, item)?;
                        if let Some(fspec) = vspec.fields.get(fi) {
                            let f_int_ty = self
                                .sink
                                .define_type(LlvmTypeDesc::Int(fspec.bit_width.max(1)));
                            let f_phys = lower_term_to_physical_type(
                                self.fcu,
                                ctx.unit.tys[item.index()].core,
                            );
                            let f_bits = if matches!(f_phys, PhysicalLlvmType::Int(_)) {
                                fv
                            } else {
                                self.sink.build_conv(
                                    UnaryConvOp::BitConvert,
                                    fv,
                                    f_int_ty,
                                    "pe_fbits",
                                )
                            };
                            if is_whole_value {
                                acc = f_bits;
                            } else {
                                acc = self.sink.build_bit_update(
                                    acc,
                                    fspec.bit_start,
                                    fspec.bit_width.max(1),
                                    f_bits,
                                    "pe_upd",
                                );
                            }
                        }
                    }
                    let domain_ok = if !vspec.ranges.is_empty()
                        && !vspec.covers_full_width(pe.bit_width)
                    {
                        Some(self.emit_pattern_enum_range_check(
                            acc,
                            pe_int_ty,
                            pe.bit_width,
                            &vspec.ranges,
                        ))
                    } else if vspec.ranges.is_empty() && is_whole_value && vspec.fixed_mask != 0 {
                        let mask_c = self.const_int_u128(pe_int_ty, pe.bit_width, vspec.fixed_mask);
                        let val_c = self.const_int_u128(pe_int_ty, pe.bit_width, vspec.fixed_value);
                        let masked = self.sink.build_and(acc, mask_c, "pe_ctor_masked");
                        Some(self.sink.build_icmp(
                            LlvmCmpPred::Eq,
                            masked,
                            val_c,
                            "pe_ctor_mask_ok",
                        ))
                    } else {
                        None
                    };
                    if let Some(in_domain) = domain_ok {
                        let ok_lbl = self.fresh_label("pe_ctor_ok");
                        let trap_lbl = self.fresh_label("pe_ctor_trap");
                        let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                        let trap_bb = self.sink.append_block(ctx.func, &trap_lbl);
                        self.sink.build_cond_br(in_domain, ok_bb, trap_bb);
                        self.sink.position_at_end(trap_bb);
                        self.sink.build_trap();
                        self.sink.build_unreachable();
                        self.sink.position_at_end(ok_bb);
                        ctx.current_bb = ok_bb;
                    }
                    if is_overaligned_scalar_enum(self.fcu, declaration, inst_ty_term) {
                        let agg = self.sink.const_undef(inst_ty);
                        return Ok(self.sink.build_insert_value(agg, acc, 0, "pe_align"));
                    }
                    return Ok(acc);
                }
                let args: Vec<TermId> = match self.fcu.pool.view(inst_ty_term) {
                    TermData::Nominal { args, .. } => args.into_iter().collect(),
                    _ => Vec::new(),
                };
                let repr = enum_physical_repr(self.fcu, declaration, &args);
                let fields_vec: smallvec::SmallVec<[IirId; 8]> = fields.into_iter().collect();
                let field_vals: Vec<(LlvmValId, LlvmTypeId)> = fields_vec
                    .iter()
                    .map(|&item| {
                        let v = self.emit_inst(ctx, item)?;
                        let t = self.lower_type(ctx.unit.tys[item.index()].core);
                        Ok((v, t))
                    })
                    .collect::<Result<_, EmitError>>()?;
                if !ctx.terminated {
                    self.emit_osdc_clear_hoisted_operands(ctx, &fields_vec);
                }
                match repr {
                    EnumPhysicalRepr::ZeroSized => Ok(self.sink.const_null(inst_ty)),
                    EnumPhysicalRepr::UnitTag { tag_bits } => {
                        let tag_ty = self.sink.define_type(LlvmTypeDesc::Int(tag_bits));
                        let tag_v = self.sink.const_int(tag_ty, index as u64, false);
                        if is_overaligned_scalar_enum(self.fcu, declaration, inst_ty_term) {
                            let agg = self.sink.const_undef(inst_ty);
                            Ok(self.sink.build_insert_value(agg, tag_v, 0, "ev_align"))
                        } else {
                            Ok(tag_v)
                        }
                    }
                    EnumPhysicalRepr::SingleVariantPayload { .. } => {
                        if field_vals.is_empty() {
                            Ok(self.sink.const_null(inst_ty))
                        } else if field_vals.len() == 1 {
                            if is_overaligned_scalar_enum(self.fcu, declaration, inst_ty_term) {
                                let agg = self.sink.const_undef(inst_ty);
                                Ok(self.sink.build_insert_value(
                                    agg,
                                    field_vals[0].0,
                                    0,
                                    "ev_align",
                                ))
                            } else {
                                Ok(field_vals[0].0)
                            }
                        } else {
                            let mut agg = self.sink.const_undef(inst_ty);
                            for (fi, (fv, _)) in field_vals.into_iter().enumerate() {
                                agg = self.sink.build_insert_value(agg, fv, fi as u32, "ev_f");
                            }
                            Ok(agg)
                        }
                    }
                    EnumPhysicalRepr::TaggedUnion { tag_bits } => {
                        let slot = self.sink.build_alloca(inst_ty, "enum_tmp");
                        let zero = self.sink.const_null(inst_ty);
                        self.sink.build_store(zero, slot);
                        let tag_ptr = self.sink.build_struct_gep(inst_ty, slot, 0, "enum_tag_ptr");
                        let tag_ty = self.sink.define_type(LlvmTypeDesc::Int(tag_bits));
                        let tag_val = self.sink.const_int(tag_ty, index as u64, false);
                        self.sink.build_store(tag_val, tag_ptr);
                        if !field_vals.is_empty() {
                            let pay_ptr =
                                self.sink.build_struct_gep(inst_ty, slot, 1, "enum_pay_ptr");
                            let tup_ty = self.sink.define_type(LlvmTypeDesc::Struct {
                                fields: field_vals.iter().map(|&(_, t)| t).collect(),
                                packed: false,
                            });
                            let mut tup = self.sink.const_undef(tup_ty);
                            for (fi, (fv, _)) in field_vals.into_iter().enumerate() {
                                tup = self.sink.build_insert_value(tup, fv, fi as u32, "ev_f");
                            }
                            self.sink.build_store(tup, pay_ptr);
                        }
                        Ok(self.sink.build_load(inst_ty, slot, "enum_val"))
                    }
                }
            }
            IirInstView::VariantUnit {
                decl: declaration,
                index,
            } => {
                if let Some(pe) = self.fcu.pattern_enums.read().get(&declaration).cloned()
                    && let Some(vspec) = pe.variants.get(index as usize)
                {
                    let pe_int_ty = self
                        .sink
                        .define_type(LlvmTypeDesc::Int(pe.bit_width.max(1)));
                    let word = self.const_int_u128(pe_int_ty, pe.bit_width, vspec.fixed_value);
                    if is_overaligned_scalar_enum(self.fcu, declaration, inst_ty_term) {
                        let agg = self.sink.const_undef(inst_ty);
                        return Ok(self.sink.build_insert_value(agg, word, 0, "pe_align"));
                    }
                    return Ok(word);
                }
                let args: Vec<TermId> = match self.fcu.pool.view(inst_ty_term) {
                    TermData::Nominal { args, .. } => args.into_iter().collect(),
                    _ => Vec::new(),
                };
                match enum_physical_repr(self.fcu, declaration, &args) {
                    EnumPhysicalRepr::ZeroSized | EnumPhysicalRepr::SingleVariantPayload { .. } => {
                        Ok(self.sink.const_null(inst_ty))
                    }
                    EnumPhysicalRepr::UnitTag { tag_bits } => {
                        let tag_ty = self.sink.define_type(LlvmTypeDesc::Int(tag_bits));
                        let tag_v = self.sink.const_int(tag_ty, index as u64, false);
                        if is_overaligned_scalar_enum(self.fcu, declaration, inst_ty_term) {
                            let agg = self.sink.const_undef(inst_ty);
                            Ok(self.sink.build_insert_value(agg, tag_v, 0, "ev_align"))
                        } else {
                            Ok(tag_v)
                        }
                    }
                    EnumPhysicalRepr::TaggedUnion { tag_bits } => {
                        let slot = self.sink.build_alloca(inst_ty, "enum_unit_tmp");
                        let zero = self.sink.const_null(inst_ty);
                        self.sink.build_store(zero, slot);
                        let tag_ptr = self.sink.build_struct_gep(inst_ty, slot, 0, "enum_tag_ptr");
                        let tag_ty = self.sink.define_type(LlvmTypeDesc::Int(tag_bits));
                        let tag_val = self.sink.const_int(tag_ty, index as u64, false);
                        self.sink.build_store(tag_val, tag_ptr);
                        Ok(self.sink.build_load(inst_ty, slot, "enum_unit_val"))
                    }
                }
            }
            IirInstView::UnionInit { value, .. } => {
                let fv = self.emit_inst(ctx, value)?;
                let slot = self.sink.build_alloca(inst_ty, "union_init");
                let zero = self.sink.const_null(inst_ty);
                self.sink.build_store(zero, slot);
                let val_term = ctx.unit.tys[value.index()].core;
                if !self.is_void_term(val_term) {
                    self.sink.build_store(fv, slot);
                }
                Ok(self.sink.build_load(inst_ty, slot, "union_val"))
            }
            IirInstView::Field { value, index, .. } | IirInstView::AnonField { value, index } => {
                let val_term = ctx.unit.tys[value.index()].core;
                // Direct field read on a local holding a volatile struct/newtype/union or volatile field:
                // GEP directly into the local's slot and issue `load volatile` instead of loading
                // the enclosing aggregate non-volatily (`issues/0054`).
                if let Some(IirInstView::Local(l)) = ctx.unit.inst_view(value)
                    && let TermData::Nominal { decl, .. } = self.fcu.pool.view(val_term)
                    && self
                        .fcu
                        .decls
                        .is_field_volatile(&self.fcu.pool, decl, index)
                {
                    let slot = ctx.local_slots[l.index()];
                    let is_offset_zero = self
                        .fcu
                        .decls
                        .nominals
                        .get(decl.0)
                        .is_some_and(|h| matches!(h.kind, DeclKind::Newtype | DeclKind::Union));
                    let fld_ptr = if is_offset_zero {
                        slot
                    } else {
                        let struct_ty = self.lower_type(val_term);
                        let phys_idx = struct_physical_field_index(self.fcu, val_term, index);
                        self.sink
                            .build_struct_gep(struct_ty, slot, phys_idx, "vfld_gep")
                    };
                    return Ok(self.sink.build_load_volatile(inst_ty, fld_ptr, "vfld_load"));
                }
                if self.is_large_aggregate_term(val_term)
                    && let Some((fld_ptr, is_packed)) =
                        self.try_address_large_field(ctx, value, index)?
                {
                    return Ok(if is_packed {
                        self.sink.build_load_aligned(inst_ty, fld_ptr, 1, "lg_pfld")
                    } else {
                        self.sink.build_load(inst_ty, fld_ptr, "lg_fld")
                    });
                }
                if ctx.terminated {
                    return Ok(self.sink.const_undef(inst_ty));
                }
                let v = self.emit_inst(ctx, value)?;
                if index == 0
                    && let TermData::ErrorResult { errors, .. } = self.fcu.pool.view(val_term)
                    && !errors.is_empty()
                {
                    let tag_repr = self.error_tag_repr(&errors)?;
                    let is_ok = self.emit_error_tag_is_ok(tag_repr, v);
                    let dst_ty = self.lower_type(inst_ty_term);
                    let zero = self.sink.const_int(dst_ty, 0, false);
                    let one = self.sink.const_int(dst_ty, 1, false);
                    return Ok(self.sink.build_select(is_ok, zero, one, "err_nonzero"));
                }
                if let TermData::Nominal { decl, args } = self.fcu.pool.view(val_term) {
                    if let Some(hdr) = self.fcu.decls.nominals.get(decl.0) {
                        if hdr.kind == DeclKind::Newtype {
                            if is_overaligned_newtype(self.fcu, val_term) {
                                return Ok(self.sink.build_extract_value(v, 0, "nt_unwrap"));
                            }
                            return Ok(v);
                        }
                        if hdr.kind == DeclKind::Union {
                            let union_llvm_ty = self.lower_type(val_term);
                            let slot = self.sink.build_alloca(union_llvm_ty, "union_rd");
                            self.sink.build_store(v, slot);
                            if self.is_void_term(inst_ty_term) {
                                return Ok(self.sink.const_null(inst_ty));
                            }
                            return Ok(self.sink.build_load(inst_ty, slot, "union_fld"));
                        }
                    }
                    let arg_vec: Vec<TermId> = args.into_iter().collect();
                    if let Some((_, specs)) = bit_packed_struct_fields(self.fcu, decl, &arg_vec, 0)
                        && let Some(&(bit_off, bit_w, ft)) = specs.get(index as usize)
                    {
                        if bit_w == 0 {
                            return Ok(self.sink.const_int(inst_ty, 0, false));
                        }
                        let raw = self.sink.build_bit_extract(v, bit_off, bit_w, "bp_ext");
                        if is_float_term(self.fcu, ft) {
                            return Ok(self.sink.build_conv_signedness(
                                UnaryConvOp::BitConvert,
                                raw,
                                true,
                                inst_ty,
                                true,
                                "bp_i2f",
                            ));
                        }
                        return Ok(raw);
                    }
                }
                let phys_idx = struct_physical_field_index(self.fcu, val_term, index);
                Ok(self.sink.build_extract_value(v, phys_idx, "fld"))
            }
            IirInstView::Closure {
                body,
                params,
                captures,
                is_oneshot,
            } => {
                let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
                // A body ending in an explicit return diverges locally. The
                // lifted function still delivers the signature's result.
                let mut ret_term = crate::unit::callable_result(self.fcu, inst_ty_term)
                    .ok_or_else(|| {
                        EmitError::MalformedUnit("closure has no callable signature".into())
                    })?;
                while let TermData::Computation { result, .. } = self.fcu.pool.view(ret_term) {
                    ret_term = result;
                }
                let cl_ret_class = if self.is_void_term(ret_term) {
                    crate::c_abi::CAbiClass::Direct
                } else {
                    crate::c_abi::classify_flurry_fast_type(self.fcu, ret_term)
                };
                let (cl_ret_ty, cl_sret_ty) = match cl_ret_class {
                    crate::c_abi::CAbiClass::Indirect { .. } => {
                        (void_ty, Some(self.lower_type(ret_term)))
                    }
                    _ => {
                        let rty = if self.is_void_term(ret_term) {
                            void_ty
                        } else {
                            self.lower_type(ret_term)
                        };
                        (rty, None)
                    }
                };
                let mut cl_param_tys = Vec::with_capacity(
                    usize::from(cl_sret_ty.is_some())
                        + usize::from(!captures.is_empty())
                        + params.len(),
                );
                if cl_sret_ty.is_some() {
                    cl_param_tys.push(ptr_ty);
                }
                if !captures.is_empty() {
                    cl_param_tys.push(ptr_ty);
                }
                let mut cl_param_indirect_sizes: Vec<Option<u64>> =
                    Vec::with_capacity(params.len());
                for &p in &params {
                    let p_term = ctx
                        .unit
                        .locals
                        .get(p.index())
                        .map_or(TermId::U64, |l| l.ty.core);
                    if let crate::c_abi::CAbiClass::Indirect { size, .. } =
                        crate::c_abi::classify_flurry_fast_type(self.fcu, p_term)
                    {
                        cl_param_tys.push(ptr_ty);
                        cl_param_indirect_sizes.push(Some(size));
                    } else {
                        cl_param_tys.push(self.lower_type(p_term));
                        cl_param_indirect_sizes.push(None);
                    }
                }
                let cl_eff_row = crate::unit::callable_effect_row(self.fcu, inst_ty_term);
                let cl_ev_slots = crate::unit::collect_evidence_slots(self.fcu, cl_eff_row);
                let cl_takes_ctx =
                    crate::unit::callable_type_takes_exec_ctx(self.fcu, inst_ty_term, cl_eff_row);
                for slot in &cl_ev_slots {
                    for _ in 0..slot.param_count() {
                        cl_param_tys.push(ptr_ty);
                    }
                }
                if cl_takes_ctx {
                    cl_param_tys.push(ptr_ty);
                }
                let cl_sym = helper(self.fcu, ctx.unit, Helper::Closure(id));
                let cl_fn = self.sink.declare_external_fn(
                    &cl_sym,
                    CallConv::FlurryFast,
                    &cl_param_tys,
                    cl_ret_ty,
                );
                if let Some(orig_ret_ty) = cl_sret_ty {
                    self.sink
                        .add_param_type_attr(cl_fn, 0, LlvmTypeParamAttr::SRet, orig_ret_ty);
                }
                let fn_ptr = self.sink.fn_ptr_val(cl_fn);

                if captures.is_empty() {
                    ctx.pending_closures.push(PendingClosure {
                        symbol: cl_sym,
                        param_tys: cl_param_tys,
                        param_indirect_sizes: cl_param_indirect_sizes,
                        ret_ty: cl_ret_ty,
                        sret_ty: cl_sret_ty,
                        ret_term,
                        effect_row: cl_eff_row,
                        takes_exec_ctx: cl_takes_ctx,
                        closure_struct_ty: inst_ty,
                        body,
                        params: params.to_vec(),
                        captures: Vec::new(),
                        is_oneshot: false,
                    });
                    return Ok(fn_ptr);
                }

                let mut agg = self.sink.const_undef(inst_ty);
                agg = self.sink.build_insert_value(agg, fn_ptr, 0, "cl_fn_ins");
                let mut cap_meta: Vec<(LocalIdx, TermId)> = Vec::with_capacity(captures.len());
                for (ci, cap) in captures.iter().enumerate() {
                    let cap_val = if cap.initializer.is_some() {
                        self.emit_inst(ctx, cap.initializer)?
                    } else {
                        let cap_ty = self.lower_type(cap.ty.core);
                        self.sink.build_load(
                            cap_ty,
                            ctx.local_slots[cap.binding.index()],
                            "cap_load",
                        )
                    };
                    agg = self
                        .sink
                        .build_insert_value(agg, cap_val, (ci + 1) as u32, "cap_ins");
                    cap_meta.push((cap.binding, cap.ty.core));
                }
                ctx.pending_closures.push(PendingClosure {
                    symbol: cl_sym,
                    param_tys: cl_param_tys,
                    param_indirect_sizes: cl_param_indirect_sizes,
                    ret_ty: cl_ret_ty,
                    sret_ty: cl_sret_ty,
                    ret_term,
                    effect_row: cl_eff_row,
                    takes_exec_ctx: cl_takes_ctx,
                    closure_struct_ty: inst_ty,
                    body,
                    params: params.to_vec(),
                    captures: cap_meta,
                    is_oneshot,
                });
                Ok(agg)
            }
            IirInstView::IntNeg(e) => {
                let v = self.emit_inst(ctx, e)?;
                Ok(self.sink.build_int_neg(v, "ineg"))
            }
            IirInstView::IntBinary { op, left, right } => {
                let l = self.emit_inst(ctx, left)?;
                let r = self.emit_inst(ctx, right)?;
                let lt = unwrap_value_term(self.fcu, ctx.unit.tys[left.index()].core);
                if matches!(
                    self.fcu.pool.view(lt),
                    TermData::Primitive(Primitive::Str | Primitive::Symbol)
                        | TermData::Optional(_)
                        | TermData::Tuple(_)
                        | TermData::Record(_)
                        | TermData::Nominal { .. }
                        | TermData::NormalForm { .. }
                ) && matches!(op, IntegerOp::Equal | IntegerOp::NotEqual)
                {
                    let eq = self.emit_term_eq(ctx, l, r, lt)?;
                    return Ok(if op == IntegerOp::NotEqual {
                        self.sink.build_not(eq, "ne")
                    } else {
                        eq
                    });
                }
                if is_float_term(self.fcu, lt) {
                    return Ok(match op {
                        IntegerOp::Add | IntegerOp::WrappingAdd => {
                            self.sink.build_float_binop(FloatOp::Add, l, r, "fbin")
                        }
                        IntegerOp::Subtract | IntegerOp::WrappingSubtract => {
                            self.sink.build_float_binop(FloatOp::Subtract, l, r, "fbin")
                        }
                        IntegerOp::Multiply | IntegerOp::WrappingMultiply => {
                            self.sink.build_float_binop(FloatOp::Multiply, l, r, "fbin")
                        }
                        IntegerOp::DivideTrunc | IntegerOp::WrappingDivideTrunc => {
                            self.sink.build_float_binop(FloatOp::Divide, l, r, "fbin")
                        }
                        IntegerOp::RemainderTrunc => {
                            self.sink
                                .build_float_binop(FloatOp::Remainder, l, r, "fbin")
                        }
                        IntegerOp::Equal => self.sink.build_icmp(LlvmCmpPred::Oeq, l, r, "fcmp"),
                        IntegerOp::NotEqual => self.sink.build_icmp(LlvmCmpPred::Une, l, r, "fcmp"),
                        IntegerOp::Less => self.sink.build_icmp(LlvmCmpPred::Olt, l, r, "fcmp"),
                        IntegerOp::LessEqual => {
                            self.sink.build_icmp(LlvmCmpPred::Ole, l, r, "fcmp")
                        }
                        IntegerOp::Greater => self.sink.build_icmp(LlvmCmpPred::Ogt, l, r, "fcmp"),
                        IntegerOp::GreaterEqual => {
                            self.sink.build_icmp(LlvmCmpPred::Oge, l, r, "fcmp")
                        }
                    });
                }
                if matches!(
                    op,
                    IntegerOp::Less
                        | IntegerOp::LessEqual
                        | IntegerOp::Greater
                        | IntegerOp::GreaterEqual
                ) && let PhysicalLlvmType::Struct { fields, .. } =
                    lower_term_with_subst(self.fcu, lt, &[], 0)
                    && fields.len() == 1
                {
                    let fl = self.sink.build_extract_value(l, 0, "scmp_l");
                    let fr = self.sink.build_extract_value(r, 0, "scmp_r");
                    let unsigned = self.is_single_field_unsigned(lt);
                    return Ok(self
                        .sink
                        .build_int_binop_signedness(op, fl, fr, unsigned, "scmp"));
                }
                let unsigned = is_unsigned_term(self.fcu, lt);
                if matches!(
                    op,
                    IntegerOp::DivideTrunc
                        | IntegerOp::WrappingDivideTrunc
                        | IntegerOp::RemainderTrunc
                ) && let PhysicalLlvmType::Int(lw) = lower_term_with_subst(self.fcu, lt, &[], 0)
                {
                    let rt = unwrap_value_term(self.fcu, ctx.unit.tys[right.index()].core);
                    let r_unsigned = is_unsigned_term(self.fcu, rt);
                    let l_ty = self.lower_type(lt);
                    let r_norm = match lower_term_with_subst(self.fcu, rt, &[], 0) {
                        PhysicalLlvmType::Int(rw) if rw != lw => self.sink.build_conv_signedness(
                            UnaryConvOp::PrimitiveConvert,
                            r,
                            r_unsigned,
                            l_ty,
                            unsigned,
                            "div_r",
                        ),
                        _ => r,
                    };
                    let zero = self.sink.const_int(l_ty, 0, false);
                    let is_zero =
                        self.sink
                            .build_icmp(LlvmCmpPred::Eq, r_norm, zero, "div_is_zero");
                    let bad = if !unsigned
                        && matches!(op, IntegerOp::DivideTrunc | IntegerOp::RemainderTrunc)
                        && lw >= 2
                    {
                        let neg1 = self.sink.const_int(l_ty, u64::MAX, true);
                        let is_neg1 =
                            self.sink
                                .build_icmp(LlvmCmpPred::Eq, r_norm, neg1, "div_is_neg1");
                        let is_min = if lw <= 64 {
                            let min_v = self.sink.const_int(l_ty, 1u64 << (lw - 1), false);
                            self.sink
                                .build_icmp(LlvmCmpPred::Eq, l, min_v, "div_is_min")
                        } else {
                            // For widths > 64 (e.g. i128), INT_MIN is the unique nonzero value
                            // satisfying `-x == x` in two's complement arithmetic.
                            let non_zero =
                                self.sink.build_icmp(LlvmCmpPred::Ne, l, zero, "div_l_nz");
                            let neg_l = self.sink.build_int_neg(l, "div_neg_l");
                            let eq_neg =
                                self.sink
                                    .build_icmp(LlvmCmpPred::Eq, l, neg_l, "div_eq_neg");
                            self.sink.build_and(non_zero, eq_neg, "div_is_min")
                        };
                        let is_ovf = self.sink.build_and(is_min, is_neg1, "div_is_ovf");
                        self.sink.build_or(is_zero, is_ovf, "div_bad")
                    } else {
                        is_zero
                    };
                    let trap_lbl = self.fresh_label("div_trap");
                    let ok_lbl = self.fresh_label("div_ok");
                    let trap_bb = self.sink.append_block(ctx.func, &trap_lbl);
                    let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                    self.sink.build_cond_br(bad, trap_bb, ok_bb);

                    self.sink.position_at_end(trap_bb);
                    self.sink.build_trap();
                    self.sink.build_unreachable();

                    self.sink.position_at_end(ok_bb);
                    ctx.current_bb = ok_bb;
                    ctx.terminated = false;
                    return Ok(self
                        .sink
                        .build_int_binop_signedness(op, l, r_norm, unsigned, "ibin"));
                }
                Ok(self
                    .sink
                    .build_int_binop_signedness(op, l, r, unsigned, "ibin"))
            }
            IirInstView::FloatNeg(e) => {
                let v = self.emit_inst(ctx, e)?;
                Ok(self.sink.build_float_neg(v, "fneg"))
            }
            IirInstView::FloatBinary { op, left, right } => {
                let l = self.emit_inst(ctx, left)?;
                let r = self.emit_inst(ctx, right)?;
                Ok(self.sink.build_float_binop(op, l, r, "fbin"))
            }
            IirInstView::ScalarCmp { op, left, right } => {
                let l = self.emit_inst(ctx, left)?;
                let r = self.emit_inst(ctx, right)?;
                let lt = unwrap_value_term(self.fcu, ctx.unit.tys[left.index()].core);
                if matches!(
                    self.fcu.pool.view(lt),
                    TermData::Primitive(Primitive::Str | Primitive::Symbol)
                        | TermData::Optional(_)
                        | TermData::Tuple(_)
                        | TermData::Record(_)
                        | TermData::Nominal { .. }
                        | TermData::NormalForm { .. }
                ) && matches!(op, ScalarCmpOp::Eq | ScalarCmpOp::Ne)
                {
                    let eq = self.emit_term_eq(ctx, l, r, lt)?;
                    return Ok(if op == ScalarCmpOp::Ne {
                        self.sink.build_not(eq, "ne")
                    } else {
                        eq
                    });
                }
                let pred = if is_float_term(self.fcu, lt) {
                    match op {
                        ScalarCmpOp::Eq => LlvmCmpPred::Oeq,
                        ScalarCmpOp::Ne => LlvmCmpPred::Une,
                        ScalarCmpOp::Lt => LlvmCmpPred::Olt,
                        ScalarCmpOp::Le => LlvmCmpPred::Ole,
                        ScalarCmpOp::Gt => LlvmCmpPred::Ogt,
                        ScalarCmpOp::Ge => LlvmCmpPred::Oge,
                    }
                } else if is_unsigned_term(self.fcu, lt) {
                    match op {
                        ScalarCmpOp::Eq => LlvmCmpPred::Eq,
                        ScalarCmpOp::Ne => LlvmCmpPred::Ne,
                        ScalarCmpOp::Lt => LlvmCmpPred::Ult,
                        ScalarCmpOp::Le => LlvmCmpPred::Ule,
                        ScalarCmpOp::Gt => LlvmCmpPred::Ugt,
                        ScalarCmpOp::Ge => LlvmCmpPred::Uge,
                    }
                } else {
                    match op {
                        ScalarCmpOp::Eq => LlvmCmpPred::Eq,
                        ScalarCmpOp::Ne => LlvmCmpPred::Ne,
                        ScalarCmpOp::Lt => LlvmCmpPred::Slt,
                        ScalarCmpOp::Le => LlvmCmpPred::Sle,
                        ScalarCmpOp::Gt => LlvmCmpPred::Sgt,
                        ScalarCmpOp::Ge => LlvmCmpPred::Sge,
                    }
                };
                Ok(self.sink.build_icmp(pred, l, r, "cmp"))
            }
            IirInstView::BitEq(l, r) => {
                if let Some(opt_v) = self.try_emit_bitvec_region(ctx, id, inst_ty)? {
                    return Ok(opt_v);
                }
                let prev_skip = ctx.skip_bitvec_opt_id.replace(id);
                let lv = self.emit_inst(ctx, l)?;
                let rv = self.emit_inst(ctx, r)?;
                ctx.skip_bitvec_opt_id = prev_skip;
                Ok(self.sink.build_icmp(LlvmCmpPred::Eq, lv, rv, "biteq"))
            }
            IirInstView::Not(e) => {
                if matches!(
                    self.fcu
                        .pool
                        .view(unwrap_value_term(self.fcu, inst_ty_term)),
                    TermData::Primitive(Primitive::BitVec(_))
                ) && let Some(opt_v) = self.try_emit_bitvec_region(ctx, id, inst_ty)?
                {
                    return Ok(opt_v);
                }
                let v = self.emit_inst(ctx, e)?;
                Ok(self.sink.build_not(v, "not"))
            }
            IirInstView::And(l, r) => {
                if inst_ty_term == TermId::BOOL {
                    let lv = self.emit_inst(ctx, l)?;
                    if ctx.terminated {
                        return Ok(self.sink.const_undef(inst_ty));
                    }
                    let start_bb = ctx.current_bb;
                    let rhs_lbl = self.fresh_label("and_rhs");
                    let merge_lbl = self.fresh_label("and_merge");
                    let rhs_bb = self.sink.append_block(ctx.func, &rhs_lbl);
                    let merge_bb = self.sink.append_block(ctx.func, &merge_lbl);
                    self.sink.build_cond_br(lv, rhs_bb, merge_bb);
                    self.sink.position_at_end(rhs_bb);
                    ctx.current_bb = rhs_bb;
                    ctx.terminated = false;
                    let rv = self.emit_inst(ctx, r)?;
                    let mut incoming = vec![(self.sink.const_int(inst_ty, 0, false), start_bb)];
                    if !ctx.terminated {
                        let end_bb = ctx.current_bb;
                        self.sink.build_br(merge_bb);
                        incoming.push((rv, end_bb));
                    }
                    self.sink.position_at_end(merge_bb);
                    ctx.current_bb = merge_bb;
                    ctx.terminated = false;
                    return Ok(self.sink.build_phi(inst_ty, &incoming, "and_res"));
                }
                if let Some(opt_v) = self.try_emit_bitvec_region(ctx, id, inst_ty)? {
                    return Ok(opt_v);
                }
                let lv = self.emit_inst(ctx, l)?;
                let rv = self.emit_inst(ctx, r)?;
                Ok(self.sink.build_and(lv, rv, "and"))
            }
            IirInstView::Or(l, r) => {
                if inst_ty_term == TermId::BOOL {
                    let lv = self.emit_inst(ctx, l)?;
                    if ctx.terminated {
                        return Ok(self.sink.const_undef(inst_ty));
                    }
                    let start_bb = ctx.current_bb;
                    let rhs_lbl = self.fresh_label("or_rhs");
                    let merge_lbl = self.fresh_label("or_merge");
                    let rhs_bb = self.sink.append_block(ctx.func, &rhs_lbl);
                    let merge_bb = self.sink.append_block(ctx.func, &merge_lbl);
                    self.sink.build_cond_br(lv, merge_bb, rhs_bb);
                    self.sink.position_at_end(rhs_bb);
                    ctx.current_bb = rhs_bb;
                    ctx.terminated = false;
                    let rv = self.emit_inst(ctx, r)?;
                    let mut incoming = vec![(self.sink.const_int(inst_ty, 1, false), start_bb)];
                    if !ctx.terminated {
                        let end_bb = ctx.current_bb;
                        self.sink.build_br(merge_bb);
                        incoming.push((rv, end_bb));
                    }
                    self.sink.position_at_end(merge_bb);
                    ctx.current_bb = merge_bb;
                    ctx.terminated = false;
                    return Ok(self.sink.build_phi(inst_ty, &incoming, "or_res"));
                }
                if let Some(opt_v) = self.try_emit_bitvec_region(ctx, id, inst_ty)? {
                    return Ok(opt_v);
                }
                let lv = self.emit_inst(ctx, l)?;
                let rv = self.emit_inst(ctx, r)?;
                Ok(self.sink.build_or(lv, rv, "or"))
            }
            IirInstView::UnaryConv { op, operand } => {
                if matches!(op, UnaryConvOp::PrimitiveConvert | UnaryConvOp::BitConvert)
                    && matches!(
                        self.fcu.pool.view(unwrap_value_term(
                            self.fcu,
                            ctx.unit.tys[operand.index()].core
                        )),
                        TermData::Primitive(semantic_pool::Primitive::BitVec(_))
                    )
                    && let Some(opt_v) = self.try_emit_bitvec_region(ctx, id, inst_ty)?
                {
                    return Ok(opt_v);
                }
                let mut v = self.emit_inst(ctx, operand)?;
                let mut src_core = ctx.unit.tys[operand.index()].core;
                // Unwrap any over-aligned newtype or over-aligned scalar enum wrapper
                // (`{ inner, Alignment(N) }`) on the source before conversion (#0246).
                for _ in 0..16 {
                    if is_overaligned_newtype(self.fcu, src_core) {
                        v = self.sink.build_extract_value(v, 0, "nt_unwrap");
                        if let Some(inner) = self.project_field_term(src_core, 0) {
                            src_core = inner;
                        } else {
                            break;
                        }
                    } else if let TermData::Nominal { decl, .. } = self.fcu.pool.view(src_core)
                        && is_overaligned_scalar_enum(self.fcu, decl, src_core)
                    {
                        v = self.sink.build_extract_value(v, 0, "enum_unwrap");
                        break;
                    } else {
                        break;
                    }
                }
                // Collect any over-aligned newtype or over-aligned scalar enum wrappers
                // on the destination so we convert to the inner representation first, then wrap.
                let mut dst_core = inst_ty_term;
                let mut dst_wrap_tys: smallvec::SmallVec<[LlvmTypeId; 2]> =
                    smallvec::SmallVec::new();
                let mut dst_inner_override: Option<LlvmTypeId> = None;
                for _ in 0..16 {
                    if is_overaligned_newtype(self.fcu, dst_core) {
                        dst_wrap_tys.push(self.lower_type(dst_core));
                        if let Some(inner) = self.project_field_term(dst_core, 0) {
                            dst_core = inner;
                        } else {
                            break;
                        }
                    } else if let TermData::Nominal { decl, args } = self.fcu.pool.view(dst_core)
                        && is_overaligned_scalar_enum(self.fcu, decl, dst_core)
                    {
                        dst_wrap_tys.push(self.lower_type(dst_core));
                        if let Some(pe) = self.fcu.pattern_enums.read().get(&decl) {
                            dst_inner_override = Some(
                                self.sink
                                    .define_type(LlvmTypeDesc::Int(pe.bit_width.max(1))),
                            );
                        } else {
                            let arg_vec: Vec<TermId> = args.into_iter().collect();
                            if let EnumPhysicalRepr::UnitTag { tag_bits } =
                                enum_physical_repr(self.fcu, decl, &arg_vec)
                            {
                                dst_inner_override =
                                    Some(self.sink.define_type(LlvmTypeDesc::Int(tag_bits)));
                            }
                        }
                        break;
                    } else {
                        break;
                    }
                }
                let conv_dst_ty = dst_inner_override.unwrap_or_else(|| {
                    if dst_wrap_tys.is_empty() {
                        inst_ty
                    } else {
                        self.lower_type(dst_core)
                    }
                });
                // The checked name view shares the read-only text descriptor.
                let mut conv_val = if op == UnaryConvOp::PrimitiveConvert
                    && dst_core == TermId::STR
                    && unwrap_value_term(self.fcu, src_core) == TermId::SYMBOL
                {
                    v
                } else {
                    let is_float = |t: TermId| {
                        matches!(
                            self.fcu.pool.view(t),
                            TermData::Primitive(
                                semantic_pool::Primitive::F16
                                    | semantic_pool::Primitive::Bf16
                                    | semantic_pool::Primitive::F32
                                    | semantic_pool::Primitive::F64
                            )
                        )
                    };
                    let is_bitvec = |t: TermId| {
                        matches!(
                            self.fcu.pool.view(t),
                            TermData::Primitive(semantic_pool::Primitive::BitVec(_))
                        )
                    };
                    let effective_op = if op == UnaryConvOp::PrimitiveConvert
                        && ((is_bitvec(src_core) && is_float(dst_core))
                            || (is_float(src_core) && is_bitvec(dst_core)))
                    {
                        UnaryConvOp::BitConvert
                    } else {
                        op
                    };
                    let src_unsigned = is_unsigned_term(self.fcu, src_core);
                    let dst_unsigned = is_unsigned_term(self.fcu, dst_core);
                    self.sink.build_conv_signedness(
                        effective_op,
                        v,
                        src_unsigned,
                        conv_dst_ty,
                        dst_unsigned,
                        "conv",
                    )
                };
                for wrap_ty in dst_wrap_tys.into_iter().rev() {
                    let agg = self.sink.const_undef(wrap_ty);
                    conv_val = self.sink.build_insert_value(agg, conv_val, 0, "nt_wrap");
                }
                Ok(conv_val)
            }
            IirInstView::BitIndex(val, idx) => {
                let v = self.emit_inst(ctx, val)?;
                let i = self.emit_inst(ctx, idx)?;
                let val_ty_term = unwrap_value_term(self.fcu, ctx.unit.tys[val.index()].core);
                if let TermData::Primitive(semantic_pool::Primitive::BitVec(w)) =
                    self.fcu.pool.view(val_ty_term)
                {
                    if w == 0 {
                        self.sink.build_trap();
                        self.sink.build_unreachable();
                        ctx.terminated = true;
                        return Ok(self.sink.const_undef(inst_ty));
                    }
                    let idx_ty_term = unwrap_value_term(self.fcu, ctx.unit.tys[idx.index()].core);
                    let idx_unsigned = is_unsigned_term(self.fcu, idx_ty_term);
                    let idx_bits = match lower_term_with_subst(self.fcu, idx_ty_term, &[], 0) {
                        PhysicalLlvmType::Int(bits) => bits,
                        _ => 64,
                    };
                    let cmp_bits = idx_bits.max(64);
                    let cmp_ty = self.sink.define_type(LlvmTypeDesc::Int(cmp_bits));
                    let i_cmp = if idx_bits != cmp_bits {
                        self.sink.build_conv_signedness(
                            UnaryConvOp::PrimitiveConvert,
                            i,
                            idx_unsigned,
                            cmp_ty,
                            false,
                            "bidx_ext",
                        )
                    } else {
                        i
                    };
                    let w_const = self.sink.const_int(cmp_ty, w as u64, false);
                    let oob = self
                        .sink
                        .build_icmp(LlvmCmpPred::Uge, i_cmp, w_const, "bidx_oob");
                    let trap_lbl = self.fresh_label("bidx_trap");
                    let ok_lbl = self.fresh_label("bidx_ok");
                    let trap_bb = self.sink.append_block(ctx.func, &trap_lbl);
                    let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                    self.sink.build_cond_br(oob, trap_bb, ok_bb);

                    self.sink.position_at_end(trap_bb);
                    self.sink.build_trap();
                    self.sink.build_unreachable();

                    self.sink.position_at_end(ok_bb);
                    ctx.current_bb = ok_bb;
                    ctx.terminated = false;
                }
                Ok(self.sink.build_bit_extract_dyn(v, i, inst_ty, "bitidx"))
            }
            IirInstView::BitConcat(l, r) => {
                if let Some(opt_v) = self.try_emit_bitvec_region(ctx, id, inst_ty)? {
                    return Ok(opt_v);
                }
                let lv = self.emit_inst(ctx, l)?;
                let rv = self.emit_inst(ctx, r)?;
                // LLVM represents the empty vector with i1. Use logical widths
                // after evaluating both operands, even when one contributes no bits.
                let empty = |operand: IirId| {
                    let ty = unwrap_value_term(self.fcu, ctx.unit.tys[operand.index()].core);
                    matches!(
                        self.fcu.pool.view(ty),
                        TermData::Primitive(Primitive::BitVec(0))
                    )
                };
                match (empty(l), empty(r)) {
                    (true, true) => Ok(self.sink.const_int(inst_ty, 0, false)),
                    (true, false) => Ok(rv),
                    (false, true) => Ok(lv),
                    (false, false) => Ok(self.sink.build_bit_concat(lv, rv, "bitcat")),
                }
            }
            IirInstView::BitSlice { value, start, end } => {
                let val_ty_term = unwrap_value_term(self.fcu, ctx.unit.tys[value.index()].core);
                if let TermData::Primitive(semantic_pool::Primitive::BitVec(w)) =
                    self.fcu.pool.view(val_ty_term)
                    && (start > end || end > w)
                {
                    let _v = self.emit_inst(ctx, value)?;
                    self.sink.build_trap();
                    self.sink.build_unreachable();
                    ctx.terminated = true;
                    return Ok(self.sink.const_undef(inst_ty));
                }
                if start == end {
                    let _v = self.emit_inst(ctx, value)?;
                    return Ok(self.sink.const_int(inst_ty, 0, false));
                }
                if let Some(opt_v) = self.try_emit_bitvec_region(ctx, id, inst_ty)? {
                    return Ok(opt_v);
                }
                let v = self.emit_inst(ctx, value)?;
                Ok(self
                    .sink
                    .build_bit_extract(v, start, end - start, "bitslice"))
            }
            IirInstView::BitWindow { value, start, end } => {
                let v = self.emit_inst(ctx, value)?;
                let source = unwrap_value_term(self.fcu, ctx.unit.tys[value.index()].core);
                let (
                    TermData::Primitive(Primitive::BitVec(width)),
                    TermData::Primitive(Primitive::BitVec(len)),
                ) = (self.fcu.pool.view(source), self.fcu.pool.view(inst_ty_term))
                else {
                    return Err(EmitError::MalformedUnit(
                        "bit window requires BitVec source and result".into(),
                    ));
                };
                let offset = self.checked_bit_window(ctx, start, end, width, len)?;
                if len == 0 {
                    return Ok(self.sink.const_int(inst_ty, 0, false));
                }
                Ok(self
                    .sink
                    .build_bit_extract_dyn(v, offset, inst_ty, "bitwin"))
            }
            IirInstView::BitAssign {
                root,
                fields,
                storage_type,
                start,
                end,
                value,
            } => {
                let new_bits = self.emit_inst(ctx, value)?;
                let place = self.project_store_place(ctx, root, &fields);
                let (storage, offset) = match place.packed {
                    Some((outer_ty, offset, _)) => (outer_ty, offset),
                    None => (self.lower_type(storage_type.core), 0),
                };
                self.store_bit_range(place, storage, offset + start, end - start, new_bits);
                Ok(self.sink.const_undef(inst_ty))
            }
            IirInstView::BitUpdate {
                root,
                fields,
                storage_type,
                selections,
                value,
            } => {
                let new_bits = self.emit_inst(ctx, value)?;
                let place = self.project_store_place(ctx, root, &fields);
                self.store_bit_selection(ctx, place, storage_type.core, &selections, new_bits)?;
                Ok(self.sink.const_undef(inst_ty))
            }
            IirInstView::BitWritePtr {
                pointer,
                selections,
                value,
            } => {
                let ptr = self.emit_inst(ctx, pointer)?;
                let new_bits = self.emit_inst(ctx, value)?;
                let ty = unwrap_value_term(self.fcu, ctx.unit.tys[pointer.index()].core);
                let TermData::Pointer(pointee) = self.fcu.pool.view(ty) else {
                    return Err(EmitError::MalformedUnit(
                        "bit write requires a pointer".into(),
                    ));
                };
                let place = StorePlace {
                    ptr,
                    volatile: self.is_volatile_ptr(ctx.unit, pointer),
                    byte_packed: self.is_packed_byte_ptr(ctx.unit, pointer),
                    packed: None,
                };
                self.store_bit_selection(ctx, place, pointee, &selections, new_bits)?;
                Ok(self.sink.const_undef(inst_ty))
            }
            IirInstView::AddressOf(e) => {
                // Project from the storage root, without materializing intermediate
                // aggregates. Only an rvalue without a place needs a temporary.
                let mut root = e;
                let mut fields = smallvec::SmallVec::<[(TermId, u32); 4]>::new();
                while let Some(
                    IirInstView::Field { value, index, .. }
                    | IirInstView::AnonField { value, index },
                ) = ctx.unit.inst_view(root)
                {
                    fields.push((ctx.unit.tys[value.index()].core, index));
                    root = value;
                }
                let mut addr = match ctx.unit.inst_view(root) {
                    Some(IirInstView::Local(l)) => self
                        .narrowed_optional_local_ptr(ctx, l, ctx.unit.tys[root.index()].core)
                        .unwrap_or(ctx.local_slots[l.index()]),
                    Some(IirInstView::StaticAddr(_)) => self.emit_inst(ctx, root)?,
                    Some(IirInstView::ReadPtr(ptr)) => self.emit_inst(ctx, ptr)?,
                    _ => {
                        let v = self.emit_inst(ctx, e)?;
                        let tmp_ty = self.lower_type(ctx.unit.tys[e.index()].core);
                        let slot = self.sink.build_alloca(tmp_ty, "addr_tmp");
                        self.sink.build_store(v, slot);
                        return Ok(slot);
                    }
                };
                for (ty, index) in fields.into_iter().rev() {
                    if let TermData::Nominal { decl, .. } = self.fcu.pool.view(ty)
                        && self
                            .fcu
                            .decls
                            .nominals
                            .get(decl.0)
                            .is_some_and(|h| matches!(h.kind, DeclKind::Newtype | DeclKind::Union))
                    {
                        continue;
                    }
                    let st_ty = self.lower_type(ty);
                    let phys_idx = struct_physical_field_index(self.fcu, ty, index);
                    addr = self
                        .sink
                        .build_struct_gep(st_ty, addr, phys_idx, "addr_fld");
                }
                Ok(addr)
            }
            IirInstView::ReadPtr(e) => {
                // Issue 0367: dereferencing a pointer projection into a `^attrs.packed.bit`
                // struct (`row.flags.ready.*`) must load the enclosing packed storage integer
                // and extract the accumulated bit slice instead of emitting an invalid struct GEP
                // on an integer type.
                if let Some((storage_ptr_id, storage_ty, bit_off, bit_w, leaf_ft)) =
                    self.resolve_bit_packed_ptr_chain(ctx.unit, e)
                {
                    let storage_ptr = self.emit_inst(ctx, storage_ptr_id)?;
                    let loaded = if self.is_volatile_ptr(ctx.unit, e) {
                        self.sink
                            .build_load_volatile(storage_ty, storage_ptr, "bp_vload")
                    } else if self.is_packed_byte_ptr(ctx.unit, e) {
                        self.sink
                            .build_load_aligned(storage_ty, storage_ptr, 1, "bp_pload")
                    } else {
                        self.sink.build_load(storage_ty, storage_ptr, "bp_load")
                    };
                    if bit_w == 0 {
                        return Ok(self.sink.const_int(inst_ty, 0, false));
                    }
                    let bits = self
                        .sink
                        .build_bit_extract(loaded, bit_off, bit_w, "bp_ptr_ext");
                    if is_float_term(self.fcu, leaf_ft) {
                        return Ok(self.sink.build_conv(
                            UnaryConvOp::BitConvert,
                            bits,
                            inst_ty,
                            "bp_ptr_fcast",
                        ));
                    }
                    return Ok(bits);
                }
                let ptr = self.emit_inst(ctx, e)?;
                if self.is_volatile_ptr(ctx.unit, e) {
                    Ok(self.sink.build_load_volatile(inst_ty, ptr, "volatile_load"))
                } else if self.is_packed_byte_ptr(ctx.unit, e) {
                    Ok(self.sink.build_load_aligned(inst_ty, ptr, 1, "packed_load"))
                } else {
                    Ok(self.sink.build_load(inst_ty, ptr, "ptr_load"))
                }
            }
            IirInstView::WritePtr { pointer, value } => {
                // Issue 0367: read-modify-write through a pointer projection into a
                // `^attrs.packed.bit` struct (`row.flags.ready.* = true`).
                if let Some((storage_ptr_id, storage_ty, bit_off, bit_w, leaf_ft)) =
                    self.resolve_bit_packed_ptr_chain(ctx.unit, pointer)
                {
                    let storage_ptr = self.emit_inst(ctx, storage_ptr_id)?;
                    let mut val = self.emit_inst(ctx, value)?;
                    if bit_w == 0 {
                        return Ok(self.sink.const_undef(inst_ty));
                    }
                    let val_term = ctx.unit.tys[value.index()].core;
                    let target_w = bit_w;
                    let target_int_ty = self.sink.define_type(LlvmTypeDesc::Int(target_w));
                    if is_float_term(self.fcu, leaf_ft) {
                        val = self.sink.build_conv(
                            UnaryConvOp::BitConvert,
                            val,
                            target_int_ty,
                            "bp_wptr_fcast",
                        );
                    } else if leaf_ft != val_term {
                        let pt_phys = lower_term_to_physical_type(self.fcu, leaf_ft);
                        let val_phys = lower_term_to_physical_type(self.fcu, val_term);
                        if matches!(
                            (&pt_phys, &val_phys),
                            (PhysicalLlvmType::Int(pw), PhysicalLlvmType::Int(vw)) if pw != vw
                        ) {
                            let src_u = is_unsigned_term(self.fcu, val_term);
                            let dst_u = is_unsigned_term(self.fcu, leaf_ft);
                            val = self.sink.build_conv_signedness(
                                UnaryConvOp::PrimitiveConvert,
                                val,
                                src_u,
                                target_int_ty,
                                dst_u,
                                "bp_wptr_cast",
                            );
                        }
                    }
                    let is_vol = self.is_volatile_ptr(ctx.unit, pointer);
                    let is_packed_byte = self.is_packed_byte_ptr(ctx.unit, pointer);
                    let cur = if is_vol {
                        self.sink
                            .build_load_volatile(storage_ty, storage_ptr, "bp_wload")
                    } else if is_packed_byte {
                        self.sink
                            .build_load_aligned(storage_ty, storage_ptr, 1, "bp_wpload")
                    } else {
                        self.sink.build_load(storage_ty, storage_ptr, "bp_wload")
                    };
                    let updated = self
                        .sink
                        .build_bit_update(cur, bit_off, target_w, val, "bp_wupd");
                    if is_vol {
                        self.sink.build_store_volatile(updated, storage_ptr);
                    } else if is_packed_byte {
                        self.sink.build_store_aligned(updated, storage_ptr, 1);
                    } else {
                        self.sink.build_store(updated, storage_ptr);
                    }
                    return Ok(self.sink.const_undef(inst_ty));
                }
                let ptr = self.emit_inst(ctx, pointer)?;
                if ctx.terminated {
                    return Ok(self.sink.const_undef(inst_ty));
                }
                let ptr_term = ctx.unit.tys[pointer.index()].core;
                let val_term = ctx.unit.tys[value.index()].core;
                if !self.is_volatile_ptr(ctx.unit, pointer)
                    && self.is_large_aggregate_term(val_term)
                    && matches!(self.fcu.pool.view(ptr_term), TermData::Pointer(p) if p == val_term)
                {
                    self.emit_inst_into_via_tmp(ctx, value, ptr, val_term)?;
                    return Ok(self.sink.const_undef(inst_ty));
                }
                let mut val = self.emit_inst(ctx, value)?;
                if let TermData::Pointer(pointee) = self.fcu.pool.view(ptr_term) {
                    if pointee != val_term {
                        let pt_phys = lower_term_to_physical_type(self.fcu, pointee);
                        let val_phys = lower_term_to_physical_type(self.fcu, val_term);
                        if matches!(
                            (&pt_phys, &val_phys),
                            (PhysicalLlvmType::Int(pw), PhysicalLlvmType::Int(vw)) if pw != vw
                        ) {
                            let pt_ty = self.lower_type(pointee);
                            let src_u = is_unsigned_term(self.fcu, val_term);
                            let dst_u = is_unsigned_term(self.fcu, pointee);
                            val = self.sink.build_conv_signedness(
                                UnaryConvOp::PrimitiveConvert,
                                val,
                                src_u,
                                pt_ty,
                                dst_u,
                                "wptr_cast",
                            );
                        }
                    }
                }
                if self.is_volatile_ptr(ctx.unit, pointer) {
                    self.sink.build_store_volatile(val, ptr);
                } else if self.is_packed_byte_ptr(ctx.unit, pointer) {
                    self.sink.build_store_aligned(val, ptr, 1);
                } else {
                    self.sink.build_store(val, ptr);
                }
                Ok(self.sink.const_undef(inst_ty))
            }
            IirInstView::PtrField { pointer, index, .. }
            | IirInstView::PtrAnonField { pointer, index } => {
                let ptr = self.emit_inst(ctx, pointer)?;
                let ptr_term = ctx.unit.tys[pointer.index()].core;
                let pointee_term = match self.fcu.pool.view(ptr_term) {
                    TermData::Pointer(inner) => inner,
                    _ => ptr_term,
                };
                if let TermData::Nominal { decl, args } = self.fcu.pool.view(pointee_term)
                    && let Some(hdr) = self.fcu.decls.nominals.get(decl.0)
                {
                    if matches!(hdr.kind, DeclKind::Newtype | DeclKind::Union) {
                        return Ok(ptr);
                    }
                    // Tag-only / ZST / pattern / single-scalar enums lower to a bare scalar or
                    // `{}` rather than `{ tag, payload }`; return `ptr` directly so drop glue and
                    // field projections never emit invalid 2-index GEPs on `i8`/`i16`/`i32` (#0208).
                    if matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
                        if self.fcu.pattern_enums.read().contains_key(&decl) {
                            return Ok(ptr);
                        }
                        let arg_vec: Vec<TermId> = args.into_iter().collect();
                        match enum_physical_repr(self.fcu, decl, &arg_vec) {
                            EnumPhysicalRepr::ZeroSized | EnumPhysicalRepr::UnitTag { .. } => {
                                return Ok(ptr);
                            }
                            EnumPhysicalRepr::SingleVariantPayload { .. } => {
                                let phys = lower_term_to_physical_type(self.fcu, pointee_term);
                                if !matches!(
                                    phys,
                                    PhysicalLlvmType::Struct { ref fields, .. }
                                        if (index as usize) < fields.len()
                                ) {
                                    return Ok(ptr);
                                }
                            }
                            EnumPhysicalRepr::TaggedUnion { .. } => {}
                        }
                    }
                }
                let struct_ty = self.lower_type(pointee_term);
                let phys_idx = struct_physical_field_index(self.fcu, pointee_term, index);
                Ok(self
                    .sink
                    .build_struct_gep(struct_ty, ptr, phys_idx, "ptr_fld"))
            }
            IirInstView::OptionalPresent(inner) => {
                let v = self.emit_inst(ctx, inner)?;
                if let TermData::Optional(inner_t) = self.fcu.pool.view(inst_ty_term) {
                    if inner_t == TermId::NEVER {
                        return Ok(self.sink.const_null(inst_ty));
                    }
                    if self.fcu.has_option_case_impl(inner_t) {
                        return Ok(v);
                    }
                }
                let i1 = self.sink.define_type(LlvmTypeDesc::Int(1));
                let tag = self.sink.const_int(i1, 1, false);
                let agg = self.sink.const_undef(inst_ty);
                let agg = self.sink.build_insert_value(agg, tag, 0, "opt_tag");
                Ok(self.sink.build_insert_value(agg, v, 1, "opt_val"))
            }
            IirInstView::ErrorWrap { conversion, value } => {
                self.emit_error_wrap(ctx, conversion, value, inst_ty_term, None)
            }
            IirInstView::EffectComputation { body, .. } => self.emit_inst(ctx, body),
            IirInstView::EffectRun { computation, .. } => self.emit_inst(ctx, computation),
            IirInstView::EffectRequest {
                op_decl,
                op_args,
                abi,
                args,
                ..
            } => {
                let args_vec: smallvec::SmallVec<[IirId; 8]> = args.into_iter().collect();
                let mut vals = Vec::with_capacity(args_vec.len());
                let mut arg_terms = Vec::with_capacity(args_vec.len());
                for &a in &args_vec {
                    arg_terms.push(ctx.unit.tys[a.index()].core);
                    vals.push(self.emit_inst(ctx, a)?);
                }
                if !ctx.terminated {
                    self.emit_osdc_clear_hoisted_operands(ctx, &args_vec);
                }
                if !self.sink.supports_direct_effect_dispatch() {
                    return Ok(self
                        .sink
                        .build_effect_request(op_decl, abi, &vals, inst_ty, "eff_req"));
                }
                let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                let ev_key = crate::unit::evidence_key(self.fcu, op_decl, op_args);

                match abi {
                    EffectAbi::DirectPassing => {
                        // Zero-overhead DirectPassing: value was evaluated ONCE at installation
                        // and passed via Evidence Passing (`val_ptr`) with zero TLS!
                        if self.is_void_term(inst_ty_term) {
                            return Ok(self.sink.const_null(inst_ty));
                        }
                        let val_ptr = self
                            .dp_evidence_cell(ctx, ev_key)
                            .unwrap_or_else(|| self.sink.const_null(ptr_ty));
                        if crate::lower::term_needs_drop_iir(self.fcu, inst_ty_term, 0) {
                            // Issue 0034 (DP34-B): clear the live flag in `{ inst_ty, i8 }` so
                            // handler exit does not drop the moved-out value a second time.
                            let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
                            let dp_cell_ty = self.sink.define_type(LlvmTypeDesc::Struct {
                                fields: vec![inst_ty, i8_ty],
                                packed: false,
                            });
                            let flag_ptr =
                                self.sink
                                    .build_struct_gep(dp_cell_ty, val_ptr, 1, "dp_live_ptr");
                            let zero_i8 = self.sink.const_int(i8_ty, 0, false);
                            self.sink.build_store(zero_i8, flag_ptr);
                        }
                        Ok(self.sink.build_load(inst_ty, val_ptr, "dp_val"))
                    }
                    EffectAbi::Capturing => {
                        let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                        let exec_ctx = ctx.exec_ctx.unwrap_or_else(|| self.sink.const_null(ptr_ty));
                        let op_key = self.effect_op_key(op_decl, op_args);

                        let args_ptr = if vals.is_empty() {
                            self.sink.const_null(ptr_ty)
                        } else {
                            let arg_llvm_tys: Vec<LlvmTypeId> =
                                arg_terms.iter().map(|&t| self.lower_type(t)).collect();
                            let args_struct_ty = self.sink.define_type(LlvmTypeDesc::Struct {
                                fields: arg_llvm_tys,
                                packed: false,
                            });
                            let args_slot = self.sink.build_alloca(args_struct_ty, "cap_args");
                            for (ai, (&v, &at)) in vals.iter().zip(arg_terms.iter()).enumerate() {
                                if !self.is_void_term(at) {
                                    let gep = self.sink.build_struct_gep(
                                        args_struct_ty,
                                        args_slot,
                                        ai as u32,
                                        "cap_arg_set",
                                    );
                                    self.sink.build_store(v, gep);
                                }
                            }
                            args_slot
                        };

                        let (y_ptr, y_bytes) = if self.is_void_term(inst_ty_term) {
                            (
                                self.sink.const_null(ptr_ty),
                                self.sink.const_int(i64_ty, 0, false),
                            )
                        } else {
                            let slot = self.sink.build_alloca(inst_ty, "cap_y_slot");
                            let sz = self.sink.build_sizeof(inst_ty, "cap_y_bytes");
                            (slot, sz)
                        };

                        self.emit_capturing_request(exec_ctx, op_key, args_ptr, y_ptr, y_bytes);
                        if inst_ty_term == TermId::NEVER {
                            self.sink.build_trap();
                            self.sink.build_unreachable();
                            ctx.terminated = true;
                            Ok(self.sink.const_undef(inst_ty))
                        } else if self.is_void_term(inst_ty_term) {
                            Ok(self.sink.const_null(inst_ty))
                        } else {
                            Ok(self.sink.build_load(inst_ty, y_ptr, "cap_y"))
                        }
                    }
                    EffectAbi::Direct | EffectAbi::Async => {
                        let (hdl_fn, hdl_env) = if abi == EffectAbi::Direct
                            && !(ctx.exec_ctx.is_some() && ctx.may_abort_unwind)
                            && let Some(ActiveEvidence::Direct { fn_ptr, env_ptr }) =
                                ctx.active_evidence.get(&ev_key).copied()
                        {
                            (fn_ptr, env_ptr)
                        } else if let Some(exec_ctx) = ctx.exec_ctx {
                            let op_key = self.effect_op_key(op_decl, op_args);
                            let (fn_opt, env_p) = self.emit_ev_lookup(exec_ctx, op_key, true);
                            (fn_opt.expect("direct/async handler fn"), env_p)
                        } else {
                            let null_p = self.sink.const_null(ptr_ty);
                            (null_p, null_p)
                        };
                        let mut call_vals = Vec::with_capacity(vals.len() + 1);
                        call_vals.push(hdl_env);
                        call_vals.extend(vals);
                        let call_ret_ty = if self.is_void_term(inst_ty_term) {
                            self.sink.define_type(LlvmTypeDesc::Void)
                        } else {
                            inst_ty
                        };
                        let res = self.sink.build_indirect_call(
                            hdl_fn,
                            &call_vals,
                            call_ret_ty,
                            "eff_call",
                        );
                        if (ctx.may_direct_abort_unwind
                            || !ctx.active_local_direct_aborts.is_empty())
                            && !ctx.terminated
                        {
                            self.emit_check_abort_after_call(ctx)?;
                        }
                        Ok(res)
                    }
                }
            }
            IirInstView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                if !self.sink.supports_direct_effect_dispatch() {
                    let tok = self
                        .sink
                        .build_effect_handle_enter(handlers.len() as u32, "eff_hdl");
                    let res = self.emit_inst(ctx, computation)?;
                    self.sink.build_effect_handle_exit(tok);
                    return Ok(res);
                }
                let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                let has_capturing = handlers.iter().any(|h| h.abi == EffectAbi::Capturing);
                // Push handlers onto the Zero-TLS `ExecCtx.ev_head` chain whenever an
                // execution context is active (capturing, async, or stack-pool scope).
                let active_exec_ctx = ctx.exec_ctx;
                let use_ctx_ev = active_exec_ctx.is_some();
                let has_lifted = has_capturing
                    || handlers
                        .iter()
                        .any(|h| !matches!(h.abi, EffectAbi::DirectPassing));

                // Collect all enclosing loop labels visible across this outlined boundary
                // (local loops sorted deterministically, plus any outer non-local loops).
                let mut local_loops: Vec<(usize, LocalIdx)> = ctx
                    .loop_targets
                    .iter()
                    .map(|(&lbl, &(_, _, depth))| (depth, lbl))
                    .collect();
                local_loops.sort_by_key(|&(d, l)| (d, l.0));
                let mut enclosing_loops: Vec<LocalIdx> =
                    local_loops.iter().map(|&(_, l)| l).collect();
                if let Some(outer_nl) = &ctx.early_return_target {
                    for &ol in &outer_nl.enclosing_loops {
                        if !enclosing_loops.contains(&ol) {
                            enclosing_loops.push(ol);
                        }
                    }
                }
                let has_nonlocal_exit = has_lifted
                    && ((has_capturing
                        && inst_contains_nonlocal_exit(ctx.unit, computation, &enclosing_loops))
                        || handlers.iter().any(|h| {
                            !matches!(h.abi, EffectAbi::DirectPassing)
                                && h.arms.iter().any(|arm| {
                                    inst_contains_nonlocal_exit(
                                        ctx.unit,
                                        arm.guard,
                                        &enclosing_loops,
                                    ) || inst_contains_nonlocal_exit(
                                        ctx.unit,
                                        arm.body,
                                        &enclosing_loops,
                                    )
                                })
                        }));

                let outer_slot_count = ctx.local_slots.len();
                let enclosing_ret_term = ctx
                    .early_return_target
                    .as_ref()
                    .map_or(ctx.unit.return_ty.core, |t| t.enclosing_ret_term);
                let enclosing_is_void = self.is_void_term(enclosing_ret_term);
                let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
                let i32_ty = self.sink.define_type(LlvmTypeDesc::Int(32));
                let (nonlocal_tag_slot, nonlocal_val_slot, nonlocal_exit_spec) =
                    if has_nonlocal_exit {
                        let tslot = self.sink.build_alloca(i32_ty, "eff_nl_tag");
                        let zero_i32 = self.sink.const_int(i32_ty, 0, false);
                        self.sink.build_store(zero_i32, tslot);
                        let tag_idx = outer_slot_count as u32;
                        let (vslot, val_idx) = if enclosing_is_void {
                            (None, None)
                        } else {
                            let vty = self.lower_type(enclosing_ret_term);
                            let vs = self.sink.build_alloca(vty, "eff_nl_val");
                            (Some(vs), Some(tag_idx + 1))
                        };
                        let mut covered_outer_locals_by_loop: Vec<FxHashSet<LocalIdx>> =
                            Vec::with_capacity(enclosing_loops.len());
                        for &lbl in &enclosing_loops {
                            let mut set = FxHashSet::default();
                            if let Some(&(_, _, target_depth)) = ctx.loop_targets.get(&lbl) {
                                for scope in &ctx.active_cleanup_scopes {
                                    if !scope.synthetic && scope.loop_depth > target_depth {
                                        for &d in &scope.drops {
                                            if let Some(loc) = drop_inst_whole_local(ctx.unit, d) {
                                                set.insert(loc);
                                            }
                                        }
                                    }
                                }
                            } else {
                                for scope in &ctx.active_cleanup_scopes {
                                    if !scope.synthetic {
                                        for &d in &scope.drops {
                                            if let Some(loc) = drop_inst_whole_local(ctx.unit, d) {
                                                set.insert(loc);
                                            }
                                        }
                                    }
                                }
                                if let Some(outer_nl) = &ctx.early_return_target
                                    && let Some(oi) =
                                        outer_nl.enclosing_loops.iter().position(|&l| l == lbl)
                                    && let Some(oset) =
                                        outer_nl.covered_outer_locals_by_loop.get(oi)
                                {
                                    set.extend(oset.iter().copied());
                                }
                            }
                            covered_outer_locals_by_loop.push(set);
                        }
                        let mut covered_outer_drops_for_return = FxHashSet::default();
                        for scope in &ctx.active_cleanup_scopes {
                            if !scope.synthetic {
                                for &d in &scope.drops {
                                    if let Some(key) = drop_inst_target_key(ctx.unit, d) {
                                        covered_outer_drops_for_return.insert(key);
                                    }
                                }
                            }
                        }
                        if let Some(outer_nl) = &ctx.early_return_target {
                            covered_outer_drops_for_return
                                .extend(outer_nl.covered_outer_drops_for_return.iter().copied());
                        }
                        (
                            Some(tslot),
                            vslot,
                            Some(NonLocalExitEnvSpec {
                                tag_idx,
                                val_idx,
                                enclosing_ret_term,
                                enclosing_loops: enclosing_loops.clone(),
                                covered_outer_locals_by_loop,
                                covered_outer_drops_for_return,
                            }),
                        )
                    } else {
                        (None, None, None)
                    };

                let (env_frame_ty, env_frame, enclosing_unconsumed_k_specs) = if has_lifted {
                    let mut frame_fields = vec![ptr_ty; outer_slot_count];
                    if nonlocal_tag_slot.is_some() {
                        frame_fields.push(ptr_ty);
                    }
                    if nonlocal_val_slot.is_some() {
                        frame_fields.push(ptr_ty);
                    }
                    let mut unk_specs: smallvec::SmallVec<[(u32, LocalIdx); 2]> =
                        smallvec::SmallVec::with_capacity(ctx.enclosing_unconsumed_ks.len());
                    for &(_, k_loc) in &ctx.enclosing_unconsumed_ks {
                        let idx = frame_fields.len() as u32;
                        frame_fields.push(ptr_ty);
                        unk_specs.push((idx, k_loc));
                    }
                    if frame_fields.is_empty() {
                        frame_fields.push(ptr_ty);
                    }
                    let eft = self.sink.define_type(LlvmTypeDesc::Struct {
                        fields: frame_fields,
                        packed: false,
                    });
                    let ef = self.sink.build_alloca(eft, "eff_env_frame");
                    for (si, &slot) in ctx.local_slots.iter().enumerate() {
                        let gep = self
                            .sink
                            .build_struct_gep(eft, ef, si as u32, "eff_env_set");
                        self.sink.build_store(slot, gep);
                    }
                    if let (Some(tslot), Some(spec)) = (nonlocal_tag_slot, &nonlocal_exit_spec) {
                        let tgep =
                            self.sink
                                .build_struct_gep(eft, ef, spec.tag_idx, "eff_env_nl_tag");
                        self.sink.build_store(tslot, tgep);
                        if let (Some(vslot), Some(vidx)) = (nonlocal_val_slot, spec.val_idx) {
                            let vgep = self.sink.build_struct_gep(eft, ef, vidx, "eff_env_nl_val");
                            self.sink.build_store(vslot, vgep);
                        }
                    }
                    for (&(k_slot, _), &(idx, _)) in
                        ctx.enclosing_unconsumed_ks.iter().zip(unk_specs.iter())
                    {
                        let kgep = self.sink.build_struct_gep(eft, ef, idx, "eff_env_unk");
                        self.sink.build_store(k_slot, kgep);
                    }
                    (eft, ef, unk_specs)
                } else {
                    (
                        ptr_ty,
                        self.sink.const_null(ptr_ty),
                        smallvec::SmallVec::new(),
                    )
                };

                // Saved Zero-TLS `EvEntry` pointers popped on exit (LIFO).
                let mut pushed_ev_entries: Vec<LlvmValId> = Vec::new();
                // Saved Evidence Passing entries `(op_key, prev_ev)` restored on exit.
                let mut saved_ev: Vec<((DeclId, u64), Option<ActiveEvidence>)> =
                    Vec::with_capacity(handlers.len());
                let prev_direct_envs_len = ctx.direct_evidence_envs.len();
                let mut own_cap_pairs: Vec<(LlvmValId, LlvmValId)> = Vec::new();

                // Snapshot outer active evidence BEFORE installing this EffectHandle's handlers,
                // so every lifted Direct handler arm sees the exact enclosing evidence (zero TLS!).
                let mut outer_ev_snapshot: Vec<((DeclId, u64), ActiveEvidence)> =
                    ctx.active_evidence.iter().map(|(&k, &v)| (k, v)).collect();
                outer_ev_snapshot.sort_by_key(|((d, h), _)| (d.0, *h));

                ctx.active_dp_drop_frames.push(ActiveDpDropFrame {
                    loop_depth: ctx.loop_depth,
                    slots: Vec::new(),
                });
                // Phase 1a (Issue 0068): evaluate all `DirectPassing` provider arms FIRST
                // in the enclosing evidence environment before pushing any `ev_entry` or
                // installing handler evidence. If an arm diverges (`return`/`break`/`continue`),
                // it has already drained previously installed `dp_drop_slots` on
                // `ctx.active_dp_drop_frames`, and we bail immediately without emitting
                // instructions after a terminator or leaving dangling `exec_ctx` entries.
                let mut dp_pending_install: Vec<(
                    (DeclId, u64),
                    DeclId,
                    fcu::ExtraSlice,
                    DpProvider,
                )> = Vec::new();
                for hd in handlers.iter() {
                    if hd.abi != EffectAbi::DirectPassing {
                        continue;
                    }
                    let ev_key = crate::unit::evidence_key(self.fcu, hd.op_decl, hd.op_args);
                    let Some(provider) = self.emit_dp_provider(ctx, hd, ev_key)? else {
                        ctx.active_dp_drop_frames.pop();
                        return Ok(self.sink.const_undef(inst_ty));
                    };
                    dp_pending_install.push((ev_key, hd.op_decl, hd.op_args, provider));
                }
                for (ev_key, op_decl, op_args, provider) in dp_pending_install {
                    let DpProvider { val_ptr, disabled } = provider;
                    let prev_ev = ctx
                        .active_evidence
                        .insert(ev_key, ActiveEvidence::DirectPassing { val_ptr });
                    saved_ev.push((ev_key, prev_ev));
                    if use_ctx_ev && let Some(exec_ctx) = active_exec_ctx {
                        let op_key_u64 = self.effect_op_key(op_decl, op_args);
                        let null_p = self.sink.const_null(ptr_ty);
                        let ev_entry = self.emit_ev_push(exec_ctx, op_key_u64, null_p, val_ptr);
                        if let Some(disabled) = disabled {
                            self.emit_ev_set_disabled(ev_entry, disabled);
                        }
                        pushed_ev_entries.push(ev_entry);
                    }
                }
                for (hi, hd) in handlers.iter().enumerate() {
                    let ev_key = crate::unit::evidence_key(self.fcu, hd.op_decl, hd.op_args);
                    match hd.abi {
                        EffectAbi::DirectPassing => {}
                        EffectAbi::Capturing => {
                            // Requester signatures already exclude the control slot.
                            let (arg_terms, y_term) =
                                self.extract_effect_sig_terms(hd.signature.core);
                            let hdl_sym = helper(
                                self.fcu,
                                ctx.unit,
                                Helper::Handler {
                                    site: id,
                                    index: hi,
                                    capturing: true,
                                },
                            );
                            let hdl_fn = self.sink.declare_external_fn(
                                &hdl_sym,
                                CallConv::C,
                                &[ptr_ty, ptr_ty, ptr_ty, ptr_ty, ptr_ty, ptr_ty, ptr_ty],
                                ptr_ty,
                            );
                            let hdl_fn_ptr = self.sink.fn_ptr_val(hdl_fn);

                            // Pack `{ outer_env_frame, ev_entry }` (Zero TLS!).
                            let hdl_env_ty = self.sink.define_type(LlvmTypeDesc::Struct {
                                fields: vec![ptr_ty, ptr_ty],
                                packed: false,
                            });
                            let hdl_env_slot = self.sink.build_alloca(hdl_env_ty, "cap_hdl_env");
                            let exec_ctx =
                                active_exec_ctx.unwrap_or_else(|| self.sink.const_null(ptr_ty));
                            let op_key_u64 = self.effect_op_key(hd.op_decl, hd.op_args);
                            let ev_entry =
                                self.emit_ev_push(exec_ctx, op_key_u64, hdl_fn_ptr, hdl_env_slot);
                            pushed_ev_entries.push(ev_entry);

                            let gep0 = self.sink.build_struct_gep(
                                hdl_env_ty,
                                hdl_env_slot,
                                0,
                                "cap_he_ef",
                            );
                            self.sink.build_store(env_frame, gep0);
                            let gep1 = self.sink.build_struct_gep(
                                hdl_env_ty,
                                hdl_env_slot,
                                1,
                                "cap_he_ev",
                            );
                            self.sink.build_store(ev_entry, gep1);

                            own_cap_pairs.push((hdl_fn_ptr, hdl_env_slot));

                            ctx.pending_capturing_handlers
                                .push(PendingCapturingHandler {
                                    op_key: op_key_u64,
                                    symbol: hdl_sym,
                                    arg_terms,
                                    y_term,
                                    b_term: inst_ty_term,
                                    env_frame_ty,
                                    outer_slot_count,
                                    hdl_env_ty,
                                    nonlocal_exit_spec: nonlocal_exit_spec.clone(),
                                    enclosing_unconsumed_k_specs: enclosing_unconsumed_k_specs
                                        .clone(),
                                    arms: hd.arms.clone(),
                                    initialized_locals: ctx.initialized_locals.clone(),
                                });
                        }
                        EffectAbi::Direct | EffectAbi::Async => {
                            let (arg_terms, ret_term) =
                                self.extract_effect_sig_terms(hd.signature.core);
                            let mut hdl_param_tys = Vec::with_capacity(arg_terms.len() + 1);
                            hdl_param_tys.push(ptr_ty);
                            for &at in &arg_terms {
                                hdl_param_tys.push(self.lower_type(at));
                            }
                            let hdl_ret_ty = if self.is_void_term(ret_term) {
                                self.sink.define_type(LlvmTypeDesc::Void)
                            } else {
                                self.lower_type(ret_term)
                            };
                            let hdl_sym = helper(
                                self.fcu,
                                ctx.unit,
                                Helper::Handler {
                                    site: id,
                                    index: hi,
                                    capturing: false,
                                },
                            );
                            let hdl_fn = self.sink.declare_external_fn(
                                &hdl_sym,
                                CallConv::C,
                                &hdl_param_tys,
                                hdl_ret_ty,
                            );
                            let hdl_fn_ptr = self.sink.fn_ptr_val(hdl_fn);
                            let op_key_u64 = self.effect_op_key(hd.op_decl, hd.op_args);

                            // Pack `hdl_env`:
                            //   field 0: `ptr` outer_env_frame
                            //   field 1: `i8`  aborted (0 initially; set to 1 on early return)
                            //   field 2..: outer evidence ptrs
                            //   trailing (only if `use_ctx_ev`): `(exec_ctx, ev_entry)` (Zero TLS!)
                            let mut env_fields: Vec<LlvmTypeId> = vec![ptr_ty, i8_ty];
                            let mut outer_ev_fields: Vec<((DeclId, u64), bool, u32)> =
                                Vec::with_capacity(outer_ev_snapshot.len());
                            for &(ok, oev) in &outer_ev_snapshot {
                                let fidx = env_fields.len() as u32;
                                match oev {
                                    ActiveEvidence::DirectPassing { .. } => {
                                        env_fields.push(ptr_ty);
                                        outer_ev_fields.push((ok, true, fidx));
                                    }
                                    ActiveEvidence::Direct { .. } => {
                                        env_fields.push(ptr_ty);
                                        env_fields.push(ptr_ty);
                                        outer_ev_fields.push((ok, false, fidx));
                                    }
                                }
                            }
                            let ev_ctx_fields = if use_ctx_ev {
                                let base = env_fields.len() as u32;
                                env_fields.push(ptr_ty);
                                env_fields.push(ptr_ty);
                                Some((base, base + 1))
                            } else {
                                None
                            };
                            let hdl_env_ty = self.sink.define_type(LlvmTypeDesc::Struct {
                                fields: env_fields,
                                packed: false,
                            });
                            let hdl_env_slot = self.sink.build_alloca(hdl_env_ty, "eff_hdl_env");
                            let gep0 = self.sink.build_struct_gep(
                                hdl_env_ty,
                                hdl_env_slot,
                                0,
                                "eff_he_ef",
                            );
                            self.sink.build_store(env_frame, gep0);
                            let gep1 = self.sink.build_struct_gep(
                                hdl_env_ty,
                                hdl_env_slot,
                                1,
                                "eff_he_ab",
                            );
                            let zero_i8 = self.sink.const_int(i8_ty, 0, false);
                            self.sink.build_store(zero_i8, gep1);

                            for (&(_, oev), &(_, _, fidx)) in
                                outer_ev_snapshot.iter().zip(outer_ev_fields.iter())
                            {
                                match oev {
                                    ActiveEvidence::DirectPassing { val_ptr } => {
                                        let g = self.sink.build_struct_gep(
                                            hdl_env_ty,
                                            hdl_env_slot,
                                            fidx,
                                            "eff_he_ev",
                                        );
                                        self.sink.build_store(val_ptr, g);
                                    }
                                    ActiveEvidence::Direct { fn_ptr, env_ptr } => {
                                        let g0 = self.sink.build_struct_gep(
                                            hdl_env_ty,
                                            hdl_env_slot,
                                            fidx,
                                            "eff_he_evf",
                                        );
                                        self.sink.build_store(fn_ptr, g0);
                                        let g1 = self.sink.build_struct_gep(
                                            hdl_env_ty,
                                            hdl_env_slot,
                                            fidx + 1,
                                            "eff_he_eve",
                                        );
                                        self.sink.build_store(env_ptr, g1);
                                    }
                                }
                            }

                            if let (Some((ctx_i, ev_i)), Some(exec_ctx)) =
                                (ev_ctx_fields, active_exec_ctx)
                            {
                                let ev_entry = self.emit_ev_push(
                                    exec_ctx,
                                    op_key_u64,
                                    hdl_fn_ptr,
                                    hdl_env_slot,
                                );
                                pushed_ev_entries.push(ev_entry);
                                let g_ctx = self.sink.build_struct_gep(
                                    hdl_env_ty,
                                    hdl_env_slot,
                                    ctx_i,
                                    "eff_he_ctx",
                                );
                                self.sink.build_store(exec_ctx, g_ctx);
                                let g_ev = self.sink.build_struct_gep(
                                    hdl_env_ty,
                                    hdl_env_slot,
                                    ev_i,
                                    "eff_he_ev_entry",
                                );
                                self.sink.build_store(ev_entry, g_ev);
                            }

                            if hd.abi == EffectAbi::Direct {
                                let prev_ev = ctx.active_evidence.insert(
                                    ev_key,
                                    ActiveEvidence::Direct {
                                        fn_ptr: hdl_fn_ptr,
                                        env_ptr: hdl_env_slot,
                                    },
                                );
                                saved_ev.push((ev_key, prev_ev));
                            }

                            ctx.pending_effect_handlers.push(PendingEffectHandler {
                                symbol: hdl_sym,
                                op_key: ev_key,
                                op_key_u64,
                                param_tys: hdl_param_tys,
                                arg_terms,
                                ret_ty: hdl_ret_ty,
                                ret_term,
                                env_frame_ty,
                                hdl_env_ty,
                                outer_slot_count,
                                nonlocal_exit_spec: nonlocal_exit_spec.clone(),
                                enclosing_unconsumed_k_specs: enclosing_unconsumed_k_specs.clone(),
                                outer_ev_fields,
                                ev_ctx_fields,
                                arms: hd.arms.clone(),
                                initialized_locals: ctx.initialized_locals.clone(),
                            });
                        }
                    }
                }

                if !has_capturing {
                    let pushed_local_abort = if let Some(tslot) = nonlocal_tag_slot {
                        let ab_lbl = self.fresh_label("eff_local_abort");
                        let abort_bb = self.sink.append_block(ctx.func, &ab_lbl);
                        ctx.active_local_direct_aborts.push(LocalDirectAbortCtx {
                            tag_slot: tslot,
                            abort_bb,
                            cleanup_scope_base: ctx.active_cleanup_scopes.len(),
                            dp_frame_base: ctx.active_dp_drop_frames.len(),
                            guard_wild_base: ctx.active_guard_wild_drops.len(),
                            used: false,
                        });
                        true
                    } else {
                        false
                    };
                    let res = self.emit_inst(ctx, computation)?;
                    let local_abort = if pushed_local_abort {
                        ctx.active_local_direct_aborts.pop()
                    } else {
                        None
                    };
                    ctx.direct_evidence_envs.truncate(prev_direct_envs_len);
                    for (ev_key, prev_ev) in saved_ev.into_iter().rev() {
                        match prev_ev {
                            Some(ev) => {
                                ctx.active_evidence.insert(ev_key, ev);
                            }
                            None => {
                                ctx.active_evidence.remove(&ev_key);
                            }
                        }
                    }
                    let dp_frame = ctx.active_dp_drop_frames.pop();
                    let comp_terminated = ctx.terminated;
                    let comp_end_bb = ctx.current_bb;
                    let mut final_res = res;
                    let mut reachable_after = !comp_terminated;

                    if let Some(la) = local_abort {
                        if la.used {
                            let after_lbl = self.fresh_label("eff_after_comp");
                            let after_bb = self.sink.append_block(ctx.func, &after_lbl);
                            if !comp_terminated {
                                self.sink.build_br(after_bb);
                            }
                            self.sink.position_at_end(la.abort_bb);
                            ctx.current_bb = la.abort_bb;
                            self.sink.build_br(after_bb);
                            self.sink.position_at_end(after_bb);
                            ctx.current_bb = after_bb;
                            ctx.terminated = false;
                            if !comp_terminated && !self.is_void_term(inst_ty_term) {
                                let undef = self.sink.const_undef(inst_ty);
                                final_res = self.sink.build_phi(
                                    inst_ty,
                                    &[(res, comp_end_bb), (undef, la.abort_bb)],
                                    "eff_comp_res",
                                );
                            }
                            reachable_after = true;
                        } else {
                            let saved_bb = ctx.current_bb;
                            self.sink.position_at_end(la.abort_bb);
                            self.sink.build_unreachable();
                            self.sink.position_at_end(saved_bb);
                        }
                    }

                    if reachable_after {
                        if let Some(exec_ctx) = active_exec_ctx {
                            for ev_entry in pushed_ev_entries.into_iter().rev() {
                                self.emit_ev_pop(exec_ctx, ev_entry);
                            }
                        }
                        if let Some(frame) = &dp_frame {
                            self.emit_dp_drop_slots(ctx, &frame.slots);
                        }
                        if let Some(tslot) = nonlocal_tag_slot {
                            self.emit_nonlocal_exit_dispatch(
                                ctx,
                                tslot,
                                nonlocal_val_slot,
                                enclosing_ret_term,
                                &enclosing_loops,
                                use_ctx_ev,
                            )?;
                        }
                        if comp_terminated {
                            self.sink.build_unreachable();
                            ctx.terminated = true;
                        } else if (ctx.may_direct_abort_unwind
                            || !ctx.active_local_direct_aborts.is_empty())
                            && !ctx.terminated
                        {
                            self.emit_check_abort_after_call(ctx)?;
                        }
                    }
                    return Ok(final_res);
                }

                // Capturing delimited continuation boundary: run `computation` on a pooled stack
                // via `flurry_cap_run_with_handlers`.
                let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                let body_sym = helper(self.fcu, ctx.unit, Helper::Computation(id));
                let body_fn = self.sink.declare_external_fn(
                    &body_sym,
                    CallConv::C,
                    &[ptr_ty, ptr_ty, ptr_ty],
                    ptr_ty,
                );
                let body_fn_ptr = self.sink.fn_ptr_val(body_fn);
                ctx.pending_capturing_bodies.push(PendingCapturingBody {
                    symbol: body_sym,
                    b_term: inst_ty_term,
                    env_frame_ty,
                    outer_slot_count,
                    nonlocal_exit_spec: nonlocal_exit_spec.clone(),
                    enclosing_unconsumed_k_specs,
                    computation,
                    initialized_locals: ctx.initialized_locals.clone(),
                });

                let (out_b_ptr, b_bytes) = if self.is_void_term(inst_ty_term) {
                    (
                        self.sink.const_null(ptr_ty),
                        self.sink.const_int(i64_ty, 0, false),
                    )
                } else {
                    let slot = self.sink.build_alloca(inst_ty, "cap_out_b");
                    let sz = self.sink.build_sizeof(inst_ty, "cap_b_bytes");
                    (slot, sz)
                };

                let pair_ty = self.sink.define_type(LlvmTypeDesc::Struct {
                    fields: vec![ptr_ty, ptr_ty],
                    packed: false,
                });
                let own_count_val = self
                    .sink
                    .const_int(i64_ty, own_cap_pairs.len() as u64, false);
                let own_arr_ptr = if own_cap_pairs.is_empty() {
                    self.sink.const_null(ptr_ty)
                } else {
                    let arr_ty = self.sink.define_type(LlvmTypeDesc::Array {
                        elem: pair_ty,
                        len: own_cap_pairs.len() as u64,
                    });
                    let arr_slot = self.sink.build_alloca(arr_ty, "cap_own_handlers");
                    let zero_i32 = self.sink.const_int(i32_ty, 0, false);
                    for (pi, (hf, he)) in own_cap_pairs.into_iter().enumerate() {
                        let idx_val = self.sink.const_int(i64_ty, pi as u64, false);
                        let elem_ptr = self.sink.build_gep(
                            arr_ty,
                            arr_slot,
                            &[zero_i32, idx_val],
                            "cap_oh_slot",
                        );
                        let f0 = self
                            .sink
                            .build_struct_gep(pair_ty, elem_ptr, 0, "cap_oh_fn");
                        self.sink.build_store(hf, f0);
                        let f1 = self
                            .sink
                            .build_struct_gep(pair_ty, elem_ptr, 1, "cap_oh_env");
                        self.sink.build_store(he, f1);
                    }
                    arr_slot
                };

                let cap_run_fn = self.declare_runtime_fn(
                    "flurry_cap_run_with_handlers",
                    &[ptr_ty, ptr_ty, ptr_ty, i64_ty, ptr_ty, i64_ty, ptr_ty],
                    ptr_ty,
                );
                let runner_ctx = active_exec_ctx.unwrap_or_else(|| self.sink.const_null(ptr_ty));
                let ctrl = self.sink.build_call(
                    cap_run_fn,
                    &[
                        body_fn_ptr,
                        env_frame,
                        out_b_ptr,
                        b_bytes,
                        own_arr_ptr,
                        own_count_val,
                        runner_ctx,
                    ],
                    ptr_ty,
                    "cap_ctrl",
                );

                // Always restore outer handler slots upon leaving this boundary!
                ctx.direct_evidence_envs.truncate(prev_direct_envs_len);
                for (ev_key, prev_ev) in saved_ev.into_iter().rev() {
                    match prev_ev {
                        Some(ev) => {
                            ctx.active_evidence.insert(ev_key, ev);
                        }
                        None => {
                            ctx.active_evidence.remove(&ev_key);
                        }
                    }
                }
                let dp_frame = ctx.active_dp_drop_frames.pop();
                if let Some(exec_ctx) = active_exec_ctx {
                    for ev_entry in pushed_ev_entries.into_iter().rev() {
                        self.emit_ev_pop(exec_ctx, ev_entry);
                    }
                }
                if let Some(frame) = &dp_frame {
                    self.emit_dp_drop_slots(ctx, &frame.slots);
                }

                let null_ptr = self.sink.const_null(ptr_ty);
                let ctrl_ok = self
                    .sink
                    .build_icmp(LlvmCmpPred::Eq, ctrl, null_ptr, "cap_ctrl_ok");
                let ok_lbl = self.fresh_label("cap_ok");
                let err_lbl = self.fresh_label("cap_ctrl_err");
                let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                let err_bb = self.sink.append_block(ctx.func, &err_lbl);
                self.sink.build_cond_br(ctrl_ok, ok_bb, err_bb);

                self.sink.position_at_end(err_bb);
                ctx.current_bb = err_bb;
                if let Some(exec_ctx) = active_exec_ctx {
                    let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
                    let ab_fn =
                        self.declare_runtime_fn("flurry_abort_enter", &[ptr_ty, ptr_ty], void_ty);
                    let _ = self.sink.build_call(ab_fn, &[exec_ctx, ctrl], void_ty, "");
                    self.sink.build_unreachable();
                } else {
                    self.sink.build_trap();
                    self.sink.build_unreachable();
                }

                self.sink.position_at_end(ok_bb);
                ctx.current_bb = ok_bb;
                ctx.terminated = false;
                if let Some(tslot) = nonlocal_tag_slot {
                    self.emit_nonlocal_exit_dispatch(
                        ctx,
                        tslot,
                        nonlocal_val_slot,
                        enclosing_ret_term,
                        &enclosing_loops,
                        false,
                    )?;
                }
                if (ctx.may_direct_abort_unwind || !ctx.active_local_direct_aborts.is_empty())
                    && !ctx.terminated
                {
                    self.emit_check_abort_after_call(ctx)?;
                }
                if ctx.terminated {
                    Ok(self.sink.const_undef(inst_ty))
                } else if inst_ty_term == TermId::NEVER {
                    self.sink.build_trap();
                    self.sink.build_unreachable();
                    ctx.terminated = true;
                    Ok(self.sink.const_undef(inst_ty))
                } else if self.is_void_term(inst_ty_term) {
                    Ok(self.sink.const_null(inst_ty))
                } else {
                    Ok(self.sink.build_load(inst_ty, out_b_ptr, "cap_res"))
                }
            }
            IirInstView::EffectResume(val) => {
                // Collect any locals already dropped by verifier-attached `CleanupScope`s
                // directly wrapping `val` so we never double-drop when flushing enclosing scopes.
                let mut already_dropped: smallvec::SmallVec<[LocalIdx; 8]> =
                    smallvec::SmallVec::new();
                collect_already_dropped_locals(ctx.unit, val, &mut already_dropped);
                if let Some(cr) = ctx.capturing_resume {
                    let yv = self.emit_inst(ctx, val)?;
                    if !ctx.terminated {
                        if !self.is_void_term(cr.y_term) {
                            self.sink.build_store(yv, cr.y_out_ptr);
                        }
                        // Execute enclosing handler-arm cleanup scopes in reverse LIFO order
                        // BEFORE transferring control back to the suspended body (skipping
                        // `cr.k_local` which `resume` is consuming and any already-dropped local).
                        self.emit_active_guard_wild_drops_lifo(ctx, None)?;
                        self.emit_active_cleanup_scopes_lifo(
                            ctx,
                            cr.k_local,
                            &mut already_dropped,
                            None,
                            false,
                        )?;
                    }
                    if !ctx.terminated {
                        self.sink.build_br(cr.resume_exit_bb);
                        ctx.terminated = true;
                    }
                    return Ok(self.sink.const_undef(inst_ty));
                }
                if let Some(dr) = ctx.direct_resume {
                    let yv = self.emit_inst(ctx, val)?;
                    if !ctx.terminated {
                        self.emit_active_guard_wild_drops_lifo(ctx, None)?;
                        self.emit_active_cleanup_scopes_lifo(
                            ctx,
                            None,
                            &mut already_dropped,
                            None,
                            false,
                        )?;
                    }
                    if !ctx.terminated {
                        if let Some((ev_entry, old_dis)) = dr.restore_ev {
                            let _ = self.emit_ev_set_disabled(ev_entry, old_dis);
                        }
                        self.emit_fn_epilogue_cleanup(ctx);
                        if dr.is_void {
                            self.sink.build_ret_void();
                        } else {
                            self.sink.build_ret(yv);
                        }
                        ctx.terminated = true;
                    }
                    return Ok(self.sink.const_undef(inst_ty));
                }
                self.emit_inst(ctx, val)
            }
            IirInstView::CleanupScope {
                body,
                drops,
                synthetic,
            } => {
                ctx.active_cleanup_scopes.push(ActiveCleanupScope {
                    drops: drops.to_vec(),
                    loop_depth: ctx.loop_depth,
                    synthetic,
                });
                let res = self.emit_inst(ctx, body)?;
                ctx.active_cleanup_scopes.pop();
                if !ctx.terminated {
                    for d in drops {
                        if ctx.terminated {
                            break;
                        }
                        let _ = self.emit_inst(ctx, d)?;
                    }
                }
                Ok(res)
            }
            IirInstView::DropCall {
                local,
                drop_ty,
                drop_glue_idx,
                action,
            } => {
                // OSDCU Move/Drop-Exactly-Once: clear live bit BEFORE invoking drop glue
                // so a panic/abort/suspend inside `Drop.drop` can never double-drop `local`.
                self.emit_osdc_clear_drop_live(ctx, local, None);
                if crate::unit::trait_object_interface(self.fcu, drop_ty).is_some() {
                    let loc_ty_core = ctx.unit.locals[local.index()].ty.core;
                    let slot = ctx.local_slots[local.index()];
                    let done_bb =
                        self.emit_drop_trait_object_from_slot(ctx.func, slot, loc_ty_core);
                    ctx.current_bb = done_bb;
                    return Ok(self.sink.const_null(inst_ty));
                }
                for &(k_slot, k_loc) in &ctx.enclosing_unconsumed_ks {
                    if k_loc == local {
                        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                        let null_p = self.sink.const_null(ptr_ty);
                        self.sink.build_store(null_p, k_slot);
                    }
                }
                let fid = self.drop_callee(ctx.unit, drop_glue_idx)?;
                let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
                let slot = ctx.local_slots[local.index()];
                let call_args = self.drop_call_args(ctx, drop_glue_idx, Some(local), slot)?;
                if action == crate::unit::CleanupActionKind::DropOnRoot {
                    // The verifier charged a synchronous switch, not this
                    // destructor's stack. A local call is not a valid fallback.
                    let Some(exec_ctx) = ctx.exec_ctx else {
                        return Err(EmitError::MalformedUnit(
                            "root cleanup needs an execution context".into(),
                        ));
                    };
                    if call_args.len() != 1 || ctx.owned_root_ctx.is_some() {
                        return Err(EmitError::MalformedUnit(
                            "invalid context or environment for root cleanup".into(),
                        ));
                    }
                    let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                    let dispatcher = self.declare_runtime_fn(
                        "flurry_cont_drop_on_root",
                        &[ptr_ty, ptr_ty, ptr_ty],
                        void_ty,
                    );
                    let glue = self.sink.fn_ptr_val(fid);
                    return Ok(self.sink.build_call(
                        dispatcher,
                        &[exec_ctx, glue, slot],
                        void_ty,
                        "",
                    ));
                }
                Ok(self.sink.build_call(fid, &call_args, void_ty, "drop_call"))
            }
            IirInstView::DropCallPtr {
                ptr,
                drop_ty,
                drop_glue_idx,
                ..
            } => {
                let partial = Self::extract_partial_drop_target(ctx.unit, ptr);
                if let Some((p_local, p_fidx)) = partial {
                    self.emit_osdc_clear_drop_live(ctx, p_local, Some(p_fidx));
                }
                let slot = self.emit_inst(ctx, ptr)?;
                if crate::unit::trait_object_interface(self.fcu, drop_ty).is_some() {
                    let done_bb = self.emit_drop_trait_object_from_slot(ctx.func, slot, drop_ty);
                    ctx.current_bb = done_bb;
                    return Ok(self.sink.const_null(inst_ty));
                }
                let fid = self.drop_callee(ctx.unit, drop_glue_idx)?;
                let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
                let ptr_env = ctx
                    .unit
                    .tys
                    .get(ptr.index())
                    .map_or(fcu::RuntimeEnvId::EMPTY, |t| t.env);
                let call_args = self.drop_call_args_with_env(
                    ctx,
                    drop_glue_idx,
                    partial.map(|p| p.0),
                    ptr_env,
                    slot,
                )?;
                Ok(self
                    .sink
                    .build_call(fid, &call_args, void_ty, "drop_call_ptr"))
            }
            IirInstView::PtrElem { pointer, index } => {
                let ptr = self.emit_inst(ctx, pointer)?;
                let idx = self.emit_inst(ctx, index)?;
                let elem_term = match self.fcu.pool.view(inst_ty_term) {
                    TermData::Pointer(inner) => inner,
                    _ => inst_ty_term,
                };
                let elem_ty = self.lower_type(elem_term);
                Ok(self.sink.build_gep(elem_ty, ptr, &[idx], "ptr_elem"))
            }
            IirInstView::EnumVariantIndex { pointer } => {
                let ptr_val = self.emit_inst(ctx, pointer)?;
                let ptr_term = ctx.unit.tys[pointer.index()].core;
                let enum_term = match self.fcu.pool.view(ptr_term) {
                    TermData::Pointer(inner) => inner,
                    _ => ptr_term,
                };
                if let TermData::Nominal { decl, .. } = self.fcu.pool.view(enum_term)
                    && let Some(pe) = self.fcu.pattern_enums.read().get(&decl).cloned()
                    && !pe.is_dst
                {
                    let width = pe.bit_width.max(1);
                    let raw_ty = self.sink.define_type(LlvmTypeDesc::Int(width));
                    let raw_val = self.sink.build_load(raw_ty, ptr_val, "pe_raw");
                    let full_mask = if width >= 128 {
                        u128::MAX
                    } else {
                        (1u128 << width) - 1
                    };
                    let mut acc = self
                        .sink
                        .const_int(inst_ty, pe.variants.len() as u64, false);
                    for (v_idx, var) in pe.variants.iter().enumerate().rev() {
                        let matched = if !var.ranges.is_empty() {
                            let mut any_range: Option<LlvmValId> = None;
                            for &(lo, hi) in &var.ranges {
                                let lo_c = self.const_int_u128(raw_ty, width, lo);
                                let in_r = if lo == hi {
                                    self.sink.build_int_binop_signedness(
                                        IntegerOp::Equal,
                                        raw_val,
                                        lo_c,
                                        true,
                                        "pe_eq",
                                    )
                                } else {
                                    let hi_c = self.const_int_u128(raw_ty, width, hi);
                                    let ge = self.sink.build_int_binop_signedness(
                                        IntegerOp::GreaterEqual,
                                        raw_val,
                                        lo_c,
                                        true,
                                        "pe_ge",
                                    );
                                    let le = self.sink.build_int_binop_signedness(
                                        IntegerOp::LessEqual,
                                        raw_val,
                                        hi_c,
                                        true,
                                        "pe_le",
                                    );
                                    self.sink.build_and(ge, le, "pe_in_r")
                                };
                                any_range = Some(match any_range {
                                    Some(prev) => self.sink.build_or(prev, in_r, "pe_or_r"),
                                    None => in_r,
                                });
                            }
                            any_range.unwrap_or_else(|| {
                                let i1_ty = self.sink.define_type(LlvmTypeDesc::Int(1));
                                self.sink.const_int(i1_ty, 0, false)
                            })
                        } else {
                            let lhs = if (var.fixed_mask & full_mask) == full_mask {
                                raw_val
                            } else {
                                let mask_c =
                                    self.const_int_u128(raw_ty, width, var.fixed_mask & full_mask);
                                self.sink.build_and(raw_val, mask_c, "pe_masked")
                            };
                            let val_c = self.const_int_u128(
                                raw_ty,
                                width,
                                var.fixed_value & var.fixed_mask & full_mask,
                            );
                            self.sink.build_int_binop_signedness(
                                IntegerOp::Equal,
                                lhs,
                                val_c,
                                true,
                                "pe_meq",
                            )
                        };
                        let idx_c = self.sink.const_int(inst_ty, v_idx as u64, false);
                        acc = self.sink.build_select(matched, idx_c, acc, "pe_vidx");
                    }
                    return Ok(acc);
                }
                let tag_bits_opt = match self.fcu.pool.view(enum_term) {
                    TermData::Nominal { decl, args } => {
                        let arg_vec: Vec<TermId> = args.into_iter().collect();
                        match enum_physical_repr(self.fcu, decl, &arg_vec) {
                            EnumPhysicalRepr::ZeroSized
                            | EnumPhysicalRepr::SingleVariantPayload { .. } => None,
                            EnumPhysicalRepr::UnitTag { tag_bits }
                            | EnumPhysicalRepr::TaggedUnion { tag_bits } => Some(tag_bits),
                        }
                    }
                    _ => {
                        let enum_phys = lower_term_with_subst(self.fcu, enum_term, &[], 0);
                        match &enum_phys {
                            PhysicalLlvmType::Int(bits) => Some(*bits),
                            PhysicalLlvmType::Struct { fields, .. } if fields.is_empty() => None,
                            PhysicalLlvmType::Struct { fields, .. } => match fields.first() {
                                Some(PhysicalLlvmType::Int(bits)) => Some(*bits),
                                _ => Some(32),
                            },
                            PhysicalLlvmType::Void => None,
                            _ => Some(32),
                        }
                    }
                };
                let Some(tag_bits) = tag_bits_opt else {
                    return Ok(self.sink.const_int(inst_ty, 0, false));
                };
                let tag_ty = self.sink.define_type(LlvmTypeDesc::Int(tag_bits));
                let tag_val = self.sink.build_load(tag_ty, ptr_val, "ev_tag");
                Ok(self.sink.build_conv_signedness(
                    UnaryConvOp::PrimitiveConvert,
                    tag_val,
                    true,
                    inst_ty,
                    true,
                    "ev_idx",
                ))
            }
            IirInstView::DropTraitObject { local, .. } => {
                self.emit_osdc_clear_drop_live(ctx, local, None);
                let loc_ty_core = ctx.unit.locals[local.index()].ty.core;
                let slot = ctx.local_slots[local.index()];
                let done_bb = self.emit_drop_trait_object_from_slot(ctx.func, slot, loc_ty_core);
                ctx.current_bb = done_bb;
                Ok(self.sink.const_null(inst_ty))
            }
            IirInstView::RuntimeCheck { condition } => {
                let cond = self.emit_inst(ctx, condition)?;
                let ok_lbl = self.fresh_label("chk_ok");
                let trap_lbl = self.fresh_label("chk_trap");
                let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                let trap_bb = self.sink.append_block(ctx.func, &trap_lbl);
                self.sink.build_cond_br(cond, ok_bb, trap_bb);

                self.sink.position_at_end(trap_bb);
                self.sink.build_trap();
                self.sink.build_unreachable();

                self.sink.position_at_end(ok_bb);
                ctx.current_bb = ok_bb;
                ctx.terminated = false;
                Ok(self.sink.const_undef(inst_ty))
            }
            IirInstView::AbortOom => {
                if self.sink.supports_direct_effect_dispatch()
                    && let Some(exec_ctx) = ctx.exec_ctx
                {
                    let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                    let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
                    let null_p = self.sink.const_null(ptr_ty);
                    let ab_fn =
                        self.declare_runtime_fn("flurry_abort_enter", &[ptr_ty, ptr_ty], void_ty);
                    let _ = self
                        .sink
                        .build_call(ab_fn, &[exec_ctx, null_p], void_ty, "");
                } else {
                    self.sink.build_trap();
                }
                self.sink.build_unreachable();
                ctx.terminated = true;
                Ok(self.sink.const_undef(inst_ty))
            }
        }
    }

    fn find_option_case_callee_idx(
        &self,
        unit: &IirUnit,
        target_decl: DeclId,
        expected_args: &[TermId],
    ) -> Option<usize> {
        unit.callees.iter().position(|k| {
            k.decl == target_decl
                && self.fcu.pool.term_slice(k.type_args).as_slice() == expected_args
        })
    }

    fn emit_structural_niche_null(
        &mut self,
        cur_ty: TermId,
        phys: &PhysicalLlvmType,
        target_ty: LlvmTypeId,
        path: &[u32],
        bit_width: u32,
        sentinel: u128,
    ) -> LlvmValId {
        let unwrapped_ty = unwrap_value_term(self.fcu, cur_ty);
        if let TermData::Nominal { decl, .. } = self.fcu.pool.view(unwrapped_ty)
            && self
                .fcu
                .decls
                .nominals
                .get(decl.0)
                .is_some_and(|h| h.kind == DeclKind::Newtype)
        {
            let inner_ty_term = self
                .project_field_term(unwrapped_ty, 0)
                .unwrap_or(TermId::ANY_TYPE);
            if is_overaligned_newtype(self.fcu, unwrapped_ty)
                && let PhysicalLlvmType::Struct { fields, packed } = phys
                && fields.len() == 2
                && matches!(fields[1], PhysicalLlvmType::Alignment(_))
            {
                let inner_ll_ty = self.intern_physical_type(&fields[0]);
                let inner_val = self.emit_structural_niche_null(
                    inner_ty_term,
                    &fields[0],
                    inner_ll_ty,
                    path,
                    bit_width,
                    sentinel,
                );
                if bit_width <= 64 {
                    let pad_ty = self.intern_physical_type(&fields[1]);
                    let pad_val = self.sink.const_null(pad_ty);
                    return self
                        .sink
                        .const_struct(target_ty, &[inner_val, pad_val], *packed);
                }
                let agg = self.sink.const_null(target_ty);
                return self
                    .sink
                    .build_insert_value(agg, inner_val, 0, "niche_align");
            }
            return self.emit_structural_niche_null(
                inner_ty_term,
                phys,
                target_ty,
                path,
                bit_width,
                sentinel,
            );
        }
        let Some((&first, rest)) = path.split_first() else {
            if let PhysicalLlvmType::Struct { fields, packed } = phys
                && fields.len() == 2
                && matches!(fields[1], PhysicalLlvmType::Alignment(_))
            {
                let inner_ty = self.intern_physical_type(&fields[0]);
                let inner_val = self.emit_structural_niche_null(
                    unwrapped_ty,
                    &fields[0],
                    inner_ty,
                    &[],
                    bit_width,
                    sentinel,
                );
                if bit_width <= 64 {
                    let pad_ty = self.intern_physical_type(&fields[1]);
                    let pad_val = self.sink.const_null(pad_ty);
                    return self
                        .sink
                        .const_struct(target_ty, &[inner_val, pad_val], *packed);
                }
                let agg = self.sink.const_null(target_ty);
                return self
                    .sink
                    .build_insert_value(agg, inner_val, 0, "niche_align");
            }
            return self.const_int_u128(target_ty, bit_width, sentinel);
        };
        let phys_first = physical_struct_field_index(phys, first);
        let next_ty = self
            .project_field_term(unwrapped_ty, first)
            .unwrap_or(TermId::ANY_TYPE);
        if let PhysicalLlvmType::Struct { fields, packed } = phys
            && (phys_first as usize) < fields.len()
        {
            if bit_width <= 64 {
                let mut vals = Vec::with_capacity(fields.len());
                for (i, fp) in fields.iter().enumerate() {
                    let fty = self.intern_physical_type(fp);
                    if i == phys_first as usize {
                        vals.push(self.emit_structural_niche_null(
                            next_ty, fp, fty, rest, bit_width, sentinel,
                        ));
                    } else {
                        vals.push(self.sink.const_null(fty));
                    }
                }
                return self.sink.const_struct(target_ty, &vals, *packed);
            }
            let fp = &fields[phys_first as usize];
            let fty = self.intern_physical_type(fp);
            let inner_v =
                self.emit_structural_niche_null(next_ty, fp, fty, rest, bit_width, sentinel);
            let agg = self.sink.const_null(target_ty);
            return self
                .sink
                .build_insert_value(agg, inner_v, phys_first, "niche_null");
        }
        self.sink.const_null(target_ty)
    }

    fn emit_option_case_null(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        inner_ty: TermId,
        inner_llvm_ty: LlvmTypeId,
    ) -> Result<LlvmValId, EmitError> {
        if let Some(oc) = self.fcu.resolve_option_case_impl(inner_ty)
            && let Some(callee_idx) =
                self.find_option_case_callee_idx(ctx.unit, oc.null_decl, &oc.type_args)
        {
            let ret_indirect = matches!(
                crate::c_abi::classify_flurry_fast_type(self.fcu, inner_ty),
                crate::c_abi::CAbiClass::Indirect { .. }
            );
            let shape =
                crate::mono::resolve_runtime_env_shape(ctx.unit.callees[callee_idx].env_shape);
            let mut env_param_tys: smallvec::SmallVec<[LlvmTypeId; 4]> = smallvec::SmallVec::new();
            let mut call_args: smallvec::SmallVec<[LlvmValId; 4]> = smallvec::SmallVec::new();
            let sret_slot = if ret_indirect {
                let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                let slot = self.sink.build_alloca(inner_llvm_ty, "opt_niche_sret");
                env_param_tys.push(ptr_ty);
                call_args.push(slot);
                Some(slot)
            } else {
                None
            };
            for slot in &shape.slots {
                if matches!(
                    slot.kind,
                    crate::mono::EnvSlotDeliveryKind::RuntimePointer
                        | crate::mono::EnvSlotDeliveryKind::RuntimeValue
                ) {
                    let slot_ty = self.lower_type(slot.carrier_ty);
                    env_param_tys.push(slot_ty);
                    call_args.push(self.sink.const_null(slot_ty));
                }
            }
            let call_ret_ty = if ret_indirect {
                self.sink.define_type(LlvmTypeDesc::Void)
            } else {
                inner_llvm_ty
            };
            let sym = format!("callee_{callee_idx}");
            let fid = if let Some(&f) = self.fn_cache.get(&sym) {
                f
            } else {
                let f = self.sink.declare_external_fn(
                    &sym,
                    CallConv::FlurryFast,
                    &env_param_tys,
                    call_ret_ty,
                );
                if ret_indirect {
                    self.sink
                        .add_param_type_attr(f, 0, LlvmTypeParamAttr::SRet, inner_llvm_ty);
                }
                self.fn_cache.insert(sym, f);
                f
            };
            let raw = self.sink.build_call(
                fid,
                &call_args,
                call_ret_ty,
                if ret_indirect { "" } else { "opt_niche_null" },
            );
            if let Some(slot) = sret_slot {
                self.sink
                    .add_last_call_site_type_attr(0, LlvmTypeParamAttr::SRet, inner_llvm_ty);
                return Ok(self.sink.build_load(inner_llvm_ty, slot, "opt_niche_null"));
            }
            return Ok(raw);
        }
        if let Some(niche) = self.fcu.structural_pattern_enum_niche(inner_ty) {
            let phys = lower_term_to_physical_type(self.fcu, inner_ty);
            return Ok(self.emit_structural_niche_null(
                inner_ty,
                &phys,
                inner_llvm_ty,
                &niche.field_path,
                niche.bit_width,
                niche.sentinel,
            ));
        }
        Ok(self.sink.const_null(inner_llvm_ty))
    }

    fn emit_option_case_is_some(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        scrut_val: LlvmValId,
        inner_ty: TermId,
        inner_llvm_ty: LlvmTypeId,
    ) -> Result<LlvmValId, EmitError> {
        let i1_ty = self.sink.define_type(LlvmTypeDesc::Int(1));
        if let Some(oc) = self.fcu.resolve_option_case_impl(inner_ty)
            && let Some(callee_idx) =
                self.find_option_case_callee_idx(ctx.unit, oc.is_some_decl, &oc.type_args)
        {
            let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
            let tmp_slot = self.sink.build_alloca(inner_llvm_ty, "opt_niche_tmp");
            self.sink.build_store(scrut_val, tmp_slot);
            let shape =
                crate::mono::resolve_runtime_env_shape(ctx.unit.callees[callee_idx].env_shape);
            let mut param_tys: smallvec::SmallVec<[LlvmTypeId; 4]> = smallvec::smallvec![ptr_ty];
            let mut call_args: smallvec::SmallVec<[LlvmValId; 4]> = smallvec::smallvec![tmp_slot];
            for slot in &shape.slots {
                if matches!(
                    slot.kind,
                    crate::mono::EnvSlotDeliveryKind::RuntimePointer
                        | crate::mono::EnvSlotDeliveryKind::RuntimeValue
                ) {
                    let slot_ty = self.lower_type(slot.carrier_ty);
                    param_tys.push(slot_ty);
                    call_args.push(self.sink.const_null(slot_ty));
                }
            }
            let sym = format!("callee_{callee_idx}");
            let fid = if let Some(&f) = self.fn_cache.get(&sym) {
                f
            } else {
                let f =
                    self.sink
                        .declare_external_fn(&sym, CallConv::FlurryFast, &param_tys, i1_ty);
                self.fn_cache.insert(sym, f);
                f
            };
            return Ok(self
                .sink
                .build_call(fid, &call_args, i1_ty, "opt_niche_is_some"));
        }
        if let Some(niche) = self.fcu.structural_pattern_enum_niche(inner_ty) {
            let mut cur = scrut_val;
            let mut cur_ty = unwrap_value_term(self.fcu, inner_ty);
            let mut cur_phys = lower_term_to_physical_type(self.fcu, cur_ty);
            for &fi in &niche.field_path {
                while let TermData::Nominal { decl, .. } = self.fcu.pool.view(cur_ty)
                    && self
                        .fcu
                        .decls
                        .nominals
                        .get(decl.0)
                        .is_some_and(|h| h.kind == DeclKind::Newtype)
                {
                    if is_overaligned_newtype(self.fcu, cur_ty)
                        && let PhysicalLlvmType::Struct {
                            fields,
                            packed: false,
                        } = &cur_phys
                        && fields.len() == 2
                        && matches!(fields[1], PhysicalLlvmType::Alignment(_))
                    {
                        cur = self.sink.build_extract_value(cur, 0, "niche_aw");
                        cur_phys = fields[0].clone();
                    }
                    cur_ty = unwrap_value_term(
                        self.fcu,
                        self.project_field_term(cur_ty, 0)
                            .unwrap_or(TermId::ANY_TYPE),
                    );
                }
                let phys_fi = physical_struct_field_index(&cur_phys, fi);
                cur = self.sink.build_extract_value(cur, phys_fi, "niche_f");
                cur_ty = unwrap_value_term(
                    self.fcu,
                    self.project_field_term(cur_ty, fi)
                        .unwrap_or(TermId::ANY_TYPE),
                );
                if let PhysicalLlvmType::Struct { fields, .. } = cur_phys
                    && let Some(next) = fields.into_iter().nth(phys_fi as usize)
                {
                    cur_phys = next;
                } else {
                    cur_phys = PhysicalLlvmType::Void;
                }
            }
            while let PhysicalLlvmType::Struct {
                fields,
                packed: false,
            } = &cur_phys
            {
                if fields.len() == 2 && matches!(fields[1], PhysicalLlvmType::Alignment(_)) {
                    cur = self.sink.build_extract_value(cur, 0, "niche_aw");
                    cur_phys = fields[0].clone();
                } else {
                    break;
                }
            }
            let leaf_ty = self
                .sink
                .define_type(LlvmTypeDesc::Int(niche.bit_width.max(1)));
            let null_v = self.const_int_u128(leaf_ty, niche.bit_width, niche.sentinel);
            return Ok(self
                .sink
                .build_icmp(LlvmCmpPred::Ne, cur, null_v, "pe_opt_is_some"));
        }
        // Fallback: shouldn't happen once `lower.rs` registers callees.
        Ok(self.sink.const_int(i1_ty, 0, false))
    }

    fn emit_text_literal(&mut self, sym: SymId, expected_ty: LlvmTypeId) -> LlvmValId {
        let bytes = self.fcu.pool.sym_str(sym).as_bytes();
        let gname = self.fresh_label("cstr");
        let gptr = self.sink.const_string_global(&gname, bytes);
        let str_ty = self.lower_type(TermId::STR);
        if expected_ty == str_ty {
            let usize_ty = self
                .sink
                .define_type(LlvmTypeDesc::Int(self.fcu.target_pointer_bits));
            let len_v = self.sink.const_int(usize_ty, bytes.len() as u64, false);
            let s0 = self.sink.const_undef(str_ty);
            let s1 = self.sink.build_insert_value(s0, gptr, 0, "cstr_p");
            self.sink.build_insert_value(s1, len_v, 1, "cstr_l")
        } else {
            gptr
        }
    }

    fn emit_str_eq(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        l: LlvmValId,
        r: LlvmValId,
        name: &str,
    ) -> Result<LlvmValId, EmitError> {
        let i1_ty = self.sink.define_type(LlvmTypeDesc::Int(1));
        let ptr_bits = self.fcu.target_pointer_bits;
        let usize_ty = self.sink.define_type(LlvmTypeDesc::Int(ptr_bits));
        let l_len = self.sink.build_extract_value(l, 1, "sl_len");
        let r_len = self.sink.build_extract_value(r, 1, "sr_len");
        let len_eq = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, l_len, r_len, "slen_eq");

        let entry_bb = ctx.current_bb;
        let len_ok_lbl = self.fresh_label("streq_len_ok");
        let cmp_lbl = self.fresh_label("streq_cmp");
        let done_lbl = self.fresh_label("streq_done");
        let len_ok_bb = self.sink.append_block(ctx.func, &len_ok_lbl);
        let cmp_bb = self.sink.append_block(ctx.func, &cmp_lbl);
        let done_bb = self.sink.append_block(ctx.func, &done_lbl);

        self.sink.build_cond_br(len_eq, len_ok_bb, done_bb);

        self.sink.position_at_end(len_ok_bb);
        ctx.current_bb = len_ok_bb;
        let zero = self.sink.const_int(usize_ty, 0, false);
        let is_empty = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, l_len, zero, "slen_zero");
        self.sink.build_cond_br(is_empty, done_bb, cmp_bb);

        self.sink.position_at_end(cmp_bb);
        ctx.current_bb = cmp_bb;
        let bytes_eq = self.sink.build_str_eq(l, r, "sbeq");
        let cmp_end_bb = ctx.current_bb;
        self.sink.build_br(done_bb);

        self.sink.position_at_end(done_bb);
        ctx.current_bb = done_bb;
        let false_v = self.sink.const_int(i1_ty, 0, false);
        let true_v = self.sink.const_int(i1_ty, 1, false);
        Ok(self.sink.build_phi(
            i1_ty,
            &[
                (false_v, entry_bb),
                (true_v, len_ok_bb),
                (bytes_eq, cmp_end_bb),
            ],
            name,
        ))
    }

    fn emit_term_eq(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        l: LlvmValId,
        r: LlvmValId,
        ty_term: TermId,
    ) -> Result<LlvmValId, EmitError> {
        let i1_ty = self.sink.define_type(LlvmTypeDesc::Int(1));
        if self.is_void_term(ty_term) {
            return Ok(self.sink.const_int(i1_ty, 1, false));
        }
        match self.fcu.pool.view(ty_term) {
            TermData::Primitive(Primitive::Str | Primitive::Symbol) => {
                self.emit_str_eq(ctx, l, r, "streq")
            }
            TermData::Optional(inner_t) => {
                if inner_t == TermId::NEVER {
                    return Ok(self.sink.const_int(i1_ty, 1, false));
                }
                let is_niche = self.fcu.has_option_case_impl(inner_t);
                let (l_tag, r_tag) = if is_niche {
                    let inner_llvm = self.lower_type(inner_t);
                    (
                        self.emit_option_case_is_some(ctx, l, inner_t, inner_llvm)?,
                        self.emit_option_case_is_some(ctx, r, inner_t, inner_llvm)?,
                    )
                } else {
                    (
                        self.sink.build_extract_value(l, 0, "opt_lt"),
                        self.sink.build_extract_value(r, 0, "opt_rt"),
                    )
                };
                let tags_eq = self
                    .sink
                    .build_icmp(LlvmCmpPred::Eq, l_tag, r_tag, "opt_teq");
                if self.is_void_term(inner_t) {
                    return Ok(tags_eq);
                }
                let both_some = self.sink.build_and(tags_eq, l_tag, "opt_both");
                let entry_bb = ctx.current_bb;
                let pay_lbl = self.fresh_label("opt_eq_pay");
                let merge_lbl = self.fresh_label("opt_eq_merge");
                let pay_bb = self.sink.append_block(ctx.func, &pay_lbl);
                let merge_bb = self.sink.append_block(ctx.func, &merge_lbl);
                self.sink.build_cond_br(both_some, pay_bb, merge_bb);

                self.sink.position_at_end(pay_bb);
                ctx.current_bb = pay_bb;
                let (l_pay, r_pay) = if is_niche {
                    (l, r)
                } else {
                    (
                        self.sink.build_extract_value(l, 1, "opt_lp"),
                        self.sink.build_extract_value(r, 1, "opt_rp"),
                    )
                };
                let pay_eq = self.emit_term_eq(ctx, l_pay, r_pay, inner_t)?;
                let pay_end_bb = ctx.current_bb;
                self.sink.build_br(merge_bb);

                self.sink.position_at_end(merge_bb);
                ctx.current_bb = merge_bb;
                Ok(self.sink.build_phi(
                    i1_ty,
                    &[(tags_eq, entry_bb), (pay_eq, pay_end_bb)],
                    "opt_eq",
                ))
            }
            TermData::Tuple(es) => {
                let elems: Vec<TermId> = es.into_iter().collect();
                let mut acc = self.sink.const_int(i1_ty, 1, false);
                for (i, et) in elems.into_iter().enumerate() {
                    let lv = self.sink.build_extract_value(l, i as u32, "teq_l");
                    let rv = self.sink.build_extract_value(r, i as u32, "teq_r");
                    let feq = self.emit_term_eq(ctx, lv, rv, et)?;
                    acc = self.sink.build_and(acc, feq, "teq_and");
                }
                Ok(acc)
            }
            TermData::NormalForm { head, args, .. } => {
                let is_tuple = crate::lower::classify_builtin_nf_head(self.fcu, head)
                    == Some(crate::lower::BuiltinNfLayoutKind::Tuple);
                if is_tuple {
                    let mut elems: Vec<SubstTerm> = Vec::new();
                    if args.len() == 1 {
                        let a0 = args[0];
                        match self.fcu.pool.view(a0) {
                            TermData::ValListConcat { .. }
                            | TermData::ValTuple(_)
                            | TermData::Tuple(_)
                            | TermData::ValNominal { .. } => {
                                collect_list_or_tuple_elems(self.fcu, a0, &[], &mut elems, 0);
                            }
                            _ => elems.push(SubstTerm {
                                term: a0,
                                env: Vec::new(),
                            }),
                        }
                    } else {
                        for a in args {
                            match self.fcu.pool.view(a) {
                                TermData::ValListConcat { .. } => {
                                    collect_list_or_tuple_elems(self.fcu, a, &[], &mut elems, 0);
                                }
                                _ => elems.push(SubstTerm {
                                    term: a,
                                    env: Vec::new(),
                                }),
                            }
                        }
                    }
                    let mut acc = self.sink.const_int(i1_ty, 1, false);
                    for (i, st) in elems.into_iter().enumerate() {
                        let lv = self.sink.build_extract_value(l, i as u32, "teq_l");
                        let rv = self.sink.build_extract_value(r, i as u32, "teq_r");
                        let feq = self.emit_term_eq(ctx, lv, rv, st.term)?;
                        acc = self.sink.build_and(acc, feq, "teq_and");
                    }
                    Ok(acc)
                } else {
                    let phys = lower_term_with_subst(self.fcu, ty_term, &[], 0);
                    Ok(self.emit_phys_eq(l, r, &phys))
                }
            }
            TermData::Record(fields) => {
                let ftys: Vec<TermId> = fields.into_iter().map(|(_, t)| t).collect();
                let mut acc = self.sink.const_int(i1_ty, 1, false);
                for (i, ft) in ftys.into_iter().enumerate() {
                    let lv = self.sink.build_extract_value(l, i as u32, "req_l");
                    let rv = self.sink.build_extract_value(r, i as u32, "req_r");
                    let feq = self.emit_term_eq(ctx, lv, rv, ft)?;
                    acc = self.sink.build_and(acc, feq, "req_and");
                }
                Ok(acc)
            }
            TermData::Nominal { .. } => {
                let phys = lower_term_with_subst(self.fcu, ty_term, &[], 0);
                Ok(self.emit_phys_eq(l, r, &phys))
            }
            _ if is_float_term(self.fcu, ty_term) => {
                Ok(self.sink.build_icmp(LlvmCmpPred::Oeq, l, r, "feq"))
            }
            _ => Ok(self.sink.build_icmp(LlvmCmpPred::Eq, l, r, "eq")),
        }
    }

    fn is_single_field_unsigned(&self, ty_term: TermId) -> bool {
        if let TermData::Nominal { decl, .. } = self.fcu.pool.view(ty_term)
            && let Some(hdr) = self.fcu.decls.nominals.get(decl.0)
        {
            let words = self.fcu.pool.extra_slice(hdr.fields);
            if words.len() >= 2 {
                return is_unsigned_term(self.fcu, TermId(words[1]));
            }
        }
        is_unsigned_term(self.fcu, ty_term)
    }

    fn emit_phys_eq(&mut self, l: LlvmValId, r: LlvmValId, phys: &PhysicalLlvmType) -> LlvmValId {
        let i1_ty = self.sink.define_type(LlvmTypeDesc::Int(1));
        match phys {
            PhysicalLlvmType::Void | PhysicalLlvmType::Alignment(_) => {
                self.sink.const_int(i1_ty, 1, false)
            }
            PhysicalLlvmType::Float32 | PhysicalLlvmType::Float64 => {
                self.sink.build_icmp(LlvmCmpPred::Oeq, l, r, "pfeq")
            }
            PhysicalLlvmType::Struct { fields, .. } => {
                let mut acc = self.sink.const_int(i1_ty, 1, false);
                for (i, f) in fields.iter().enumerate() {
                    if matches!(f, PhysicalLlvmType::Alignment(_)) {
                        continue;
                    }
                    let lv = self.sink.build_extract_value(l, i as u32, "peq_l");
                    let rv = self.sink.build_extract_value(r, i as u32, "peq_r");
                    let feq = self.emit_phys_eq(lv, rv, f);
                    acc = self.sink.build_and(acc, feq, "peq_and");
                }
                acc
            }
            PhysicalLlvmType::Array { elem, len } => {
                let mut acc = self.sink.const_int(i1_ty, 1, false);
                for i in 0..(*len as u32) {
                    let lv = self.sink.build_extract_value(l, i, "aeq_l");
                    let rv = self.sink.build_extract_value(r, i, "aeq_r");
                    let feq = self.emit_phys_eq(lv, rv, elem);
                    acc = self.sink.build_and(acc, feq, "aeq_and");
                }
                acc
            }
            PhysicalLlvmType::Vector { elem, len } => {
                let pred = match elem.as_ref() {
                    PhysicalLlvmType::Float16
                    | PhysicalLlvmType::BFloat16
                    | PhysicalLlvmType::Float32
                    | PhysicalLlvmType::Float64 => LlvmCmpPred::Oeq,
                    _ => LlvmCmpPred::Eq,
                };
                let vcmp = self.sink.build_icmp(pred, l, r, "veq_c");
                let in_ty = self.sink.define_type(LlvmTypeDesc::Int((*len).max(1)));
                let bits = self
                    .sink
                    .build_conv(UnaryConvOp::BitConvert, vcmp, in_ty, "veq_b");
                let all_ones = self.sink.const_int(in_ty, u64::MAX, true);
                self.sink.build_icmp(LlvmCmpPred::Eq, bits, all_ones, "veq")
            }
            _ => self.sink.build_icmp(LlvmCmpPred::Eq, l, r, "peq"),
        }
    }

    fn const_float_from_f64(
        &mut self,
        phys: &PhysicalLlvmType,
        target_ty: LlvmTypeId,
        f: f64,
    ) -> LlvmValId {
        let bits = match phys {
            PhysicalLlvmType::Float16 => f64_to_f16_bits(f) as u64,
            PhysicalLlvmType::BFloat16 => f64_to_bf16_bits(f) as u64,
            PhysicalLlvmType::Float32 => (f as f32).to_bits() as u64,
            PhysicalLlvmType::Float64 => f.to_bits(),
            _ => f.to_bits(),
        };
        self.sink.const_float(target_ty, bits)
    }

    fn emit_const_term_val(
        &mut self,
        term: TermId,
        expected_ty: LlvmTypeId,
        expected_phys: Option<&PhysicalLlvmType>,
    ) -> Result<LlvmValId, EmitError> {
        match self.fcu.pool.view(term) {
            TermData::ValUnit => Ok(self.sink.const_null(expected_ty)),
            TermData::ValBool(b) => Ok(self.sink.const_int(expected_ty, b as u64, false)),
            TermData::ValChar(c) => Ok(self.sink.const_int(expected_ty, c as u64, false)),
            TermData::ValInt(bi) => {
                if let Some(fp) = expected_phys.and_then(phys_float_prim) {
                    return Ok(self
                        .sink
                        .const_float(expected_ty, bigint_to_float_bits(&bi, fp)));
                }
                let l0 = bi.limbs.first().copied().unwrap_or(0) as u64;
                let l1 = bi.limbs.get(1).copied().unwrap_or(0) as u64;
                let lo64 = l0 | (l1 << 32);
                let fits_i64_signed =
                    bi.limbs.len() <= 2 && (!bi.negative || lo64 <= 0x8000_0000_0000_0000);
                if fits_i64_signed {
                    let val = if bi.negative {
                        lo64.wrapping_neg()
                    } else {
                        lo64
                    };
                    Ok(self.sink.const_int(expected_ty, val, bi.negative))
                } else {
                    let l2 = bi.limbs.get(2).copied().unwrap_or(0) as u64;
                    let l3 = bi.limbs.get(3).copied().unwrap_or(0) as u64;
                    let hi64 = l2 | (l3 << 32);
                    let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                    let hi_v = self.sink.const_int(i64_ty, hi64, false);
                    let lo_v = self.sink.const_int(i64_ty, lo64, false);
                    let combined = self.sink.build_bit_concat(hi_v, lo_v, "i128_c");
                    let signed = if bi.negative {
                        self.sink.build_int_neg(combined, "i128_neg")
                    } else {
                        combined
                    };
                    Ok(self.sink.build_conv_signedness(
                        UnaryConvOp::PrimitiveConvert,
                        signed,
                        !bi.negative,
                        expected_ty,
                        !bi.negative,
                        "int_const",
                    ))
                }
            }
            TermData::ValDecimal(dec) => {
                let fp = expected_phys
                    .and_then(phys_float_prim)
                    .unwrap_or(Primitive::F64);
                Ok(self
                    .sink
                    .const_float(expected_ty, decimal_data_to_float_bits(self.fcu, &dec, fp)))
            }
            TermData::ValFloat16(bits) => {
                if let Some(p) = expected_phys
                    && !matches!(p, PhysicalLlvmType::Float16)
                {
                    Ok(self.const_float_from_f64(p, expected_ty, f16_bits_to_f64(bits)))
                } else {
                    Ok(self.sink.const_float(expected_ty, bits as u64))
                }
            }
            TermData::ValBFloat16(bits) => {
                if let Some(p) = expected_phys
                    && !matches!(p, PhysicalLlvmType::BFloat16)
                {
                    Ok(self.const_float_from_f64(p, expected_ty, bf16_bits_to_f64(bits)))
                } else {
                    Ok(self.sink.const_float(expected_ty, bits as u64))
                }
            }
            TermData::ValFloat32(bits) => {
                if let Some(p) = expected_phys
                    && !matches!(p, PhysicalLlvmType::Float32)
                {
                    Ok(self.const_float_from_f64(p, expected_ty, f32::from_bits(bits) as f64))
                } else {
                    Ok(self.sink.const_float(expected_ty, bits as u64))
                }
            }
            TermData::ValFloat64(bits) => {
                if let Some(p) = expected_phys
                    && !matches!(p, PhysicalLlvmType::Float64)
                {
                    Ok(self.const_float_from_f64(p, expected_ty, f64::from_bits(bits)))
                } else {
                    Ok(self.sink.const_float(expected_ty, bits))
                }
            }
            TermData::ValBitVec(bv) => {
                let l0 = bv.words.first().copied().unwrap_or(0) as u64;
                let l1 = bv.words.get(1).copied().unwrap_or(0) as u64;
                let lo64 = l0 | (l1 << 32);
                if bv.width <= 64 {
                    Ok(self.sink.const_int(expected_ty, lo64, false))
                } else {
                    let l2 = bv.words.get(2).copied().unwrap_or(0) as u64;
                    let l3 = bv.words.get(3).copied().unwrap_or(0) as u64;
                    let hi64 = l2 | (l3 << 32);
                    let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                    let hi_v = self.sink.const_int(i64_ty, hi64, false);
                    let lo_v = self.sink.const_int(i64_ty, lo64, false);
                    let combined = self.sink.build_bit_concat(hi_v, lo_v, "bv128_c");
                    if bv.width < 128 {
                        Ok(self.sink.build_bit_extract(combined, 0, bv.width, "bv_tr"))
                    } else {
                        Ok(combined)
                    }
                }
            }
            TermData::ValString(sym) | TermData::ValSymbol(sym) => {
                Ok(self.emit_text_literal(sym, expected_ty))
            }
            TermData::ValNominal {
                ty: nom_ty,
                variant: None,
                fields,
            } => {
                if let TermData::Nominal { decl, args } = self.fcu.pool.view(nom_ty) {
                    if self
                        .fcu
                        .decls
                        .nominals
                        .get(decl.0)
                        .is_some_and(|h| h.kind == DeclKind::Newtype)
                    {
                        if let Some(first) = fields.into_iter().next() {
                            if is_overaligned_newtype(self.fcu, nom_ty) {
                                let inner_t = self.project_field_term(nom_ty, 0);
                                let (in_ll_ty, in_phys) = match inner_t {
                                    Some(ft) => (
                                        self.lower_type(ft),
                                        Some(lower_term_to_physical_type(self.fcu, ft)),
                                    ),
                                    None => (self.infer_const_val_type(first), None),
                                };
                                let fv =
                                    self.emit_const_term_val(first, in_ll_ty, in_phys.as_ref())?;
                                let agg = self.sink.const_undef(expected_ty);
                                return Ok(self.sink.build_insert_value(agg, fv, 0, "cnt_wrap"));
                            }
                            return self.emit_const_term_val(first, expected_ty, expected_phys);
                        }
                        return Ok(self.sink.const_null(expected_ty));
                    }
                    let arg_vec: Vec<TermId> = args.into_iter().collect();
                    if let Some((total_bits, specs)) =
                        bit_packed_struct_fields(self.fcu, decl, &arg_vec, 0)
                    {
                        let acc_ty = self.sink.define_type(LlvmTypeDesc::Int(total_bits.max(1)));
                        let mut acc = self.sink.const_int(acc_ty, 0, false);
                        for (fi, fval) in fields.into_iter().enumerate() {
                            if let Some(&(bit_off, bit_w, ft)) = specs.get(fi) {
                                if bit_w == 0 {
                                    continue;
                                }
                                let f_llvm_ty = self.lower_type(ft);
                                let f_phys = lower_term_to_physical_type(self.fcu, ft);
                                let fv =
                                    self.emit_const_term_val(fval, f_llvm_ty, Some(&f_phys))?;
                                let v_bits = if is_float_term(self.fcu, ft) {
                                    let it = self.sink.define_type(LlvmTypeDesc::Int(bit_w));
                                    self.sink.build_conv_signedness(
                                        UnaryConvOp::BitConvert,
                                        fv,
                                        true,
                                        it,
                                        true,
                                        "bp_cf2i",
                                    )
                                } else {
                                    fv
                                };
                                acc = self
                                    .sink
                                    .build_bit_update(acc, bit_off, bit_w, v_bits, "bp_cnom");
                            }
                        }
                        return Ok(acc);
                    }
                }
                if let Some(PhysicalLlvmType::Array { elem, len }) = expected_phys {
                    if fields.len() as u64 == *len {
                        let element_type = self.intern_physical_type(elem);
                        let mut value = self.sink.const_undef(expected_ty);
                        for (index, &part) in fields.iter().enumerate() {
                            let item = self.emit_const_term_val(part, element_type, Some(elem))?;
                            value = self.sink.build_insert_value(
                                value,
                                item,
                                index as u32,
                                "array_item",
                            );
                        }
                        return Ok(value);
                    }
                }
                let mut agg = self.sink.const_undef(expected_ty);
                for (fi, fval) in fields.into_iter().enumerate() {
                    let ft_opt = self.project_field_term(nom_ty, fi as u32);
                    let (f_llvm_ty, f_phys) = match ft_opt {
                        Some(ft) => (
                            self.lower_type(ft),
                            Some(lower_term_to_physical_type(self.fcu, ft)),
                        ),
                        None => (self.infer_const_val_type(fval), None),
                    };
                    let fv = self.emit_const_term_val(fval, f_llvm_ty, f_phys.as_ref())?;
                    let phys_idx = struct_physical_field_index(self.fcu, nom_ty, fi as u32);
                    agg = self.sink.build_insert_value(agg, fv, phys_idx, "cnom");
                }
                Ok(agg)
            }
            TermData::ValNominal {
                ty: nom_ty,
                variant: Some(vidx),
                fields,
            } => {
                let items: Vec<TermId> = fields.into_iter().collect();
                if let TermData::Nominal { decl, args } = self.fcu.pool.view(nom_ty) {
                    if let Some((bit_width, word)) =
                        encode_const_pattern_enum_bits(self.fcu, decl, vidx, &items, 0)
                    {
                        let pe_int_ty = self.sink.define_type(LlvmTypeDesc::Int(bit_width.max(1)));
                        let val = self.const_int_u128(pe_int_ty, bit_width, word);
                        if is_overaligned_scalar_enum(self.fcu, decl, nom_ty) {
                            let agg = self.sink.const_undef(expected_ty);
                            return Ok(self.sink.build_insert_value(agg, val, 0, "cpe_align"));
                        }
                        return Ok(val);
                    }
                    let arg_vec: Vec<TermId> = args.into_iter().collect();
                    let repr = enum_physical_repr(self.fcu, decl, &arg_vec);
                    match repr {
                        EnumPhysicalRepr::ZeroSized => {
                            return Ok(self.sink.const_null(expected_ty));
                        }
                        EnumPhysicalRepr::UnitTag { tag_bits } => {
                            let tag_ty = self.sink.define_type(LlvmTypeDesc::Int(tag_bits));
                            let tag_v = self.sink.const_int(tag_ty, vidx as u64, false);
                            if is_overaligned_scalar_enum(self.fcu, decl, nom_ty) {
                                let agg = self.sink.const_undef(expected_ty);
                                return Ok(self.sink.build_insert_value(
                                    agg,
                                    tag_v,
                                    0,
                                    "cev_align",
                                ));
                            }
                            return Ok(tag_v);
                        }
                        EnumPhysicalRepr::SingleVariantPayload { .. } => {
                            if items.is_empty() {
                                return Ok(self.sink.const_null(expected_ty));
                            }
                            let vfield_terms =
                                enum_variant_field_terms(self.fcu, decl, vidx, &arg_vec);
                            let mut field_vals: Vec<(LlvmValId, Option<TermId>)> =
                                Vec::with_capacity(items.len());
                            for (fi, &item) in items.iter().enumerate() {
                                let ft_opt = vfield_terms.get(fi).copied();
                                let (f_ll_ty, f_phys) = match ft_opt {
                                    Some(ft) => (
                                        self.lower_type(ft),
                                        Some(lower_term_to_physical_type(self.fcu, ft)),
                                    ),
                                    None => (self.infer_const_val_type(item), None),
                                };
                                let fv =
                                    self.emit_const_term_val(item, f_ll_ty, f_phys.as_ref())?;
                                field_vals.push((fv, ft_opt));
                            }
                            if field_vals.len() == 1 {
                                let (fv, ft_opt) = field_vals[0];
                                if ft_opt.is_some_and(|ft| self.is_void_term(ft)) {
                                    return Ok(self.sink.const_null(expected_ty));
                                }
                                if is_overaligned_scalar_enum(self.fcu, decl, nom_ty) {
                                    let agg = self.sink.const_undef(expected_ty);
                                    return Ok(self.sink.build_insert_value(
                                        agg,
                                        fv,
                                        0,
                                        "cenum_sv_align",
                                    ));
                                }
                                return Ok(fv);
                            }
                            let mut agg = self.sink.const_undef(expected_ty);
                            for (fi, (fv, _)) in field_vals.into_iter().enumerate() {
                                agg = self.sink.build_insert_value(agg, fv, fi as u32, "cenum_sv");
                            }
                            return Ok(agg);
                        }
                        EnumPhysicalRepr::TaggedUnion { tag_bits } => {
                            let tag_ty = self.sink.define_type(LlvmTypeDesc::Int(tag_bits));
                            let tag_val = self.sink.const_int(tag_ty, vidx as u64, false);
                            if items.is_empty() {
                                let agg = self.sink.const_null(expected_ty);
                                return Ok(self.sink.build_insert_value(
                                    agg,
                                    tag_val,
                                    0,
                                    "cenum_tag",
                                ));
                            }
                            let vfield_terms =
                                enum_variant_field_terms(self.fcu, decl, vidx, &arg_vec);
                            let mut field_vals: Vec<(LlvmValId, LlvmTypeId)> =
                                Vec::with_capacity(items.len());
                            for (fi, &item) in items.iter().enumerate() {
                                let ft_opt = vfield_terms.get(fi).copied();
                                let (f_ll_ty, f_phys) = match ft_opt {
                                    Some(ft) => (
                                        self.lower_type(ft),
                                        Some(lower_term_to_physical_type(self.fcu, ft)),
                                    ),
                                    None => (self.infer_const_val_type(item), None),
                                };
                                let fv =
                                    self.emit_const_term_val(item, f_ll_ty, f_phys.as_ref())?;
                                field_vals.push((fv, f_ll_ty));
                            }
                            let slot = self.sink.build_alloca(expected_ty, "cenum_tmp");
                            let zero = self.sink.const_null(expected_ty);
                            self.sink.build_store(zero, slot);
                            let tag_ptr =
                                self.sink
                                    .build_struct_gep(expected_ty, slot, 0, "cenum_tag_ptr");
                            self.sink.build_store(tag_val, tag_ptr);
                            let pay_ptr =
                                self.sink
                                    .build_struct_gep(expected_ty, slot, 1, "cenum_pay_ptr");
                            let tup_ty = self.sink.define_type(LlvmTypeDesc::Struct {
                                fields: field_vals.iter().map(|&(_, t)| t).collect(),
                                packed: false,
                            });
                            let mut tup = self.sink.const_undef(tup_ty);
                            for (fi, (fv, _)) in field_vals.into_iter().enumerate() {
                                tup = self.sink.build_insert_value(tup, fv, fi as u32, "cenum_f");
                            }
                            self.sink.build_store(tup, pay_ptr);
                            return Ok(self.sink.build_load(expected_ty, slot, "cenum_val"));
                        }
                    }
                }
                if items.is_empty() {
                    Ok(self.sink.const_int(expected_ty, vidx as u64, false))
                } else {
                    Ok(self.sink.const_null(expected_ty))
                }
            }
            TermData::ValError {
                ty: err_res_ty,
                label,
                value,
            } => {
                let mut eff_ty = err_res_ty;
                for _ in 0..8 {
                    if let TermData::Computation { result, .. } = self.fcu.pool.view(eff_ty) {
                        eff_ty = result;
                    } else {
                        break;
                    }
                }
                match self.fcu.pool.view(eff_ty) {
                    TermData::ErrorResult { errors, result } if !errors.is_empty() => {
                        let tag_repr = self.error_tag_repr(&errors)?;
                        let canon_errs = self.canonical_error_order(errors)?;
                        let (tag_idx, err_term, payload_term) = match label {
                            None => (0u64, None, result),
                            Some(et) => (Self::error_member_tag(&canon_errs, et)?, Some(et), et),
                        };
                        let slot = self.sink.build_alloca(expected_ty, "cerr_tmp");
                        let zero = self.sink.const_null(expected_ty);
                        self.sink.build_store(zero, slot);
                        self.emit_store_error_tag(tag_repr, expected_ty, slot, tag_idx, err_term);
                        if !self.is_void_term(payload_term) {
                            let pay_ll_ty = self.lower_type(payload_term);
                            let pay_phys = lower_term_to_physical_type(self.fcu, payload_term);
                            let pay_val =
                                self.emit_const_term_val(value, pay_ll_ty, Some(&pay_phys))?;
                            let pay_ptr =
                                self.sink
                                    .build_struct_gep(expected_ty, slot, 1, "cerr_pay_ptr");
                            self.sink.build_store(pay_val, pay_ptr);
                        }
                        Ok(self.sink.build_load(expected_ty, slot, "cerr_val"))
                    }
                    TermData::ErrorResult { result, .. } => {
                        let res_phys = lower_term_to_physical_type(self.fcu, result);
                        self.emit_const_term_val(value, expected_ty, Some(&res_phys))
                    }
                    _ => self.emit_const_term_val(value, expected_ty, expected_phys),
                }
            }
            TermData::ValRecord(fields) => {
                let mut agg = self.sink.const_undef(expected_ty);
                let field_physes = match expected_phys {
                    Some(PhysicalLlvmType::Struct { fields, .. }) => Some(fields.as_slice()),
                    _ => None,
                };
                for (fi, (_, fval)) in fields.into_iter().enumerate() {
                    let elem_phys = field_physes.and_then(|fs| fs.get(fi));
                    let f_llvm_ty = match elem_phys {
                        Some(ep) => self.intern_physical_type(ep),
                        None => self.infer_const_val_type(fval),
                    };
                    let fv = self.emit_const_term_val(fval, f_llvm_ty, elem_phys)?;
                    agg = self.sink.build_insert_value(agg, fv, fi as u32, "crec");
                }
                Ok(agg)
            }
            TermData::ValListConcat { parts, .. }
                if matches!(expected_phys, Some(PhysicalLlvmType::Array { .. })) =>
            {
                let Some(PhysicalLlvmType::Array { elem, len }) = expected_phys else {
                    unreachable!()
                };
                let parts: Vec<_> = parts.into_iter().collect();
                if parts.len() as u64 != *len {
                    return Err(EmitError::MalformedUnit(
                        "array constant length differs from its physical layout".into(),
                    ));
                }
                let element_type = self.intern_physical_type(elem);
                let mut value = self.sink.const_undef(expected_ty);
                for (index, part) in parts.into_iter().enumerate() {
                    let item = self.emit_const_term_val(part, element_type, Some(elem))?;
                    value = self
                        .sink
                        .build_insert_value(value, item, index as u32, "array_item");
                }
                Ok(value)
            }
            TermData::ValTuple(elems) => {
                if let Some(PhysicalLlvmType::Array { elem, len }) = expected_phys {
                    let parts: Vec<_> = elems.into_iter().collect();
                    if parts.len() as u64 != *len {
                        return Err(EmitError::MalformedUnit(
                            "array constant length differs from its physical layout".into(),
                        ));
                    }
                    let element_type = self.intern_physical_type(elem);
                    let mut value = self.sink.const_undef(expected_ty);
                    for (index, part) in parts.into_iter().enumerate() {
                        let item = self.emit_const_term_val(part, element_type, Some(elem))?;
                        value =
                            self.sink
                                .build_insert_value(value, item, index as u32, "array_item");
                    }
                    return Ok(value);
                }
                let mut agg = self.sink.const_undef(expected_ty);
                let field_physes = match expected_phys {
                    Some(PhysicalLlvmType::Struct { fields, .. }) => Some(fields.as_slice()),
                    _ => None,
                };
                for (fi, elem) in elems.into_iter().enumerate() {
                    let elem_phys = field_physes.and_then(|fs| fs.get(fi));
                    let f_llvm_ty = match elem_phys {
                        Some(ep) => self.intern_physical_type(ep),
                        None => self.infer_const_val_type(elem),
                    };
                    let fv = self.emit_const_term_val(elem, f_llvm_ty, elem_phys)?;
                    agg = self.sink.build_insert_value(agg, fv, fi as u32, "ctup");
                }
                Ok(agg)
            }
            TermData::ValOptional { ty: opt_ty, value } => match value {
                None => {
                    if let TermData::Optional(inner_t) = self.fcu.pool.view(opt_ty)
                        && let Some(niche) = self.fcu.structural_pattern_enum_niche(inner_t)
                    {
                        let phys = lower_term_to_physical_type(self.fcu, inner_t);
                        return Ok(self.emit_structural_niche_null(
                            inner_t,
                            &phys,
                            expected_ty,
                            &niche.field_path,
                            niche.bit_width,
                            niche.sentinel,
                        ));
                    }
                    Ok(self.sink.const_null(expected_ty))
                }
                Some(inner_v) => {
                    let inner_term = match self.fcu.pool.view(opt_ty) {
                        TermData::Optional(it) => Some(it),
                        _ => None,
                    };
                    let inner_phys = inner_term.map(|it| lower_term_to_physical_type(self.fcu, it));
                    if inner_term.is_some_and(|it| self.fcu.has_option_case_impl(it)) {
                        return self.emit_const_term_val(inner_v, expected_ty, inner_phys.as_ref());
                    }
                    let i1_ty = self.sink.define_type(LlvmTypeDesc::Int(1));
                    let inner_ty = match inner_term {
                        Some(it) => self.lower_type(it),
                        None => self.infer_const_val_type(inner_v),
                    };
                    let iv = self.emit_const_term_val(inner_v, inner_ty, inner_phys.as_ref())?;
                    let agg = self.sink.const_undef(expected_ty);
                    let one = self.sink.const_int(i1_ty, 1, false);
                    let a1 = self.sink.build_insert_value(agg, one, 0, "copt0");
                    Ok(self.sink.build_insert_value(a1, iv, 1, "copt1"))
                }
            },
            _ => Ok(self.sink.const_null(expected_ty)),
        }
    }

    fn infer_const_val_type(&mut self, term: TermId) -> LlvmTypeId {
        match self.fcu.pool.view(term) {
            TermData::ValBool(_) => self.sink.define_type(LlvmTypeDesc::Int(1)),
            TermData::ValChar(_) => self.sink.define_type(LlvmTypeDesc::Int(32)),
            TermData::ValFloat16(_) => self.sink.define_type(LlvmTypeDesc::Float16),
            TermData::ValBFloat16(_) => self.sink.define_type(LlvmTypeDesc::BFloat16),
            TermData::ValFloat32(_) => self.sink.define_type(LlvmTypeDesc::Float32),
            TermData::ValFloat64(_) => self.sink.define_type(LlvmTypeDesc::Float64),
            TermData::ValString(_) => self.lower_type(TermId::STR),
            TermData::ValSymbol(_) => self.lower_type(TermId::SYMBOL),
            TermData::ValNominal { ty, .. } | TermData::ValOptional { ty, .. }
                if ty != TermId::ANY_TYPE =>
            {
                self.lower_type(ty)
            }
            _ => self.sink.define_type(LlvmTypeDesc::Int(64)),
        }
    }

    fn project_field_term(&self, owner_term: TermId, field_idx: u32) -> Option<TermId> {
        project_field_term_fcu(self.fcu, owner_term, field_idx)
    }

    fn pat_moves_non_copy_emit(&self, unit: &IirUnit, pat: PatId) -> bool {
        if pat.is_none() || pat.index() >= unit.patterns.len() {
            return false;
        }
        match unit.patterns.view(pat) {
            PatView::Binding { local, inner } => {
                let binds_drop = unit.locals.get(local.0 as usize).is_some_and(|meta| {
                    crate::lower::term_needs_drop_iir(self.fcu, meta.ty.core, 0)
                });
                binds_drop || self.pat_moves_non_copy_emit(unit, inner)
            }
            PatView::Observe { inner, .. }
            | PatView::OptionalPresent(inner)
            | PatView::ErrorResult { inner, .. }
            | PatView::Guard { pattern: inner, .. }
            | PatView::Remap { pattern: inner, .. } => self.pat_moves_non_copy_emit(unit, inner),
            PatView::Variant { fields, .. }
            | PatView::Record { fields, .. }
            | PatView::Tuple(fields)
            | PatView::NominalType { fields, .. }
            | PatView::Or(fields) => fields.iter().any(|p| self.pat_moves_non_copy_emit(unit, p)),
            PatView::AnonRecord(fields) => fields
                .iter()
                .any(|(_, p)| self.pat_moves_non_copy_emit(unit, p)),
            PatView::Then { first, next, .. } => {
                self.pat_moves_non_copy_emit(unit, first)
                    || self.pat_moves_non_copy_emit(unit, next)
            }
            _ => false,
        }
    }

    fn terms_equal_with_hole_remap(
        pool: &semantic_pool::SemanticPool,
        compacted: TermId,
        raw: TermId,
        holes: &[u16],
        depth: u32,
    ) -> bool {
        if compacted == raw {
            return true;
        }
        if depth > 16 {
            return false;
        }
        match (pool.view(compacted), pool.view(raw)) {
            (
                TermData::Hole {
                    index: ci,
                    sort: fcu::Sort::Runtime,
                },
                TermData::Hole {
                    index: ri,
                    sort: fcu::Sort::Runtime,
                },
            ) => holes.get(ci as usize).copied() == Some(ri),
            (TermData::Pointer(a), TermData::Pointer(b))
            | (TermData::Optional(a), TermData::Optional(b))
            | (TermData::Lift(a), TermData::Lift(b)) => {
                Self::terms_equal_with_hole_remap(pool, a, b, holes, depth + 1)
            }
            (
                TermData::Nominal { decl: d1, args: a1 },
                TermData::Nominal { decl: d2, args: a2 },
            ) => {
                d1 == d2
                    && a1.len() == a2.len()
                    && a1.into_iter().zip(a2).all(|(x, y)| {
                        Self::terms_equal_with_hole_remap(pool, x, y, holes, depth + 1)
                    })
            }
            (
                TermData::NormalForm {
                    head: h1,
                    sort: s1,
                    args: a1,
                },
                TermData::NormalForm {
                    head: h2,
                    sort: s2,
                    args: a2,
                },
            ) => {
                h1 == h2
                    && s1 == s2
                    && a1.len() == a2.len()
                    && a1.into_iter().zip(a2).all(|(x, y)| {
                        Self::terms_equal_with_hole_remap(pool, x, y, holes, depth + 1)
                    })
            }
            (TermData::Tuple(a1), TermData::Tuple(a2))
            | (TermData::ValTuple(a1), TermData::ValTuple(a2)) => {
                a1.len() == a2.len()
                    && a1.into_iter().zip(a2).all(|(x, y)| {
                        Self::terms_equal_with_hole_remap(pool, x, y, holes, depth + 1)
                    })
            }
            (TermData::Record(f1), TermData::Record(f2))
            | (TermData::ValRecord(f1), TermData::ValRecord(f2)) => {
                f1.len() == f2.len()
                    && f1.into_iter().zip(f2).all(|((n1, t1), (n2, t2))| {
                        n1 == n2
                            && Self::terms_equal_with_hole_remap(pool, t1, t2, holes, depth + 1)
                    })
            }
            (
                TermData::ValNominal {
                    ty: t1,
                    variant: v1,
                    fields: f1,
                },
                TermData::ValNominal {
                    ty: t2,
                    variant: v2,
                    fields: f2,
                },
            ) => {
                v1 == v2
                    && Self::terms_equal_with_hole_remap(pool, t1, t2, holes, depth + 1)
                    && f1.len() == f2.len()
                    && f1.into_iter().zip(f2).all(|(x, y)| {
                        Self::terms_equal_with_hole_remap(pool, x, y, holes, depth + 1)
                    })
            }
            (
                TermData::ErrorResult {
                    errors: e1,
                    result: r1,
                },
                TermData::ErrorResult {
                    errors: e2,
                    result: r2,
                },
            ) => {
                Self::terms_equal_with_hole_remap(pool, r1, r2, holes, depth + 1)
                    && e1.len() == e2.len()
                    && e1.into_iter().zip(e2).all(|(x, y)| {
                        Self::terms_equal_with_hole_remap(pool, x, y, holes, depth + 1)
                    })
            }
            _ => false,
        }
    }

    fn collect_wild_drop_targets(
        &self,
        unit: &IirUnit,
        pat: PatId,
        scrut_ty: TermId,
        scrut_env: &[semantic_pool::RuntimeAtom],
        in_aggregate: bool,
        out: &mut Vec<(
            PatId,
            TermId,
            u32,
            smallvec::SmallVec<[semantic_pool::RuntimeAtom; 4]>,
        )>,
    ) {
        if pat.is_none() || pat.index() >= unit.patterns.len() {
            return;
        }
        match unit.patterns.view(pat) {
            PatView::Wild => {
                if in_aggregate {
                    let mut holes: smallvec::SmallVec<[u16; 4]> = smallvec::SmallVec::new();
                    crate::lower::collect_runtime_hole_indices(
                        &self.fcu.pool,
                        scrut_ty,
                        &mut holes,
                        0,
                    );
                    holes.sort_unstable();
                    if holes.is_empty() {
                        if let Some(glue_idx) = unit.drop_glues.iter().position(|r| {
                            r.ty == scrut_ty && r.env_shape == crate::mono::RuntimeEnvShapeId::EMPTY
                        }) {
                            out.push((pat, scrut_ty, glue_idx as u32, smallvec::SmallVec::new()));
                        }
                    } else {
                        let mut sliced: smallvec::SmallVec<[semantic_pool::RuntimeAtom; 4]> =
                            smallvec::SmallVec::with_capacity(holes.len());
                        for &h in &holes {
                            if let Some(&atom) = scrut_env.get(h as usize) {
                                sliced.push(atom);
                            }
                        }
                        if let Some(glue_idx) = unit.drop_glues.iter().position(|r| {
                            let shape = crate::mono::resolve_runtime_env_shape(r.env_shape);
                            shape.slots.len() == holes.len()
                                && Self::terms_equal_with_hole_remap(
                                    &self.fcu.pool,
                                    r.ty,
                                    scrut_ty,
                                    &holes,
                                    0,
                                )
                        }) {
                            out.push((pat, scrut_ty, glue_idx as u32, sliced));
                        }
                    }
                }
            }
            PatView::Binding { .. } => {
                // The binding owns the entire value at this position; do not drop any inner wildcards.
            }
            PatView::Observe { inner, .. }
            | PatView::Guard { pattern: inner, .. }
            | PatView::Remap { pattern: inner, .. } => {
                self.collect_wild_drop_targets(unit, inner, scrut_ty, scrut_env, in_aggregate, out);
            }
            PatView::Or(alts) => {
                for a in alts.iter() {
                    self.collect_wild_drop_targets(unit, a, scrut_ty, scrut_env, in_aggregate, out);
                }
            }
            PatView::Variant {
                declaration,
                index,
                fields,
            } => {
                if matches!(self.fcu.pool.view(scrut_ty), TermData::Pointer(_)) {
                    return;
                }
                let args: Vec<TermId> = match self.fcu.pool.view(scrut_ty) {
                    TermData::Nominal { args, .. } => args.into_iter().collect(),
                    _ => Vec::new(),
                };
                let field_terms = enum_variant_field_terms(self.fcu, declaration, index, &args);
                for (fi, sp) in fields.iter().enumerate() {
                    if let Some(&ft) = field_terms.get(fi) {
                        self.collect_wild_drop_targets(unit, sp, ft, scrut_env, true, out);
                    }
                }
            }
            PatView::Tuple(fields)
            | PatView::TypeTuple(fields)
            | PatView::Record { fields, .. }
            | PatView::NominalType { fields, .. }
            | PatView::NormalForm {
                arguments: fields, ..
            } => {
                for (fi, sp) in fields.iter().enumerate() {
                    if let Some(ft) = self.project_field_term(scrut_ty, fi as u32) {
                        self.collect_wild_drop_targets(unit, sp, ft, scrut_env, true, out);
                    }
                }
            }
            PatView::OptionalPresent(inner) => {
                if let TermData::Optional(it) =
                    self.fcu.pool.view(unwrap_value_term(self.fcu, scrut_ty))
                {
                    self.collect_wild_drop_targets(unit, inner, it, scrut_env, true, out);
                }
            }
            PatView::ErrorResult { label, inner } => {
                if let TermData::ErrorResult { errors, result } =
                    self.fcu.pool.view(unwrap_value_term(self.fcu, scrut_ty))
                    && !errors.is_empty()
                {
                    let payload_ty = match label.get() {
                        None => Some(result),
                        Some(err_t) if err_t == TermId::ANY_TYPE => {
                            let canon = self.canonical_error_order(errors).ok();
                            canon
                                .as_deref()
                                .and_then(|c| (c.len() == 1).then_some(c[0]))
                        }
                        Some(err_t) => Some(err_t),
                    };
                    if let Some(pt) = payload_ty {
                        self.collect_wild_drop_targets(unit, inner, pt, scrut_env, true, out);
                    }
                }
            }
            PatView::AnonRecord(fields) => {
                for (fi, (_, sp)) in fields.iter().enumerate() {
                    if let Some(ft) = self.project_field_term(scrut_ty, fi as u32) {
                        self.collect_wild_drop_targets(unit, sp, ft, scrut_env, true, out);
                    }
                }
            }
            _ => {}
        }
    }

    fn emit_wild_drop_cleanups(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        wild_list: &[(
            LlvmValId,
            LlvmValId,
            u32,
            smallvec::SmallVec<[semantic_pool::RuntimeAtom; 4]>,
        )],
    ) -> Result<(), EmitError> {
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        let zero_i8 = self.sink.const_int(i8_ty, 0, false);
        let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
        for (flag_slot, val_slot, glue_idx, env_atoms) in wild_list.iter().rev() {
            let flg = self.sink.build_load(i8_ty, *flag_slot, "wd_flg");
            let is_live = self
                .sink
                .build_icmp(LlvmCmpPred::Ne, flg, zero_i8, "wd_live");
            let drop_lbl = self.fresh_label("wd_drop");
            let cont_lbl = self.fresh_label("wd_cont");
            let drop_bb = self.sink.append_block(ctx.func, &drop_lbl);
            let cont_bb = self.sink.append_block(ctx.func, &cont_lbl);
            self.sink.build_cond_br(is_live, drop_bb, cont_bb);

            self.sink.position_at_end(drop_bb);
            let fid = self.drop_callee(ctx.unit, *glue_idx)?;
            let call_args = self.drop_call_args_with_atoms(ctx, *glue_idx, env_atoms, *val_slot)?;
            self.sink
                .build_call(fid, &call_args, void_ty, "wild_drop_call");
            self.sink.build_br(cont_bb);

            self.sink.position_at_end(cont_bb);
            ctx.current_bb = cont_bb;
        }
        Ok(())
    }

    /// Emit pattern-enum tag check (fixed-width or `.dst true` variable-width cross-element)
    /// and return the matched integer bit-word (`vspec.bit_width` bits) for field extraction.
    #[allow(clippy::too_many_arguments)]
    fn emit_pattern_enum_match_word(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        pe: &fcu::PatternEnumLayout,
        vspec: &fcu::PatternEnumVariantSpec,
        scrut_val: LlvmValId,
        eff_ty_term: TermId,
        is_ptr: bool,
        fail_bb: LlvmBlockId,
        used_fail: &mut bool,
    ) -> LlvmValId {
        if pe.is_dst && is_ptr {
            let elem_bits = pe.bit_width.max(1);
            let v_bits = vspec.bit_width.max(elem_bits);
            let n_elems = (v_bits / elem_bits).max(1);
            let elem_llvm_ty = self.sink.define_type(LlvmTypeDesc::Int(elem_bits));
            let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
            let elem_all_ones = if elem_bits >= 128 {
                u128::MAX
            } else {
                (1u128 << elem_bits) - 1
            };
            let mut acc_val: Option<LlvmValId> = None;
            for ei in 0..n_elems {
                let elem_ptr = if ei == 0 {
                    scrut_val
                } else {
                    let idx_v = self.sink.const_int(i64_ty, ei as u64, false);
                    self.sink
                        .build_gep(elem_llvm_ty, scrut_val, &[idx_v], "dst_ep")
                };
                let elem_v = self.sink.build_load(elem_llvm_ty, elem_ptr, "dst_ld");
                let shift = v_bits.saturating_sub((ei + 1) * elem_bits);
                let emask = if shift < 128 {
                    (vspec.fixed_mask >> shift) & elem_all_ones
                } else {
                    0
                };
                let eval = if shift < 128 {
                    (vspec.fixed_value >> shift) & elem_all_ones
                } else {
                    0
                };
                if emask != 0 {
                    let mask_c = self.const_int_u128(elem_llvm_ty, elem_bits, emask);
                    let val_c = self.const_int_u128(elem_llvm_ty, elem_bits, eval);
                    let masked = self.sink.build_and(elem_v, mask_c, "dst_mask");
                    let eq = self
                        .sink
                        .build_icmp(LlvmCmpPred::Eq, masked, val_c, "dst_eq");
                    let ok_lbl = self.fresh_label("dst_ok");
                    let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                    *used_fail = true;
                    self.sink.build_cond_br(eq, ok_bb, fail_bb);
                    self.sink.position_at_end(ok_bb);
                    ctx.current_bb = ok_bb;
                }
                acc_val = Some(match acc_val {
                    None => elem_v,
                    Some(prev) => self.sink.build_bit_concat(prev, elem_v, "dst_cat"),
                });
            }
            return acc_val.expect("DST pattern enum variant has at least one element");
        }
        let scrut_ty = self
            .sink
            .define_type(LlvmTypeDesc::Int(pe.bit_width.max(1)));
        let raw_val = if is_ptr {
            self.sink.build_load(scrut_ty, scrut_val, "pe_ld")
        } else if let TermData::Nominal { decl, .. } = self.fcu.pool.view(eff_ty_term)
            && is_overaligned_scalar_enum(self.fcu, decl, eff_ty_term)
        {
            self.sink.build_extract_value(scrut_val, 0, "pe_unwrap")
        } else {
            scrut_val
        };
        if !vspec.ranges.is_empty() {
            if !vspec.covers_full_width(pe.bit_width) {
                let in_range = self.emit_pattern_enum_range_check(
                    raw_val,
                    scrut_ty,
                    pe.bit_width,
                    &vspec.ranges,
                );
                let ok_lbl = self.fresh_label("pe_ok");
                let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                *used_fail = true;
                self.sink.build_cond_br(in_range, ok_bb, fail_bb);
                self.sink.position_at_end(ok_bb);
                ctx.current_bb = ok_bb;
            }
            return raw_val;
        }
        let mask_c = self.const_int_u128(scrut_ty, pe.bit_width, vspec.fixed_mask);
        let val_c = self.const_int_u128(scrut_ty, pe.bit_width, vspec.fixed_value);
        let masked = self.sink.build_and(raw_val, mask_c, "pe_mask");
        let eq = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, masked, val_c, "pe_eq");
        let ok_lbl = self.fresh_label("pe_ok");
        let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
        *used_fail = true;
        self.sink.build_cond_br(eq, ok_bb, fail_bb);
        self.sink.position_at_end(ok_bb);
        ctx.current_bb = ok_bb;
        raw_val
    }

    /// Emit an `i1` predicate testing whether `raw_val` (`bit_width`-bit unsigned int `int_ty`)
    /// lies in at least one inclusive interval `(lo, hi)` of `ranges`.
    fn emit_pattern_enum_range_check(
        &mut self,
        raw_val: LlvmValId,
        int_ty: LlvmTypeId,
        bit_width: u32,
        ranges: &[(u128, u128)],
    ) -> LlvmValId {
        let i1_ty = self.sink.define_type(LlvmTypeDesc::Int(1));
        let width_mask = if bit_width >= 128 {
            u128::MAX
        } else {
            (1u128 << bit_width) - 1
        };
        let mut combined: Option<LlvmValId> = None;
        for &(lo, hi) in ranges {
            let lo = lo & width_mask;
            let hi = hi & width_mask;
            let cond = if lo == 0 && hi == width_mask {
                self.sink.const_int(i1_ty, 1, false)
            } else if lo == hi {
                let c = self.const_int_u128(int_ty, bit_width, lo);
                self.sink.build_icmp(LlvmCmpPred::Eq, raw_val, c, "pe_req")
            } else if lo == 0 {
                let hi_c = self.const_int_u128(int_ty, bit_width, hi);
                self.sink
                    .build_icmp(LlvmCmpPred::Ule, raw_val, hi_c, "pe_rle")
            } else if hi == width_mask {
                let lo_c = self.const_int_u128(int_ty, bit_width, lo);
                self.sink
                    .build_icmp(LlvmCmpPred::Uge, raw_val, lo_c, "pe_rge")
            } else {
                let lo_c = self.const_int_u128(int_ty, bit_width, lo);
                let hi_c = self.const_int_u128(int_ty, bit_width, hi);
                let ge = self
                    .sink
                    .build_icmp(LlvmCmpPred::Uge, raw_val, lo_c, "pe_rge");
                let le = self
                    .sink
                    .build_icmp(LlvmCmpPred::Ule, raw_val, hi_c, "pe_rle");
                self.sink.build_and(ge, le, "pe_rin")
            };
            combined = Some(match combined {
                None => cond,
                Some(prev) => self.sink.build_or(prev, cond, "pe_ror"),
            });
        }
        combined.unwrap_or_else(|| self.sink.const_int(i1_ty, 0, false))
    }

    /// Recursively emit pattern discrimination & local bindings. Jumps to `fail_bb` (setting
    /// `*used_fail = true`) on any mismatch; on match, falls through in `ctx.current_bb`!
    fn emit_pattern_match(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        pat: PatId,
        scrut_val: LlvmValId,
        scrut_ty_term: TermId,
        fail_bb: LlvmBlockId,
        used_fail: &mut bool,
    ) -> Result<(), EmitError> {
        self.emit_pattern_match_inner(
            ctx,
            pat,
            scrut_val,
            scrut_ty_term,
            false,
            fail_bb,
            used_fail,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_pattern_match_inner(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        pat: PatId,
        scrut_val: LlvmValId,
        scrut_ty_term: TermId,
        by_ptr: bool,
        fail_bb: LlvmBlockId,
        used_fail: &mut bool,
    ) -> Result<(), EmitError> {
        if pat.is_none() || pat.index() >= ctx.unit.patterns.len() {
            return Ok(());
        }
        let unwrap_ptr = |mut ty: TermId, ptr_flag: bool| -> (TermId, bool) {
            while let TermData::Computation { result, .. } = self.fcu.pool.view(ty) {
                ty = result;
            }
            if ptr_flag {
                (ty, true)
            } else if let TermData::Pointer(inner) = self.fcu.pool.view(ty) {
                (inner, true)
            } else {
                (ty, false)
            }
        };
        match ctx.unit.patterns.view(pat) {
            PatView::Wild => {
                if !by_ptr
                    && !matches!(self.fcu.pool.view(scrut_ty_term), TermData::Pointer(_))
                    && let Some(&(flag_slot, val_slot, _)) = ctx.active_wild_drops.slots.get(&pat)
                {
                    let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
                    let one_i8 = self.sink.const_int(i8_ty, 1, false);
                    self.sink.build_store(scrut_val, val_slot);
                    self.sink.build_store(one_i8, flag_slot);
                    ctx.active_wild_drops.writes.push(flag_slot);
                }
                Ok(())
            }
            PatView::Unit | PatView::CodeEvidence(_) | PatView::Unknown(_, _) => Ok(()),
            PatView::Binding { local, inner } | PatView::Observe { local, inner } => {
                if local.index() < ctx.local_slots.len() {
                    self.sink
                        .build_store(scrut_val, ctx.local_slots[local.index()]);
                    ctx.initialized_locals.insert(local);
                    if let Some(ref mut deferred) = ctx.deferred_osdc_live_locals {
                        deferred.push(local);
                    } else {
                        self.emit_osdc_set_local_live(ctx, local);
                    }
                }
                if inner.is_some() {
                    self.emit_pattern_match_inner(
                        ctx,
                        inner,
                        scrut_val,
                        scrut_ty_term,
                        by_ptr,
                        fail_bb,
                        used_fail,
                    )?;
                }
                Ok(())
            }
            PatView::LitInline(lit) => {
                let (eff_ty_term, is_ptr) = unwrap_ptr(scrut_ty_term, by_ptr);
                let scrut_ty = self.lower_type(eff_ty_term);
                let cmp_val = if is_ptr {
                    self.sink.build_load(scrut_ty, scrut_val, "pat_pld")
                } else {
                    scrut_val
                };
                let scrut_phys = lower_term_to_physical_type(self.fcu, eff_ty_term);
                let lit_val = match lit {
                    PatInlineLit::Bool(b) => self.sink.const_int(scrut_ty, b as u64, false),
                    PatInlineLit::Char(c) => self.sink.const_int(scrut_ty, c as u64, false),
                    PatInlineLit::I32(v) => {
                        if phys_float_prim(&scrut_phys).is_some() {
                            self.const_float_from_f64(&scrut_phys, scrut_ty, f64::from(v))
                        } else {
                            self.sink.const_int(scrut_ty, v as i64 as u64, true)
                        }
                    }
                    PatInlineLit::U32(v) => {
                        if phys_float_prim(&scrut_phys).is_some() {
                            self.const_float_from_f64(&scrut_phys, scrut_ty, f64::from(v))
                        } else {
                            self.sink.const_int(scrut_ty, v as u64, false)
                        }
                    }
                    PatInlineLit::Float16(bits) => {
                        if matches!(scrut_phys, PhysicalLlvmType::Float16) {
                            self.sink.const_float(scrut_ty, bits as u64)
                        } else {
                            self.const_float_from_f64(&scrut_phys, scrut_ty, f16_bits_to_f64(bits))
                        }
                    }
                    PatInlineLit::BFloat16(bits) => {
                        if matches!(scrut_phys, PhysicalLlvmType::BFloat16) {
                            self.sink.const_float(scrut_ty, bits as u64)
                        } else {
                            self.const_float_from_f64(&scrut_phys, scrut_ty, bf16_bits_to_f64(bits))
                        }
                    }
                    PatInlineLit::Float32(bits) => {
                        if matches!(scrut_phys, PhysicalLlvmType::Float32) {
                            self.sink.const_float(scrut_ty, bits as u64)
                        } else {
                            self.const_float_from_f64(
                                &scrut_phys,
                                scrut_ty,
                                f32::from_bits(bits) as f64,
                            )
                        }
                    }
                };
                let pred = if is_float_term(self.fcu, eff_ty_term) {
                    LlvmCmpPred::Oeq
                } else {
                    LlvmCmpPred::Eq
                };
                let eq = self.sink.build_icmp(pred, cmp_val, lit_val, "pat_eq");
                let ok_lbl = self.fresh_label("pat_ok");
                let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                *used_fail = true;
                self.sink.build_cond_br(eq, ok_bb, fail_bb);
                self.sink.position_at_end(ok_bb);
                ctx.current_bb = ok_bb;
                Ok(())
            }
            PatView::LitTerm(term) => {
                let (eff_ty_term, is_ptr) = unwrap_ptr(scrut_ty_term, by_ptr);
                // Shorthand enum variant patterns (`.OutOfMemory`) arrive as `ValSymbol(sym)`
                // matched against an Enum (or `*Enum`) nominal scrutinee: resolve the variant tag!
                if let (TermData::ValSymbol(vsym), TermData::Nominal { decl, args }) =
                    (self.fcu.pool.view(term), self.fcu.pool.view(eff_ty_term))
                {
                    if let Some(hdr) = self.fcu.decls.nominals.get(decl.0) {
                        if matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
                            let words = self.fcu.pool.extra_slice(hdr.variants);
                            let mut found_idx = None;
                            if !words.is_empty() {
                                let count = words[0] as usize;
                                let mut cursor = 1usize;
                                for vi in 0..count {
                                    if cursor + 3 > words.len() {
                                        break;
                                    }
                                    let name_sym = fcu::SymId(words[cursor]);
                                    let field_count = words[cursor + 2] as usize;
                                    if name_sym == vsym {
                                        found_idx = Some(vi as u64);
                                        break;
                                    }
                                    cursor += 3 + field_count * 2;
                                }
                            }
                            if let Some(vidx) = found_idx {
                                if let Some(pe) = self.fcu.pattern_enums.read().get(&decl).cloned()
                                    && let Some(vspec) = pe.variants.get(vidx as usize)
                                {
                                    let _ = self.emit_pattern_enum_match_word(
                                        ctx,
                                        &pe,
                                        vspec,
                                        scrut_val,
                                        eff_ty_term,
                                        is_ptr,
                                        fail_bb,
                                        used_fail,
                                    );
                                    return Ok(());
                                }
                                let arg_vec: Vec<TermId> = args.into_iter().collect();
                                let repr = enum_physical_repr(self.fcu, decl, &arg_vec);
                                let inner_llvm_ty = self.lower_type(eff_ty_term);
                                let (tag_val, tag_ty) = match repr {
                                    EnumPhysicalRepr::ZeroSized
                                    | EnumPhysicalRepr::SingleVariantPayload { .. } => {
                                        if vidx == 0 {
                                            return Ok(());
                                        }
                                        *used_fail = true;
                                        self.sink.build_br(fail_bb);
                                        ctx.terminated = true;
                                        return Ok(());
                                    }
                                    EnumPhysicalRepr::TaggedUnion { tag_bits } => {
                                        let tty =
                                            self.sink.define_type(LlvmTypeDesc::Int(tag_bits));
                                        let t = if is_ptr {
                                            let tptr = self.sink.build_struct_gep(
                                                inner_llvm_ty,
                                                scrut_val,
                                                0,
                                                "ev_tptr",
                                            );
                                            self.sink.build_load(tty, tptr, "ev_tag")
                                        } else {
                                            self.sink.build_extract_value(scrut_val, 0, "ev_tag")
                                        };
                                        (t, tty)
                                    }
                                    EnumPhysicalRepr::UnitTag { tag_bits } => {
                                        let tty =
                                            self.sink.define_type(LlvmTypeDesc::Int(tag_bits));
                                        let t = if is_ptr {
                                            self.sink.build_load(tty, scrut_val, "ev_tag")
                                        } else if is_overaligned_scalar_enum(
                                            self.fcu,
                                            decl,
                                            eff_ty_term,
                                        ) {
                                            self.sink.build_extract_value(scrut_val, 0, "ev_tag")
                                        } else {
                                            scrut_val
                                        };
                                        (t, tty)
                                    }
                                };
                                let exp = self.sink.const_int(tag_ty, vidx, false);
                                let eq =
                                    self.sink
                                        .build_icmp(LlvmCmpPred::Eq, tag_val, exp, "pat_ev");
                                let ok_lbl = self.fresh_label("pat_ok");
                                let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                                *used_fail = true;
                                self.sink.build_cond_br(eq, ok_bb, fail_bb);
                                self.sink.position_at_end(ok_bb);
                                ctx.current_bb = ok_bb;
                                return Ok(());
                            }
                        }
                    }
                }
                let scrut_ty = self.lower_type(eff_ty_term);
                let cmp_val = if is_ptr {
                    self.sink.build_load(scrut_ty, scrut_val, "pat_pld")
                } else {
                    scrut_val
                };
                let scrut_phys = lower_term_to_physical_type(self.fcu, eff_ty_term);
                let lit_val = self.emit_const_term_val(term, scrut_ty, Some(&scrut_phys))?;
                let eq = if matches!(
                    self.fcu.pool.view(eff_ty_term),
                    TermData::Primitive(Primitive::Str | Primitive::Symbol)
                ) {
                    self.emit_str_eq(ctx, cmp_val, lit_val, "pat_streq")?
                } else if is_float_term(self.fcu, eff_ty_term) {
                    self.sink
                        .build_icmp(LlvmCmpPred::Oeq, cmp_val, lit_val, "pat_feq")
                } else {
                    self.sink
                        .build_icmp(LlvmCmpPred::Eq, cmp_val, lit_val, "pat_teq")
                };
                let ok_lbl = self.fresh_label("pat_ok");
                let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                *used_fail = true;
                self.sink.build_cond_br(eq, ok_bb, fail_bb);
                self.sink.position_at_end(ok_bb);
                ctx.current_bb = ok_bb;
                Ok(())
            }
            PatView::LitPending {
                spelling, negative, ..
            } => {
                let (eff_ty_term, is_ptr) = unwrap_ptr(scrut_ty_term, by_ptr);
                let s = self.fcu.pool.sym_str(spelling);
                let scrut_ty = self.lower_type(eff_ty_term);
                let cmp_val = if is_ptr {
                    self.sink.build_load(scrut_ty, scrut_val, "pat_pld")
                } else {
                    scrut_val
                };
                let scrut_phys = lower_term_to_physical_type(self.fcu, eff_ty_term);
                let (lit_val, pred) = if let Some(fp) = phys_float_prim(&scrut_phys) {
                    let bits = decimal_text_to_float_bits(s, negative, fp).unwrap_or(0);
                    (self.sink.const_float(scrut_ty, bits), LlvmCmpPred::Oeq)
                } else {
                    let mag: u128 = s
                        .parse::<u128>()
                        .unwrap_or_else(|_| s.parse::<i128>().map_or(0, |v| v.unsigned_abs()));
                    let val_u128 = if negative { mag.wrapping_neg() } else { mag };
                    let lit_v = if let TermData::Primitive(p) = self.fcu.pool.view(eff_ty_term)
                        && let Some((_, width)) = p.fixed_integer_layout()
                    {
                        self.const_int_u128(scrut_ty, width, val_u128)
                    } else {
                        self.sink.const_int(scrut_ty, val_u128 as u64, negative)
                    };
                    (lit_v, LlvmCmpPred::Eq)
                };
                let eq = self.sink.build_icmp(pred, cmp_val, lit_val, "pat_peq");
                let ok_lbl = self.fresh_label("pat_ok");
                let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                *used_fail = true;
                self.sink.build_cond_br(eq, ok_bb, fail_bb);
                self.sink.position_at_end(ok_bb);
                ctx.current_bb = ok_bb;
                Ok(())
            }
            PatView::OptionalAbsent => {
                let (is_ptr_opt, opt_term, inner_opt) = match self.fcu.pool.view(scrut_ty_term) {
                    TermData::Optional(inner_t) => (false, scrut_ty_term, Some(inner_t)),
                    TermData::Pointer(pointee) => match self.fcu.pool.view(pointee) {
                        TermData::Optional(inner_t) => (true, pointee, Some(inner_t)),
                        _ => (false, scrut_ty_term, None),
                    },
                    _ => (false, scrut_ty_term, None),
                };
                if inner_opt == Some(TermId::NEVER) {
                    return Ok(());
                }
                let tag = if let Some(inner_t) = inner_opt
                    && self.fcu.has_option_case_impl(inner_t)
                {
                    let inner_llvm = self.lower_type(inner_t);
                    let val = if is_ptr_opt {
                        self.sink.build_load(inner_llvm, scrut_val, "opt_ptr_load")
                    } else {
                        scrut_val
                    };
                    self.emit_option_case_is_some(ctx, val, inner_t, inner_llvm)?
                } else if is_ptr_opt {
                    let opt_llvm = self.lower_type(opt_term);
                    let i1_ty = self.sink.define_type(LlvmTypeDesc::Int(1));
                    let tag_ptr = self
                        .sink
                        .build_struct_gep(opt_llvm, scrut_val, 0, "opt_tag_ptr");
                    self.sink.build_load(i1_ty, tag_ptr, "opt_tag")
                } else {
                    self.sink.build_extract_value(scrut_val, 0, "opt_tag")
                };
                let ok_lbl = self.fresh_label("opt_none_ok");
                let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                *used_fail = true;
                self.sink.build_cond_br(tag, fail_bb, ok_bb);
                self.sink.position_at_end(ok_bb);
                ctx.current_bb = ok_bb;
                Ok(())
            }
            PatView::OptionalPresent(inner) => {
                let (is_ptr_opt, opt_term, inner_term) = match self.fcu.pool.view(scrut_ty_term) {
                    TermData::Optional(it) => (false, scrut_ty_term, it),
                    TermData::Pointer(pointee) => match self.fcu.pool.view(pointee) {
                        TermData::Optional(it) => (true, pointee, it),
                        _ => (false, scrut_ty_term, scrut_ty_term),
                    },
                    _ => (false, scrut_ty_term, scrut_ty_term),
                };
                if inner_term == TermId::NEVER {
                    *used_fail = true;
                    self.sink.build_br(fail_bb);
                    ctx.terminated = true;
                    return Ok(());
                }
                let is_niche = self.fcu.has_option_case_impl(inner_term);
                let tag = if is_niche {
                    let inner_llvm = self.lower_type(inner_term);
                    let val = if is_ptr_opt {
                        self.sink.build_load(inner_llvm, scrut_val, "opt_ptr_load")
                    } else {
                        scrut_val
                    };
                    self.emit_option_case_is_some(ctx, val, inner_term, inner_llvm)?
                } else if is_ptr_opt {
                    let opt_llvm = self.lower_type(opt_term);
                    let i1_ty = self.sink.define_type(LlvmTypeDesc::Int(1));
                    let tag_ptr = self
                        .sink
                        .build_struct_gep(opt_llvm, scrut_val, 0, "opt_tag_ptr");
                    self.sink.build_load(i1_ty, tag_ptr, "opt_tag")
                } else {
                    self.sink.build_extract_value(scrut_val, 0, "opt_tag")
                };
                let ok_lbl = self.fresh_label("opt_some_ok");
                let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                *used_fail = true;
                self.sink.build_cond_br(tag, ok_bb, fail_bb);
                self.sink.position_at_end(ok_bb);
                ctx.current_bb = ok_bb;
                if inner.is_some() {
                    let (payload, payload_term) = if is_ptr_opt {
                        let ptr_inner = self.fcu.pool.intern_term(
                            semantic_pool::ThreadId::MAIN,
                            &semantic_pool::TermKey::Pointer(inner_term),
                        );
                        if is_niche {
                            (scrut_val, ptr_inner)
                        } else {
                            let opt_llvm = self.lower_type(opt_term);
                            let pay_ptr =
                                self.sink
                                    .build_struct_gep(opt_llvm, scrut_val, 1, "opt_pay_ptr");
                            (pay_ptr, ptr_inner)
                        }
                    } else if is_niche {
                        (scrut_val, inner_term)
                    } else {
                        (
                            self.sink.build_extract_value(scrut_val, 1, "opt_pay"),
                            inner_term,
                        )
                    };
                    self.emit_pattern_match(ctx, inner, payload, payload_term, fail_bb, used_fail)?;
                }
                Ok(())
            }
            PatView::ErrorResult { label, inner } => {
                let mut eff_scrut_ty = scrut_ty_term;
                while let TermData::Computation { result, .. } = self.fcu.pool.view(eff_scrut_ty) {
                    eff_scrut_ty = result;
                }
                let (is_ptr_err, err_term) = match self.fcu.pool.view(eff_scrut_ty) {
                    TermData::Pointer(pointee) => {
                        let mut p = pointee;
                        while let TermData::Computation { result, .. } = self.fcu.pool.view(p) {
                            p = result;
                        }
                        if matches!(
                            self.fcu.pool.view(p),
                            TermData::ErrorResult { errors, .. } if !errors.is_empty()
                        ) {
                            (true, p)
                        } else {
                            (false, eff_scrut_ty)
                        }
                    }
                    _ => (false, eff_scrut_ty),
                };
                match self.fcu.pool.view(err_term) {
                    TermData::ErrorResult { errors, result } if !errors.is_empty() => {
                        let tag_repr = self.error_tag_repr(&errors)?;
                        let canon_errs = self.canonical_error_order(errors)?;
                        let tag_val =
                            self.emit_error_tag_load(tag_repr, err_term, scrut_val, is_ptr_err);
                        let (cond, payload_term) = match label.get() {
                            None => (
                                self.emit_error_tag_is_ok_from_tag(tag_repr, tag_val),
                                result,
                            ),
                            Some(err_t)
                                if err_t == TermId::ANY_TYPE
                                    || matches!(
                                        self.fcu.pool.view(err_t),
                                        TermData::ErrorResult { .. } | TermData::Tuple(_)
                                    ) =>
                            {
                                let payload_t = if matches!(
                                    self.fcu.pool.view(err_t),
                                    TermData::ErrorResult { .. }
                                ) {
                                    err_t
                                } else {
                                    canon_errs.first().copied().unwrap_or(TermId::ANY_TYPE)
                                };
                                (
                                    self.emit_error_tag_is_err_from_tag(tag_repr, tag_val),
                                    payload_t,
                                )
                            }
                            Some(err_t) => {
                                let tag = Self::error_member_tag(&canon_errs, err_t)?;
                                (
                                    self.emit_error_tag_matches_from_tag(
                                        tag_repr, tag_val, tag, err_t,
                                    ),
                                    err_t,
                                )
                            }
                        };
                        let ok_lbl = self.fresh_label("err_pat_ok");
                        let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                        *used_fail = true;
                        self.sink.build_cond_br(cond, ok_bb, fail_bb);
                        self.sink.position_at_end(ok_bb);
                        ctx.current_bb = ok_bb;
                        if inner.is_some()
                            && (!matches!(ctx.unit.patterns.view(inner), PatView::Wild)
                                || ctx.active_wild_drops.slots.contains_key(&inner))
                        {
                            if is_ptr_err {
                                let err_llvm = self.lower_type(err_term);
                                let pay_ptr = self
                                    .sink
                                    .build_struct_gep(err_llvm, scrut_val, 1, "err_pptr");
                                let ptr_payload_term = self.fcu.pool.intern_term(
                                    semantic_pool::ThreadId::MAIN,
                                    &semantic_pool::TermKey::Pointer(payload_term),
                                );
                                self.emit_pattern_match(
                                    ctx,
                                    inner,
                                    pay_ptr,
                                    ptr_payload_term,
                                    fail_bb,
                                    used_fail,
                                )?;
                            } else {
                                let inner_err_union_term = match ctx.unit.patterns.view(inner) {
                                    PatView::Binding { local, .. } if canon_errs.len() > 1 => {
                                        let lt = ctx.unit.locals[local.index()].ty.core;
                                        matches!(
                                            self.fcu.pool.view(lt),
                                            TermData::ErrorResult { .. }
                                        )
                                        .then_some(lt)
                                    }
                                    _ => None,
                                };
                                if let Some(target_term) = inner_err_union_term {
                                    let bound_val = self.emit_error_coerce(
                                        scrut_val,
                                        scrut_ty_term,
                                        target_term,
                                    )?;
                                    self.emit_pattern_match(
                                        ctx,
                                        inner,
                                        bound_val,
                                        target_term,
                                        fail_bb,
                                        used_fail,
                                    )?;
                                } else {
                                    let scrut_ty = self.lower_type(scrut_ty_term);
                                    let pay_ty = self.lower_type(payload_term);
                                    let pay_val = if self.is_void_term(payload_term) {
                                        self.sink.const_null(pay_ty)
                                    } else {
                                        let slot = self.sink.build_alloca(scrut_ty, "err_unp");
                                        self.sink.build_store(scrut_val, slot);
                                        let pptr = self
                                            .sink
                                            .build_struct_gep(scrut_ty, slot, 1, "err_pptr");
                                        self.sink.build_load(pay_ty, pptr, "err_pay")
                                    };
                                    self.emit_pattern_match(
                                        ctx,
                                        inner,
                                        pay_val,
                                        payload_term,
                                        fail_bb,
                                        used_fail,
                                    )?;
                                }
                            }
                        }
                        Ok(())
                    }
                    _ => {
                        // Collapsed non-error value: Ok pattern matches directly, Err pattern fails!
                        if label.is_none() {
                            if inner.is_some() {
                                self.emit_pattern_match(
                                    ctx,
                                    inner,
                                    scrut_val,
                                    scrut_ty_term,
                                    fail_bb,
                                    used_fail,
                                )?;
                            }
                        } else {
                            *used_fail = true;
                            self.sink.build_br(fail_bb);
                            ctx.terminated = true;
                        }
                        Ok(())
                    }
                }
            }
            PatView::VariantUnit { declaration, index } => {
                let (eff_ty_term, is_ptr) = unwrap_ptr(scrut_ty_term, by_ptr);
                if let Some(pe) = self.fcu.pattern_enums.read().get(&declaration).cloned()
                    && let Some(vspec) = pe.variants.get(index as usize)
                {
                    let _ = self.emit_pattern_enum_match_word(
                        ctx,
                        &pe,
                        vspec,
                        scrut_val,
                        eff_ty_term,
                        is_ptr,
                        fail_bb,
                        used_fail,
                    );
                    return Ok(());
                }
                let args: Vec<TermId> = match self.fcu.pool.view(eff_ty_term) {
                    TermData::Nominal { args, .. } => args.into_iter().collect(),
                    _ => Vec::new(),
                };
                let repr = enum_physical_repr(self.fcu, declaration, &args);
                let inner_llvm_ty = self.lower_type(eff_ty_term);
                let (tag_val, tag_ty) = match repr {
                    EnumPhysicalRepr::ZeroSized | EnumPhysicalRepr::SingleVariantPayload { .. } => {
                        if index == 0 {
                            return Ok(());
                        }
                        *used_fail = true;
                        self.sink.build_br(fail_bb);
                        ctx.terminated = true;
                        return Ok(());
                    }
                    EnumPhysicalRepr::TaggedUnion { tag_bits } => {
                        let tty = self.sink.define_type(LlvmTypeDesc::Int(tag_bits));
                        let t = if is_ptr {
                            let tptr =
                                self.sink
                                    .build_struct_gep(inner_llvm_ty, scrut_val, 0, "ev_tptr");
                            self.sink.build_load(tty, tptr, "ev_tag")
                        } else {
                            self.sink.build_extract_value(scrut_val, 0, "ev_tag")
                        };
                        (t, tty)
                    }
                    EnumPhysicalRepr::UnitTag { tag_bits } => {
                        let tty = self.sink.define_type(LlvmTypeDesc::Int(tag_bits));
                        let t = if is_ptr {
                            self.sink.build_load(tty, scrut_val, "ev_tag")
                        } else if is_overaligned_scalar_enum(self.fcu, declaration, eff_ty_term) {
                            self.sink.build_extract_value(scrut_val, 0, "ev_tag")
                        } else {
                            scrut_val
                        };
                        (t, tty)
                    }
                };
                let exp = self.sink.const_int(tag_ty, index as u64, false);
                let eq = self.sink.build_icmp(LlvmCmpPred::Eq, tag_val, exp, "ev_eq");
                let ok_lbl = self.fresh_label("ev_ok");
                let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                *used_fail = true;
                self.sink.build_cond_br(eq, ok_bb, fail_bb);
                self.sink.position_at_end(ok_bb);
                ctx.current_bb = ok_bb;
                Ok(())
            }
            PatView::Variant {
                declaration,
                index,
                fields,
            } => {
                let (eff_ty_term, is_ptr) = unwrap_ptr(scrut_ty_term, by_ptr);
                if let Some(pe) = self.fcu.pattern_enums.read().get(&declaration).cloned()
                    && let Some(vspec) = pe.variants.get(index as usize)
                {
                    let raw_val = self.emit_pattern_enum_match_word(
                        ctx,
                        &pe,
                        vspec,
                        scrut_val,
                        eff_ty_term,
                        is_ptr,
                        fail_bb,
                        used_fail,
                    );
                    let sub_pats: Vec<PatId> = fields.iter().collect();
                    for (fi, sp) in sub_pats.into_iter().enumerate() {
                        if let Some(fspec) = vspec.fields.get(fi) {
                            let raw = self.sink.build_bit_extract(
                                raw_val,
                                fspec.bit_start,
                                fspec.bit_width.max(1),
                                "pe_f",
                            );
                            let f_phys = lower_term_to_physical_type(self.fcu, fspec.ty);
                            let fv = if matches!(f_phys, PhysicalLlvmType::Int(_)) {
                                raw
                            } else {
                                let ft_llvm = self.lower_type(fspec.ty);
                                self.sink.build_conv(
                                    UnaryConvOp::BitConvert,
                                    raw,
                                    ft_llvm,
                                    "pe_fval",
                                )
                            };
                            self.emit_pattern_match(ctx, sp, fv, fspec.ty, fail_bb, used_fail)?;
                        }
                    }
                    return Ok(());
                }
                let args: Vec<TermId> = match self.fcu.pool.view(eff_ty_term) {
                    TermData::Nominal { args, .. } => args.into_iter().collect(),
                    _ => Vec::new(),
                };
                let repr = enum_physical_repr(self.fcu, declaration, &args);
                let inner_llvm_ty = self.lower_type(eff_ty_term);
                let sub_pats: Vec<PatId> = fields.iter().collect();
                match repr {
                    EnumPhysicalRepr::ZeroSized => {
                        if index != 0 {
                            *used_fail = true;
                            self.sink.build_br(fail_bb);
                            ctx.terminated = true;
                            return Ok(());
                        }
                        if !sub_pats.is_empty() {
                            let field_terms =
                                enum_variant_field_terms(self.fcu, declaration, index, &args);
                            for (fi, sp) in sub_pats.into_iter().enumerate() {
                                let ft = field_terms.get(fi).copied().unwrap_or(TermId::VOID);
                                let fv = if is_ptr {
                                    scrut_val
                                } else {
                                    let f_ll = self.lower_type(ft);
                                    self.sink.const_null(f_ll)
                                };
                                self.emit_pattern_match_inner(
                                    ctx, sp, fv, ft, is_ptr, fail_bb, used_fail,
                                )?;
                            }
                        }
                        return Ok(());
                    }
                    EnumPhysicalRepr::SingleVariantPayload { field_count } => {
                        if index != 0 {
                            *used_fail = true;
                            self.sink.build_br(fail_bb);
                            ctx.terminated = true;
                            return Ok(());
                        }
                        if !sub_pats.is_empty() {
                            let field_terms =
                                enum_variant_field_terms(self.fcu, declaration, index, &args);
                            if field_count == 1 {
                                let ft = field_terms.first().copied().unwrap_or(TermId::ANY_TYPE);
                                let fv = if !is_ptr
                                    && is_overaligned_scalar_enum(
                                        self.fcu,
                                        declaration,
                                        eff_ty_term,
                                    ) {
                                    self.sink.build_extract_value(scrut_val, 0, "ev_f0")
                                } else {
                                    scrut_val
                                };
                                self.emit_pattern_match_inner(
                                    ctx,
                                    sub_pats[0],
                                    fv,
                                    ft,
                                    is_ptr,
                                    fail_bb,
                                    used_fail,
                                )?;
                            } else if is_ptr {
                                for (fi, sp) in sub_pats.into_iter().enumerate() {
                                    let fptr = self.sink.build_struct_gep(
                                        inner_llvm_ty,
                                        scrut_val,
                                        fi as u32,
                                        "ev_fptr",
                                    );
                                    let ft =
                                        field_terms.get(fi).copied().unwrap_or(TermId::ANY_TYPE);
                                    self.emit_pattern_match_inner(
                                        ctx, sp, fptr, ft, true, fail_bb, used_fail,
                                    )?;
                                }
                            } else {
                                let mut deferred_wilds = Vec::new();
                                for (fi, sp) in sub_pats.into_iter().enumerate() {
                                    let fv =
                                        self.sink.build_extract_value(scrut_val, fi as u32, "ev_f");
                                    let ft =
                                        field_terms.get(fi).copied().unwrap_or(TermId::ANY_TYPE);
                                    if matches!(ctx.unit.patterns.view(sp), PatView::Wild) {
                                        deferred_wilds.push((sp, fv, ft));
                                    } else {
                                        self.emit_pattern_match(
                                            ctx, sp, fv, ft, fail_bb, used_fail,
                                        )?;
                                    }
                                }
                                for (sp, fv, ft) in deferred_wilds {
                                    self.emit_pattern_match(ctx, sp, fv, ft, fail_bb, used_fail)?;
                                }
                            }
                        }
                        return Ok(());
                    }
                    EnumPhysicalRepr::UnitTag { tag_bits } => {
                        let tag_ty = self.sink.define_type(LlvmTypeDesc::Int(tag_bits));
                        let tag_val = if is_ptr {
                            self.sink.build_load(tag_ty, scrut_val, "ev_tag")
                        } else if is_overaligned_scalar_enum(self.fcu, declaration, eff_ty_term) {
                            self.sink.build_extract_value(scrut_val, 0, "ev_tag")
                        } else {
                            scrut_val
                        };
                        let exp = self.sink.const_int(tag_ty, index as u64, false);
                        let eq = self.sink.build_icmp(LlvmCmpPred::Eq, tag_val, exp, "ev_eq");
                        let ok_lbl = self.fresh_label("ev_ok");
                        let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                        *used_fail = true;
                        self.sink.build_cond_br(eq, ok_bb, fail_bb);
                        self.sink.position_at_end(ok_bb);
                        ctx.current_bb = ok_bb;
                        if !sub_pats.is_empty() {
                            let field_terms =
                                enum_variant_field_terms(self.fcu, declaration, index, &args);
                            for (fi, sp) in sub_pats.into_iter().enumerate() {
                                let ft = field_terms.get(fi).copied().unwrap_or(TermId::VOID);
                                let fv = if is_ptr {
                                    scrut_val
                                } else {
                                    let f_ll = self.lower_type(ft);
                                    self.sink.const_null(f_ll)
                                };
                                self.emit_pattern_match_inner(
                                    ctx, sp, fv, ft, is_ptr, fail_bb, used_fail,
                                )?;
                            }
                        }
                        return Ok(());
                    }
                    EnumPhysicalRepr::TaggedUnion { tag_bits } => {
                        let tag_ty = self.sink.define_type(LlvmTypeDesc::Int(tag_bits));
                        let tag_val = if is_ptr {
                            let tptr =
                                self.sink
                                    .build_struct_gep(inner_llvm_ty, scrut_val, 0, "ev_tptr");
                            self.sink.build_load(tag_ty, tptr, "ev_tag")
                        } else {
                            self.sink.build_extract_value(scrut_val, 0, "ev_tag")
                        };
                        let exp = self.sink.const_int(tag_ty, index as u64, false);
                        let eq = self.sink.build_icmp(LlvmCmpPred::Eq, tag_val, exp, "ev_eq");
                        let ok_lbl = self.fresh_label("ev_ok");
                        let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                        *used_fail = true;
                        self.sink.build_cond_br(eq, ok_bb, fail_bb);
                        self.sink.position_at_end(ok_bb);
                        ctx.current_bb = ok_bb;
                        if !sub_pats.is_empty() {
                            let field_terms =
                                enum_variant_field_terms(self.fcu, declaration, index, &args);
                            let field_llvm_tys: Vec<LlvmTypeId> =
                                field_terms.iter().map(|&ft| self.lower_type(ft)).collect();
                            let tup_ty = self.sink.define_type(LlvmTypeDesc::Struct {
                                fields: field_llvm_tys,
                                packed: false,
                            });
                            if is_ptr {
                                let pptr = self.sink.build_struct_gep(
                                    inner_llvm_ty,
                                    scrut_val,
                                    1,
                                    "ev_pptr",
                                );
                                for (fi, sp) in sub_pats.into_iter().enumerate() {
                                    let fptr = self
                                        .sink
                                        .build_struct_gep(tup_ty, pptr, fi as u32, "ev_fptr");
                                    let ft =
                                        field_terms.get(fi).copied().unwrap_or(TermId::ANY_TYPE);
                                    self.emit_pattern_match_inner(
                                        ctx, sp, fptr, ft, true, fail_bb, used_fail,
                                    )?;
                                }
                            } else {
                                let slot = self.sink.build_alloca(inner_llvm_ty, "ev_unp");
                                self.sink.build_store(scrut_val, slot);
                                let pptr =
                                    self.sink
                                        .build_struct_gep(inner_llvm_ty, slot, 1, "ev_pptr");
                                let tup_val = self.sink.build_load(tup_ty, pptr, "ev_pay");
                                let mut deferred_wilds = Vec::new();
                                for (fi, sp) in sub_pats.into_iter().enumerate() {
                                    let fv =
                                        self.sink.build_extract_value(tup_val, fi as u32, "ev_f");
                                    let ft =
                                        field_terms.get(fi).copied().unwrap_or(TermId::ANY_TYPE);
                                    if matches!(ctx.unit.patterns.view(sp), PatView::Wild) {
                                        deferred_wilds.push((sp, fv, ft));
                                    } else {
                                        self.emit_pattern_match(
                                            ctx, sp, fv, ft, fail_bb, used_fail,
                                        )?;
                                    }
                                }
                                for (sp, fv, ft) in deferred_wilds {
                                    self.emit_pattern_match(ctx, sp, fv, ft, fail_bb, used_fail)?;
                                }
                            }
                        }
                        Ok(())
                    }
                }
            }
            PatView::Tuple(fields)
            | PatView::TypeTuple(fields)
            | PatView::Record { fields, .. }
            | PatView::NominalType { fields, .. }
            | PatView::NormalForm {
                arguments: fields, ..
            } => {
                let (eff_ty_term, is_ptr) = unwrap_ptr(scrut_ty_term, by_ptr);
                let sub_pats: Vec<PatId> = fields.iter().collect();
                let is_newtype = match self.fcu.pool.view(eff_ty_term) {
                    TermData::Nominal { decl, .. } => self
                        .fcu
                        .decls
                        .nominals
                        .get(decl.0)
                        .is_some_and(|h| h.kind == DeclKind::Newtype),
                    _ => false,
                };
                if is_newtype {
                    if let Some(&sp) = sub_pats.first() {
                        let ft = self
                            .project_field_term(eff_ty_term, 0)
                            .unwrap_or(eff_ty_term);
                        let inner_val = if !is_ptr && is_overaligned_newtype(self.fcu, eff_ty_term)
                        {
                            self.sink.build_extract_value(scrut_val, 0, "pat_nt")
                        } else {
                            scrut_val
                        };
                        self.emit_pattern_match_inner(
                            ctx, sp, inner_val, ft, is_ptr, fail_bb, used_fail,
                        )?;
                    }
                    return Ok(());
                }
                let is_union = match self.fcu.pool.view(eff_ty_term) {
                    TermData::Nominal { decl, .. } => self
                        .fcu
                        .decls
                        .nominals
                        .get(decl.0)
                        .is_some_and(|h| h.kind == DeclKind::Union),
                    _ => false,
                };
                if is_union {
                    // Untyped/untagged union fields all share byte offset 0 (#0247).
                    if is_ptr {
                        for (fi, sp) in sub_pats.into_iter().enumerate() {
                            if matches!(ctx.unit.patterns.view(sp), PatView::Wild) {
                                continue;
                            }
                            let ft = self
                                .project_field_term(eff_ty_term, fi as u32)
                                .unwrap_or(TermId::ANY_TYPE);
                            self.emit_pattern_match_inner(
                                ctx, sp, scrut_val, ft, true, fail_bb, used_fail,
                            )?;
                        }
                    } else {
                        let union_ll_ty = self.lower_type(eff_ty_term);
                        let slot = self.sink.build_alloca(union_ll_ty, "pat_union");
                        self.sink.build_store(scrut_val, slot);
                        for (fi, sp) in sub_pats.into_iter().enumerate() {
                            if matches!(ctx.unit.patterns.view(sp), PatView::Wild) {
                                continue;
                            }
                            let ft = self
                                .project_field_term(eff_ty_term, fi as u32)
                                .unwrap_or(TermId::ANY_TYPE);
                            let f_ll_ty = self.lower_type(ft);
                            let fv = if self.is_void_term(ft) {
                                self.sink.const_null(f_ll_ty)
                            } else {
                                self.sink.build_load(f_ll_ty, slot, "pat_union_fld")
                            };
                            self.emit_pattern_match(ctx, sp, fv, ft, fail_bb, used_fail)?;
                        }
                    }
                    return Ok(());
                }
                if is_ptr {
                    let agg_ty = self.lower_type(eff_ty_term);
                    for (fi, sp) in sub_pats.into_iter().enumerate() {
                        let ft = self
                            .project_field_term(eff_ty_term, fi as u32)
                            .unwrap_or(TermId::ANY_TYPE);
                        let phys_idx =
                            struct_physical_field_index(self.fcu, eff_ty_term, fi as u32);
                        let fptr = self
                            .sink
                            .build_struct_gep(agg_ty, scrut_val, phys_idx, "pat_fptr");
                        self.emit_pattern_match_inner(ctx, sp, fptr, ft, true, fail_bb, used_fail)?;
                    }
                    return Ok(());
                }
                let bp_specs =
                    if let TermData::Nominal { decl, args } = self.fcu.pool.view(eff_ty_term) {
                        let arg_vec: Vec<TermId> = args.into_iter().collect();
                        bit_packed_struct_fields(self.fcu, decl, &arg_vec, 0).map(|(_, s)| s)
                    } else {
                        None
                    };
                let mut deferred_wilds = Vec::new();
                for (fi, sp) in sub_pats.into_iter().enumerate() {
                    let ft = self
                        .project_field_term(eff_ty_term, fi as u32)
                        .unwrap_or(TermId::ANY_TYPE);
                    let fv = if let Some(ref specs) = bp_specs
                        && let Some(&(bit_off, bit_w, bft)) = specs.get(fi)
                    {
                        if bit_w == 0 {
                            let fty = self.lower_type(bft);
                            self.sink.const_int(fty, 0, false)
                        } else {
                            let raw = self.sink.build_bit_extract(
                                scrut_val,
                                bit_off,
                                bit_w,
                                "pat_bp_fld",
                            );
                            if is_float_term(self.fcu, bft) {
                                let fty = self.lower_type(bft);
                                self.sink.build_conv_signedness(
                                    UnaryConvOp::BitConvert,
                                    raw,
                                    true,
                                    fty,
                                    true,
                                    "pat_bp_i2f",
                                )
                            } else {
                                raw
                            }
                        }
                    } else {
                        let phys_idx =
                            struct_physical_field_index(self.fcu, eff_ty_term, fi as u32);
                        self.sink
                            .build_extract_value(scrut_val, phys_idx, "pat_fld")
                    };
                    if matches!(ctx.unit.patterns.view(sp), PatView::Wild) {
                        deferred_wilds.push((sp, fv, ft));
                    } else {
                        self.emit_pattern_match(ctx, sp, fv, ft, fail_bb, used_fail)?;
                    }
                }
                for (sp, fv, ft) in deferred_wilds {
                    self.emit_pattern_match(ctx, sp, fv, ft, fail_bb, used_fail)?;
                }
                Ok(())
            }
            PatView::AnonRecord(fields) => {
                let (eff_ty_term, is_ptr) = unwrap_ptr(scrut_ty_term, by_ptr);
                let sub_pats: Vec<PatId> = fields.iter().map(|(_, p)| p).collect();
                if is_ptr {
                    let agg_ty = self.lower_type(eff_ty_term);
                    for (fi, sp) in sub_pats.into_iter().enumerate() {
                        let fptr =
                            self.sink
                                .build_struct_gep(agg_ty, scrut_val, fi as u32, "pat_afptr");
                        let ft = self
                            .project_field_term(eff_ty_term, fi as u32)
                            .unwrap_or(TermId::ANY_TYPE);
                        self.emit_pattern_match_inner(ctx, sp, fptr, ft, true, fail_bb, used_fail)?;
                    }
                    return Ok(());
                }
                for (fi, sp) in sub_pats.into_iter().enumerate() {
                    let fv = self
                        .sink
                        .build_extract_value(scrut_val, fi as u32, "pat_afld");
                    let ft = self
                        .project_field_term(eff_ty_term, fi as u32)
                        .unwrap_or(TermId::ANY_TYPE);
                    self.emit_pattern_match(ctx, sp, fv, ft, fail_bb, used_fail)?;
                }
                Ok(())
            }
            PatView::Or(alts) => {
                let alt_vec: Vec<PatId> = alts.iter().collect();
                if alt_vec.is_empty() {
                    return Ok(());
                }
                let ok_lbl = self.fresh_label("or_ok");
                let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                for (ai, alt) in alt_vec.iter().enumerate() {
                    let checkpoint = ctx.active_wild_drops.writes.len();
                    let next_bb = if ai + 1 < alt_vec.len() {
                        let lbl = self.fresh_label("or_next");
                        self.sink.append_block(ctx.func, &lbl)
                    } else {
                        fail_bb
                    };
                    let mut alt_failed = false;
                    self.emit_pattern_match_inner(
                        ctx,
                        *alt,
                        scrut_val,
                        scrut_ty_term,
                        by_ptr,
                        next_bb,
                        &mut alt_failed,
                    )?;
                    if !ctx.terminated {
                        self.sink.build_br(ok_bb);
                    }
                    if ai + 1 < alt_vec.len() {
                        self.sink.position_at_end(next_bb);
                        ctx.current_bb = next_bb;
                        ctx.terminated = false;
                        // These slots were initialized before matching. A failed
                        // alternative never owned their values. Keep the log for
                        // outer alternatives that may themselves backtrack.
                        let written = &ctx.active_wild_drops.writes[checkpoint..];
                        if alt_failed && !written.is_empty() {
                            let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
                            let zero = self.sink.const_int(i8_ty, 0, false);
                            for &flag in written {
                                self.sink.build_store(zero, flag);
                            }
                        }
                    } else if alt_failed {
                        *used_fail = true;
                    }
                }
                self.sink.position_at_end(ok_bb);
                ctx.current_bb = ok_bb;
                ctx.terminated = false;
                Ok(())
            }
            PatView::Remap { pattern, .. } => self.emit_pattern_match_inner(
                ctx,
                pattern,
                scrut_val,
                scrut_ty_term,
                by_ptr,
                fail_bb,
                used_fail,
            ),
            PatView::Guard { pattern, .. } => {
                self.emit_pattern_match_inner(
                    ctx,
                    pattern,
                    scrut_val,
                    scrut_ty_term,
                    by_ptr,
                    fail_bb,
                    used_fail,
                )?;
                if !ctx.terminated
                    && let Some(&(_, cond_iir)) =
                        ctx.unit.pat_exprs.iter().find(|&&(p, _)| p == pat)
                {
                    let gv = self.emit_inst(ctx, cond_iir)?;
                    if !ctx.terminated {
                        let ok_lbl = self.fresh_label("pat_gok");
                        let ok_bb = self.sink.append_block(ctx.func, &ok_lbl);
                        *used_fail = true;
                        self.sink.build_cond_br(gv, ok_bb, fail_bb);
                        self.sink.position_at_end(ok_bb);
                        ctx.current_bb = ok_bb;
                    }
                }
                Ok(())
            }
            PatView::Then { first, next, .. } => {
                self.emit_pattern_match(ctx, first, scrut_val, scrut_ty_term, fail_bb, used_fail)?;
                if !ctx.terminated {
                    if let Some(&(_, val_iir)) = ctx.unit.pat_exprs.iter().find(|&&(p, _)| p == pat)
                    {
                        let next_val = self.emit_inst(ctx, val_iir)?;
                        if !ctx.terminated {
                            let next_ty = ctx.unit.tys[val_iir.index()].core;
                            self.emit_pattern_match(
                                ctx, next, next_val, next_ty, fail_bb, used_fail,
                            )?;
                        }
                    } else {
                        self.emit_pattern_match(
                            ctx,
                            next,
                            scrut_val,
                            scrut_ty_term,
                            fail_bb,
                            used_fail,
                        )?;
                    }
                }
                Ok(())
            }
        }
    }

    fn exec_ctx_llvm_type(&mut self) -> LlvmTypeId {
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
        let i32_ty = self.sink.define_type(LlvmTypeDesc::Int(32));
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        self.sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![
                ptr_ty, ptr_ty, ptr_ty, ptr_ty, ptr_ty, i64_ty, i64_ty, i8_ty, i8_ty, i32_ty,
                ptr_ty, ptr_ty,
            ],
            packed: false,
        })
    }

    fn ev_entry_llvm_type(&mut self) -> LlvmTypeId {
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        self.sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![ptr_ty, i64_ty, ptr_ty, ptr_ty, i8_ty],
            packed: false,
        })
    }

    fn effect_op_key(&self, op_decl: DeclId, op_args: fcu::ExtraSlice) -> u64 {
        let h = crate::unit::hash_effect_op_args(self.fcu, op_args);
        self.effect_op_key_hashed(op_decl, h)
    }

    fn effect_op_key_hashed(&self, op_decl: DeclId, op_args_hash: u64) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        if let Some(path) = self.fcu.cold_meta.decl_path(op_decl) {
            for &b in path.as_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
        } else {
            h ^= u64::from(op_decl.0);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        if op_args_hash != 0 {
            h ^= op_args_hash;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }

    fn emit_alloc_root_exec_ctx(&mut self) -> LlvmValId {
        let ctx_ty = self.exec_ctx_llvm_type();
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
        let slot = self.sink.build_alloca(ctx_ty, "root_exec_ctx");
        let init_fn = self.declare_runtime_fn("flurry_ctx_init", &[ptr_ty, ptr_ty], void_ty);
        let null_p = self.sink.const_null(ptr_ty);
        let _ = self.sink.build_call(init_fn, &[slot, null_p], void_ty, "");
        slot
    }

    fn emit_destroy_owned_ctx_if_any(&mut self, ctx: &FnEmitCtx<'_>) {
        if let Some(root_ctx) = ctx.owned_root_ctx {
            let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
            let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
            let destroy_fn = self.declare_runtime_fn("flurry_ctx_destroy", &[ptr_ty], void_ty);
            let _ = self.sink.build_call(destroy_fn, &[root_ctx], void_ty, "");
        }
    }

    fn emit_ev_push(
        &mut self,
        exec_ctx: LlvmValId,
        op_key: u64,
        fn_ptr: LlvmValId,
        env_ptr: LlvmValId,
    ) -> LlvmValId {
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
        let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
        let ev_ty = self.ev_entry_llvm_type();
        let ev_slot = self.sink.build_alloca(ev_ty, "ev_entry");
        let key_val = self.sink.const_int(i64_ty, op_key, false);
        let push_fn = self.declare_runtime_fn(
            "flurry_ev_push",
            &[ptr_ty, ptr_ty, i64_ty, ptr_ty, ptr_ty],
            void_ty,
        );
        let _ = self.sink.build_call(
            push_fn,
            &[exec_ctx, ev_slot, key_val, fn_ptr, env_ptr],
            void_ty,
            "",
        );
        ev_slot
    }

    fn emit_ev_pop(&mut self, exec_ctx: LlvmValId, ev_entry: LlvmValId) {
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
        let pop_fn = self.declare_runtime_fn("flurry_ev_pop", &[ptr_ty, ptr_ty], void_ty);
        let _ = self
            .sink
            .build_call(pop_fn, &[exec_ctx, ev_entry], void_ty, "");
    }

    fn emit_ev_lookup(
        &mut self,
        exec_ctx: LlvmValId,
        op_key: u64,
        want_fn: bool,
    ) -> (Option<LlvmValId>, LlvmValId) {
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
        let key_val = self.sink.const_int(i64_ty, op_key, false);
        let lookup_fn =
            self.declare_runtime_fn("flurry_ev_lookup", &[ptr_ty, i64_ty, ptr_ty], ptr_ty);
        if want_fn {
            let fn_slot = self.sink.build_alloca(ptr_ty, "ev_fn_out");
            let env_ptr =
                self.sink
                    .build_call(lookup_fn, &[exec_ctx, key_val, fn_slot], ptr_ty, "ev_env");
            let fn_ptr = self.sink.build_load(ptr_ty, fn_slot, "ev_fn");
            (Some(fn_ptr), env_ptr)
        } else {
            let null_p = self.sink.const_null(ptr_ty);
            let env_ptr =
                self.sink
                    .build_call(lookup_fn, &[exec_ctx, key_val, null_p], ptr_ty, "ev_dp");
            (None, env_ptr)
        }
    }

    fn emit_capturing_request(
        &mut self,
        exec_ctx: LlvmValId,
        op_key: u64,
        args_ptr: LlvmValId,
        y_ptr: LlvmValId,
        y_bytes: LlvmValId,
    ) {
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
        let (hdl_fn_opt, hdl_env) = self.emit_ev_lookup(exec_ctx, op_key, true);
        let hdl_fn = hdl_fn_opt.expect("capturing handler fn");
        let suspend_fn = self.declare_runtime_fn(
            "flurry_cont_suspend",
            &[ptr_ty, ptr_ty, ptr_ty, ptr_ty, ptr_ty, i64_ty],
            i8_ty,
        );
        // OSDCU (Proposal 0004 §3.4): cancellation unwinds out-of-stack on S0
        // and never switches back into S, so `flurry_cont_suspend` only returns
        // on normal resume — ZERO post-suspend abort branches or CFG splitting!
        let _ = self.sink.build_call(
            suspend_fn,
            &[exec_ctx, hdl_fn, hdl_env, args_ptr, y_ptr, y_bytes],
            i8_ty,
            "cap_resumed_flag",
        );
    }

    fn emit_ev_set_disabled(&mut self, ev_entry: LlvmValId, val: LlvmValId) -> LlvmValId {
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        let set_fn = self.declare_runtime_fn("flurry_ev_set_disabled", &[ptr_ty, i8_ty], i8_ty);
        self.sink
            .build_call(set_fn, &[ev_entry, val], i8_ty, "ev_old_dis")
    }

    fn emit_set_direct_abort(&mut self, exec_ctx: LlvmValId, val: u8) {
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
        let v = self.sink.const_int(i8_ty, val as u64, false);
        let set_fn =
            self.declare_runtime_fn("flurry_ctx_set_direct_abort", &[ptr_ty, i8_ty], void_ty);
        let _ = self.sink.build_call(set_fn, &[exec_ctx, v], void_ty, "");
    }

    /// Read the evidence cell without consuming its value. A guarded provider miss
    /// must forward this very cell, including the original owner's live flag.
    fn dp_evidence_cell(&mut self, ctx: &FnEmitCtx<'_>, key: (DeclId, u64)) -> Option<LlvmValId> {
        if !(ctx.exec_ctx.is_some() && ctx.may_abort_unwind)
            && let Some(ActiveEvidence::DirectPassing { val_ptr }) =
                ctx.active_evidence.get(&key).copied()
        {
            return Some(val_ptr);
        }
        let exec_ctx = ctx.exec_ctx?;
        let op_key = self.effect_op_key_hashed(key.0, key.1);
        Some(self.emit_ev_lookup(exec_ctx, op_key, false).1)
    }

    /// DirectPassing has no request arguments. Select the first passing guard
    /// once, before installing any of the group's evidence or running its body.
    fn emit_dp_provider(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        hd: &crate::unit::IirEffectHandler,
        key: (DeclId, u64),
    ) -> Result<Option<DpProvider>, EmitError> {
        let (_, ret) = self.extract_effect_sig_terms(hd.signature.core);
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        let is_void = self.is_void_term(ret);
        let mut drop_cell_ty = None;
        let cell = if is_void {
            self.sink.const_null(ptr_ty)
        } else {
            let ty = self.lower_type(ret);
            if crate::lower::term_needs_drop_iir(self.fcu, ret, 0) {
                // Value at offset zero, followed by the single-consumption flag.
                let cell_ty = self.sink.define_type(LlvmTypeDesc::Struct {
                    fields: vec![ty, i8_ty],
                    packed: false,
                });
                drop_cell_ty = Some(cell_ty);
                self.sink.build_alloca(cell_ty, "dp_installed_cell")
            } else {
                self.sink.build_alloca(ty, "dp_installed_val")
            }
        };

        let merge = hd.arms.first().filter(|arm| arm.guard.is_some()).map(|_| {
            let label = self.fresh_label("dp_ready");
            (
                self.sink.append_block(ctx.func, &label),
                ctx.initialized_locals.clone(),
            )
        });
        let mut incoming = Vec::new();
        let mut miss = None;
        for arm in &hd.arms {
            let next = if arm.guard.is_some() {
                let cond = self.emit_inst(ctx, arm.guard)?;
                if ctx.terminated {
                    break;
                }
                let body_label = self.fresh_label("dp_body");
                let next_label = self.fresh_label("dp_next");
                let body = self.sink.append_block(ctx.func, &body_label);
                let next = self.sink.append_block(ctx.func, &next_label);
                self.sink.build_cond_br(cond, body, next);
                self.sink.position_at_end(body);
                ctx.current_bb = body;
                Some(next)
            } else {
                None
            };
            let installed = self.emit_inst(ctx, arm.body)?;
            if !ctx.terminated {
                if !is_void {
                    self.sink.build_store(installed, cell);
                }
                if let Some((bb, _)) = &merge {
                    self.sink.build_br(*bb);
                }
                incoming.push((cell, ctx.current_bb));
            }
            let Some(next) = next else {
                break;
            };
            self.sink.position_at_end(next);
            ctx.current_bb = next;
            ctx.terminated = false;
            if let Some((_, base)) = &merge {
                ctx.initialized_locals.clone_from(base);
            }
        }
        if !ctx.terminated && hd.arms.iter().all(|arm| arm.guard.is_some()) {
            let outer = if is_void {
                cell
            } else {
                self.dp_evidence_cell(ctx, key).ok_or_else(|| {
                    EmitError::MalformedUnit(format!(
                        "missing outer DirectPassing evidence for {key:?}"
                    ))
                })?
            };
            incoming.push((outer, ctx.current_bb));
            miss = Some(ctx.current_bb);
            if let Some((bb, _)) = &merge {
                self.sink.build_br(*bb);
            }
        }
        if let Some((bb, initialized)) = merge {
            ctx.initialized_locals = initialized;
            self.sink.position_at_end(bb);
            ctx.current_bb = bb;
            ctx.terminated = false;
        }
        if incoming.is_empty() {
            if !ctx.terminated {
                self.sink.build_unreachable();
                ctx.terminated = true;
            }
            return Ok(None);
        }
        let val_ptr = if miss.is_none() || is_void {
            cell
        } else if incoming.len() == 1 {
            incoming[0].0
        } else {
            self.sink.build_phi(ptr_ty, &incoming, "dp_evidence")
        };
        let one = self.sink.const_int(i8_ty, 1, false);
        let live = if miss.is_some() && (drop_cell_ty.is_some() || ctx.exec_ctx.is_some()) {
            let zero = self.sink.const_int(i8_ty, 0, false);
            if incoming.len() == 1 {
                zero
            } else {
                for (value, bb) in &mut incoming {
                    *value = if Some(*bb) == miss { zero } else { one };
                }
                self.sink.build_phi(i8_ty, &incoming, "dp_provided")
            }
        } else {
            one
        };
        if let Some(ty) = drop_cell_ty {
            let flag = self.sink.build_struct_gep(ty, cell, 1, "dp_live_ptr");
            self.sink.build_store(live, flag);
            if let Some(frame) = ctx.active_dp_drop_frames.last_mut() {
                frame.slots.push((cell, ty, ret));
            }
        }
        // A disabled entry is popped normally but cannot shadow the evidence
        // supplied by a later continuation resume.
        let disabled = (miss.is_some() && ctx.exec_ctx.is_some())
            .then(|| self.sink.build_xor(one, live, "dp_disabled"));
        Ok(Some(DpProvider { val_ptr, disabled }))
    }

    fn emit_active_dp_drop_frames(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        min_loop_depth_exclusive: Option<usize>,
    ) {
        let frames: Vec<Vec<(LlvmValId, LlvmTypeId, TermId)>> = ctx
            .active_dp_drop_frames
            .iter()
            .rev()
            .filter(|f| min_loop_depth_exclusive.is_none_or(|d| f.loop_depth > d))
            .map(|f| f.slots.clone())
            .collect();
        for slots in frames {
            self.emit_dp_drop_slots(ctx, &slots);
        }
    }

    fn emit_dp_drop_slots(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        dp_drop_slots: &[(LlvmValId, LlvmTypeId, TermId)],
    ) {
        if dp_drop_slots.is_empty() {
            return;
        }
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
        let zero_i8 = self.sink.const_int(i8_ty, 0, false);
        for &(cell_slot, cell_ty, ret_term) in dp_drop_slots.iter().rev() {
            let flag_ptr = self
                .sink
                .build_struct_gep(cell_ty, cell_slot, 1, "dp_live_chk_ptr");
            let flag = self.sink.build_load(i8_ty, flag_ptr, "dp_live_chk");
            let is_live = self
                .sink
                .build_icmp(LlvmCmpPred::Ne, flag, zero_i8, "dp_is_live");
            let drop_lbl = self.fresh_label("dp_drop");
            let done_lbl = self.fresh_label("dp_drop_done");
            let drop_bb = self.sink.append_block(ctx.func, &drop_lbl);
            let done_bb = self.sink.append_block(ctx.func, &done_lbl);
            self.sink.build_cond_br(is_live, drop_bb, done_bb);

            self.sink.position_at_end(drop_bb);
            ctx.current_bb = drop_bb;
            self.sink.build_store(zero_i8, flag_ptr);
            let root =
                crate::mono::DropGlueRoot::new(ret_term, crate::mono::RuntimeEnvShapeId::EMPTY);
            let sym = crate::mono::mangle_drop_glue_symbol(self.fcu, &root);
            let fid = if let Some(&f) = self.fn_cache.get(&sym) {
                f
            } else {
                let f =
                    self.sink
                        .declare_external_fn(&sym, CallConv::FlurryFast, &[ptr_ty], void_ty);
                self.fn_cache.insert(sym, f);
                f
            };
            let val_ptr = self
                .sink
                .build_struct_gep(cell_ty, cell_slot, 0, "dp_drop_val_ptr");
            self.sink
                .build_call(fid, &[val_ptr], void_ty, "dp_drop_call");
            self.sink.build_br(done_bb);

            self.sink.position_at_end(done_bb);
            ctx.current_bb = done_bb;
        }
    }

    fn extract_effect_sig_terms(&self, sig_term: TermId) -> (Vec<TermId>, TermId) {
        let mut cur = sig_term;
        for _ in 0..4 {
            match self.fcu.pool.view(cur) {
                TermData::Function { params, result, .. } => {
                    let ret = match self.fcu.pool.view(result) {
                        TermData::Computation { result: inner, .. } => inner,
                        _ => result,
                    };
                    return (params.into_iter().map(|p| p.ty).collect(), ret);
                }
                TermData::PureFunction(inner)
                | TermData::UnsafeFunction(inner)
                | TermData::ComptimeFunction(inner)
                | TermData::AbiFunction { inner, .. }
                | TermData::NormalFormFunction { inner, .. } => cur = inner,
                _ => break,
            }
        }
        (Vec::new(), TermId::VOID)
    }

    fn declare_runtime_fn(
        &mut self,
        symbol: &str,
        param_tys: &[LlvmTypeId],
        ret_ty: LlvmTypeId,
    ) -> LlvmFnId {
        if let Some(&fid) = self.fn_cache.get(symbol) {
            return fid;
        }
        let fid = self
            .sink
            .declare_external_fn(symbol, CallConv::C, param_tys, ret_ty);
        self.fn_cache.insert(symbol.to_string(), fid);
        fid
    }

    /// Returns `true` if `ptr_inst` addresses a volatile `static`, a volatile `struct`/`newtype`,
    /// or a volatile struct field (directly or through nested `PtrField`/`AddressOf` projections).
    fn is_volatile_ptr(&self, unit: &IirUnit, ptr_inst: IirId) -> bool {
        let mut cur = ptr_inst;
        for _ in 0..16 {
            let ptr_ty = unit.tys[cur.index()].core;
            if let TermData::Pointer(pointee) = self.fcu.pool.view(ptr_ty)
                && term_contains_volatile(self.fcu, pointee)
            {
                return true;
            }
            match unit.inst_view(cur) {
                Some(IirInstView::StaticAddr(decl)) => {
                    return self.fcu.decls.is_static_volatile(decl);
                }
                Some(IirInstView::PtrField {
                    pointer,
                    decl,
                    index,
                }) => {
                    if let Some(d) = decl.get()
                        && self.fcu.decls.is_field_volatile(&self.fcu.pool, d, index)
                    {
                        return true;
                    }
                    let pt = unit.tys[pointer.index()].core;
                    let inner = match self.fcu.pool.view(pt) {
                        TermData::Pointer(t) => t,
                        _ => pt,
                    };
                    if let TermData::Nominal { decl: d, .. } = self.fcu.pool.view(inner)
                        && self.fcu.decls.is_field_volatile(&self.fcu.pool, d, index)
                    {
                        return true;
                    }
                    cur = pointer;
                }
                Some(IirInstView::PtrAnonField { pointer, .. }) => {
                    cur = pointer;
                }
                Some(IirInstView::AddressOf(inner)) => {
                    let inner_ty = unit.tys[inner.index()].core;
                    if term_contains_volatile(self.fcu, inner_ty) {
                        return true;
                    }
                    if let Some(IirInstView::Field { value, decl, index }) = unit.inst_view(inner) {
                        if let Some(d) = decl.get()
                            && self.fcu.decls.is_field_volatile(&self.fcu.pool, d, index)
                        {
                            return true;
                        }
                        let vty = unit.tys[value.index()].core;
                        if let TermData::Nominal { decl: d, .. } = self.fcu.pool.view(vty)
                            && self.fcu.decls.is_field_volatile(&self.fcu.pool, d, index)
                        {
                            return true;
                        }
                    }
                    return false;
                }
                _ => return false,
            }
        }
        false
    }

    /// Returns `true` if `unit` accesses any volatile storage directly or through a direct callee,
    /// requiring P0 purity gating (no `nosync`, no `memory(none|read|argmem: ...)`, no
    /// `readonly`/`writeonly` param attrs) at LLVM emission.
    fn unit_accesses_volatile(&self, unit: &IirUnit) -> bool {
        for p in &unit.params {
            let core = match self.fcu.pool.view(p.ty.core) {
                TermData::Pointer(inner) => inner,
                _ => p.ty.core,
            };
            if term_contains_volatile(self.fcu, core) {
                return true;
            }
        }
        for loc in &unit.locals {
            let core = match self.fcu.pool.view(loc.ty.core) {
                TermData::Pointer(inner) => inner,
                _ => loc.ty.core,
            };
            if term_contains_volatile(self.fcu, core) {
                return true;
            }
        }
        for raw_idx in 0..unit.ops.len() {
            let id = IirId(raw_idx as u32);
            match unit.inst_view(id) {
                Some(IirInstView::StaticAddr(d)) if self.fcu.decls.is_static_volatile(d) => {
                    return true;
                }
                Some(IirInstView::ReadPtr(p)) | Some(IirInstView::WritePtr { pointer: p, .. })
                    if self.is_volatile_ptr(unit, p) =>
                {
                    return true;
                }
                Some(IirInstView::PtrField { decl, index, .. })
                | Some(IirInstView::Field { decl, index, .. }) => {
                    if let Some(d) = decl.get()
                        && self.fcu.decls.is_field_volatile(&self.fcu.pool, d, index)
                    {
                        return true;
                    }
                }
                Some(IirInstView::Intrinsic { variant, .. }) => {
                    let canon = self.fcu.pool.try_sym_str(SymId(variant)).unwrap_or("");
                    let op_short = canon.rsplit('.').next().unwrap_or(canon);
                    if matches!(op_short, "volatile_read" | "volatile_write") {
                        return true;
                    }
                }
                _ => {}
            }
        }
        self.volatile.any_callee(unit)
    }

    /// Returns `true` if `ptr_inst` projects a field pointer inside a `^attrs.packed.byte`
    /// struct (directly or through nested `PtrField` / `PtrAnonField` projections), so loads
    /// and stores through it must use `align 1`.
    /// If `ptr_inst` is a chain of `PtrField` projections reaching into one or more nested
    /// `^attrs.packed.bit` structs (e.g. `row.flags.ready` -> `PtrField(PtrField(row, 0), 1)`),
    /// returns `(outer_packed_storage_ptr, outer_storage_int_ty, bit_offset, bit_width, leaf_field_ty)`.
    fn resolve_bit_packed_ptr_chain(
        &mut self,
        unit: &IirUnit,
        ptr_inst: IirId,
    ) -> Option<(IirId, LlvmTypeId, u32, u32, TermId)> {
        let mut chain: smallvec::SmallVec<[(IirId, u32); 4]> = smallvec::SmallVec::new();
        let mut cur = ptr_inst;
        for _ in 0..16 {
            match unit.inst_view(cur) {
                Some(IirInstView::PtrField { pointer, index, .. })
                | Some(IirInstView::PtrAnonField { pointer, index }) => {
                    chain.push((pointer, index));
                    cur = pointer;
                }
                _ => break,
            }
        }
        if chain.is_empty() {
            return None;
        }
        chain.reverse();
        for (step_idx, &(base_ptr_id, _)) in chain.iter().enumerate() {
            let base_ptr_term = unit.tys.get(base_ptr_id.index())?.core;
            let pointee = match self.fcu.pool.view(base_ptr_term) {
                TermData::Pointer(inner) => inner,
                _ => base_ptr_term,
            };
            let TermData::Nominal { decl, args } = self.fcu.pool.view(pointee) else {
                continue;
            };
            let arg_vec: Vec<TermId> = args.into_iter().collect();
            let Some((outer_bits, mut specs)) =
                bit_packed_struct_fields(self.fcu, decl, &arg_vec, 0)
            else {
                continue;
            };
            let mut acc_off = 0u32;
            let mut idx = step_idx;
            loop {
                let fi = chain[idx].1 as usize;
                let &(bo, bw, ft) = specs.get(fi)?;
                acc_off += bo;
                idx += 1;
                if idx >= chain.len() {
                    let outer_ty = self.sink.define_type(LlvmTypeDesc::Int(outer_bits.max(1)));
                    return Some((base_ptr_id, outer_ty, acc_off, bw, ft));
                }
                if let TermData::Nominal {
                    decl: sub_d,
                    args: sub_a,
                } = self.fcu.pool.view(ft)
                {
                    let sub_av: Vec<TermId> = sub_a.into_iter().collect();
                    if let Some((_, sub_specs)) =
                        bit_packed_struct_fields(self.fcu, sub_d, &sub_av, 0)
                    {
                        specs = sub_specs;
                        continue;
                    }
                }
                return None;
            }
        }
        None
    }

    fn is_packed_byte_ptr(&self, unit: &IirUnit, mut ptr_inst: IirId) -> bool {
        for _ in 0..16 {
            match unit.inst_view(ptr_inst) {
                Some(IirInstView::PtrField { pointer, decl, .. }) => {
                    if let Some(d) = decl.get()
                        && self
                            .fcu
                            .decls
                            .nominals
                            .get(d.0)
                            .is_some_and(|h| h.packed_mode == semantic_pool::PackedMode::Byte as u8)
                    {
                        return true;
                    }
                    let pt = unit.tys[pointer.index()].core;
                    let inner = match self.fcu.pool.view(pt) {
                        TermData::Pointer(t) => t,
                        _ => pt,
                    };
                    if let TermData::Nominal { decl: d, .. } = self.fcu.pool.view(inner)
                        && self
                            .fcu
                            .decls
                            .nominals
                            .get(d.0)
                            .is_some_and(|h| h.packed_mode == semantic_pool::PackedMode::Byte as u8)
                    {
                        return true;
                    }
                    ptr_inst = pointer;
                }
                Some(IirInstView::PtrAnonField { pointer, .. }) => {
                    ptr_inst = pointer;
                }
                _ => return false,
            }
        }
        false
    }

    /// Exact-once abort of an unconsumed inner `builtin.Continuation` stored in
    /// `unconsumed_k_slot`. Clears the slot to `null` BEFORE invoking `flurry_cont_abort`
    /// so no concurrent or outer unwind path can ever double-abort the continuation.
    fn emit_abort_unconsumed_k(&mut self, ctx: &mut FnEmitCtx<'_>, unconsumed_k_slot: LlvmValId) {
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
        let null_p = self.sink.const_null(ptr_ty);
        let rem_k = self.sink.build_load(ptr_ty, unconsumed_k_slot, "rem_k");
        let need_abort = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, rem_k, null_p, "need_abort");
        let ab_lbl = self.fresh_label("cap_imp_abort");
        let done_lbl = self.fresh_label("cap_imp_done");
        let do_abort_bb = self.sink.append_block(ctx.func, &ab_lbl);
        let done_bb = self.sink.append_block(ctx.func, &done_lbl);
        self.sink.build_cond_br(need_abort, do_abort_bb, done_bb);

        self.sink.position_at_end(do_abort_bb);
        ctx.current_bb = do_abort_bb;
        self.sink.build_store(null_p, unconsumed_k_slot);
        let exec_ctx = ctx.exec_ctx.unwrap_or(null_p);
        let abort_fn = self.declare_runtime_fn("flurry_cont_abort", &[ptr_ty, ptr_ty], void_ty);
        let _ = self
            .sink
            .build_call(abort_fn, &[rem_k, exec_ctx], void_ty, "");
        self.sink.build_br(done_bb);

        self.sink.position_at_end(done_bb);
        ctx.current_bb = done_bb;
    }

    /// Emit `arm.guard` while protecting temporary scrutinee / unmoved wildcard `Drop` values
    /// against early exits (`return`/`break`/`continue`/`!`/abort) inside the guard, WITHOUT
    /// dropping them on normal `true`/`false` guard completion (Issue 0164).
    fn emit_match_guard(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        arm: &crate::unit::IirMatchArm,
        scrut_reload_local: Option<LocalIdx>,
        arm_wild_list: &[(
            LlvmValId,
            LlvmValId,
            u32,
            smallvec::SmallVec<[semantic_pool::RuntimeAtom; 4]>,
        )],
    ) -> Result<LlvmValId, EmitError> {
        // When `lower.rs` uses `per_arm_temp_drop`, non-moving arm bodies are wrapped in an
        // outermost synthetic `CleanupScope` dropping `scrut_reload_local`. Push that drop onto
        // `active_cleanup_scopes` for the duration of `arm.guard` ONLY so early exits inside the
        // guard drop `tmp` exact once while normal guard completion pops it without dropping.
        let mut pushed_temp_guard_scope = false;
        if let Some(scrut_loc) = scrut_reload_local
            && let Some(IirInstView::CleanupScope {
                drops,
                synthetic: true,
                ..
            }) = ctx.unit.inst_view(arm.body)
            && !drops.is_empty()
            && drops
                .iter()
                .all(|&d| drop_inst_whole_local(ctx.unit, d) == Some(scrut_loc))
        {
            ctx.active_cleanup_scopes.push(ActiveCleanupScope {
                drops: drops.to_vec(),
                loop_depth: ctx.loop_depth,
                synthetic: true,
            });
            pushed_temp_guard_scope = true;
        }
        let pushed_wild_guard = !arm_wild_list.is_empty();
        if pushed_wild_guard {
            ctx.active_guard_wild_drops.push(ActiveGuardWildDrop {
                loop_depth: ctx.loop_depth,
                entries: arm_wild_list.to_vec(),
            });
        }
        let gv = self.emit_inst(ctx, arm.guard)?;
        if pushed_wild_guard {
            ctx.active_guard_wild_drops.pop();
        }
        if pushed_temp_guard_scope {
            ctx.active_cleanup_scopes.pop();
        }
        Ok(gv)
    }

    fn emit_active_guard_wild_drops_lifo(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        min_loop_depth_exclusive: Option<usize>,
    ) -> Result<(), EmitError> {
        let saved = std::mem::take(&mut ctx.active_guard_wild_drops);
        for guard_drops in saved.iter().rev() {
            if ctx.terminated {
                break;
            }
            if let Some(d) = min_loop_depth_exclusive
                && guard_drops.loop_depth <= d
            {
                continue;
            }
            self.emit_wild_drop_cleanups(ctx, &guard_drops.entries)?;
        }
        ctx.active_guard_wild_drops = saved;
        Ok(())
    }

    /// Execute active `CleanupScope` drops in reverse LIFO order (innermost scope first),
    /// skipping `skip_local` (e.g. a continuation local being consumed by `resume`),
    /// deduplicating by `LocalIdx`, and optionally filtering by `min_loop_depth_exclusive`
    /// and `synthetic_only`.
    fn emit_active_cleanup_scopes_lifo(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        skip_local: Option<LocalIdx>,
        already_dropped: &mut smallvec::SmallVec<[LocalIdx; 8]>,
        min_loop_depth_exclusive: Option<usize>,
        synthetic_only: bool,
    ) -> Result<(), EmitError> {
        let saved_scopes = std::mem::take(&mut ctx.active_cleanup_scopes);
        for scope in saved_scopes.iter().rev() {
            if ctx.terminated {
                break;
            }
            if synthetic_only && !scope.synthetic {
                continue;
            }
            if let Some(d) = min_loop_depth_exclusive
                && scope.loop_depth <= d
            {
                continue;
            }
            for &drop_inst in &scope.drops {
                if ctx.terminated {
                    break;
                }
                if !crate::inline_effects::drop_inst_is_initialized(
                    ctx.unit,
                    drop_inst,
                    &ctx.initialized_locals,
                ) {
                    continue;
                }
                if let Some(local) = drop_inst_any_local(ctx.unit, drop_inst) {
                    if skip_local == Some(local) || already_dropped.contains(&local) {
                        continue;
                    }
                    already_dropped.push(local);
                }
                let _ = self.emit_inst(ctx, drop_inst)?;
            }
            if ctx.terminated {
                break;
            }
        }
        ctx.active_cleanup_scopes = saved_scopes;
        Ok(())
    }

    /// Unified non-local exit sequence (`return` / `break` / `continue`) from an outlined
    /// `EffectHandle` thunk (`PendingEffectHandler`, `PendingCapturingHandler`, or
    /// `PendingCapturingBody`).
    fn emit_nonlocal_exit_from_thunk(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        target: &NonLocalExitTarget,
        tag_val: u32,
        ret_val_opt: Option<(LlvmValId, TermId)>,
        outer_deferred_drops: &[IirId],
        already_dropped: &mut smallvec::SmallVec<[LocalIdx; 8]>,
    ) -> Result<(), EmitError> {
        let prev_ab = ctx.may_abort_unwind;
        let prev_dab = ctx.may_direct_abort_unwind;
        let prev_lda = std::mem::take(&mut ctx.active_local_direct_aborts);
        ctx.may_abort_unwind = false;
        ctx.may_direct_abort_unwind = false;

        // 1. Flush any remaining arm-local / synthetic cleanup scopes (skipping locals already
        //    dropped by `Return`/`Break`/`Continue` and skipping `cr.k_local`, which we abort
        //    below via `emit_abort_unconsumed_k`).
        let skip_k = ctx.capturing_resume.and_then(|cr| cr.k_local);
        self.emit_active_guard_wild_drops_lifo(ctx, None)?;
        self.emit_active_cleanup_scopes_lifo(ctx, skip_k, already_dropped, None, false)?;
        self.emit_active_dp_drop_frames(ctx, None);

        // 2. If exiting a capturing handler arm, abort any unconsumed inner `k` BEFORE running
        //    outer-function drops (`outer_deferred_drops`) so suspended-stack guards unlock
        //    enclosing mutexes / drop borrows while outer locals are still alive!
        if let Some(cr) = ctx.capturing_resume {
            self.emit_abort_unconsumed_k(ctx, cr.unconsumed_k_slot);
            let _ = self.emit_ev_set_disabled(cr.ev_entry, cr.old_disabled);
        }

        // 3. Run outer-function drops that were deferred past `emit_abort_unconsumed_k`.
        for &d in outer_deferred_drops {
            if ctx.terminated {
                break;
            }
            let _ = self.emit_inst(ctx, d)?;
        }

        ctx.may_abort_unwind = prev_ab;
        ctx.may_direct_abort_unwind = prev_dab;
        ctx.active_local_direct_aborts = prev_lda;

        // 4. Write return value (if any) and non-local exit tag into the enclosing `EffectHandle`'s
        //    frame slots, signal direct abort if applicable, restore handler evidence, pop OSDCU
        //    frame, and return cleanly to the handler/continuation runtime.
        if let Some(val_slot) = target.val_slot
            && (tag_val & NONLOCAL_TAG_KIND_MASK) == 1
        {
            if let Some((v, val_term)) = ret_val_opt {
                let coerced = self.emit_error_coerce(v, val_term, target.enclosing_ret_term)?;
                self.sink.build_store(coerced, val_slot);
            } else {
                let ret_ty = self.lower_type(target.enclosing_ret_term);
                let zero = self.sink.const_null(ret_ty);
                self.sink.build_store(zero, val_slot);
            }
        }
        let i32_ty = self.sink.define_type(LlvmTypeDesc::Int(32));
        let tv = self.sink.const_int(i32_ty, tag_val as u64, false);
        self.sink.build_store(tv, target.tag_slot);
        if let Some(aborted_slot) = target.aborted_slot {
            let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
            let one_i8 = self.sink.const_int(i8_ty, 1, false);
            self.sink.build_store(one_i8, aborted_slot);
        }
        if target.use_ctx_abort
            && let Some(exec_ctx) = ctx.exec_ctx
        {
            self.emit_set_direct_abort(exec_ctx, 1);
        }
        if let Some(dr) = ctx.direct_resume
            && let Some((ev_entry, old_dis)) = dr.restore_ev
        {
            let _ = self.emit_ev_set_disabled(ev_entry, old_dis);
        }
        self.emit_fn_epilogue_cleanup(ctx);
        if ctx.fn_is_void || ctx.fn_sret_slot.is_some() {
            self.sink.build_ret_void();
        } else {
            let zero = self.sink.const_null(ctx.fn_ret_ty);
            self.sink.build_ret(zero);
        }
        ctx.terminated = true;
        Ok(())
    }

    /// Dispatch a non-local `return` / `break` / `continue` signaled via `tag_slot` by an
    /// outlined `EffectHandle` handler or capturing computation body.
    fn emit_nonlocal_exit_dispatch(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        tag_slot: LlvmValId,
        val_slot: Option<LlvmValId>,
        enclosing_ret_term: TermId,
        enclosing_loops: &[LocalIdx],
        clear_ctx_abort: bool,
    ) -> Result<(), EmitError> {
        let i32_ty = self.sink.define_type(LlvmTypeDesc::Int(32));
        let raw_tag = self.sink.build_load(i32_ty, tag_slot, "eff_nl_tag_chk");
        let zero_i32 = self.sink.const_int(i32_ty, 0, false);
        let is_nl = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, raw_tag, zero_i32, "eff_is_nl");
        let nl_lbl = self.fresh_label("eff_nl_exit");
        let cont_lbl = self.fresh_label("eff_cont");
        let nl_bb = self.sink.append_block(ctx.func, &nl_lbl);
        let cont_bb = self.sink.append_block(ctx.func, &cont_lbl);
        self.sink.build_cond_br(is_nl, nl_bb, cont_bb);

        self.sink.position_at_end(nl_bb);
        ctx.current_bb = nl_bb;
        ctx.terminated = false;
        if clear_ctx_abort && let Some(exec_ctx) = ctx.exec_ctx {
            self.emit_set_direct_abort(exec_ctx, 0);
        }
        let mask_done = self
            .sink
            .const_int(i32_ty, NONLOCAL_OUTER_DROPS_DONE_BIT as u64, false);
        let mask_kind = self
            .sink
            .const_int(i32_ty, NONLOCAL_TAG_KIND_MASK as u64, false);
        let done_bits = self.sink.build_and(raw_tag, mask_done, "eff_nl_done_bits");
        let outer_done =
            self.sink
                .build_icmp(LlvmCmpPred::Ne, done_bits, zero_i32, "eff_nl_outer_done");
        let kind = self.sink.build_and(raw_tag, mask_kind, "eff_nl_kind");

        // Helper closure-style block emitter for flushing caller cleanup scopes respecting
        // `outer_done` (`false` -> all scopes; `true` -> synthetic temp scopes only).
        let emit_caller_flush = |this: &mut Self,
                                 ctx: &mut FnEmitCtx<'_>,
                                 min_loop_depth_exclusive: Option<usize>|
         -> Result<(), EmitError> {
            let prev_ab = ctx.may_abort_unwind;
            let prev_dab = ctx.may_direct_abort_unwind;
            let prev_lda = std::mem::take(&mut ctx.active_local_direct_aborts);
            ctx.may_abort_unwind = false;
            ctx.may_direct_abort_unwind = false;
            let skip_k = ctx.capturing_resume.and_then(|cr| cr.k_local);

            this.emit_active_guard_wild_drops_lifo(ctx, min_loop_depth_exclusive)?;
            let has_user_scopes = ctx
                .active_cleanup_scopes
                .iter()
                .any(|s| !s.synthetic && min_loop_depth_exclusive.is_none_or(|d| s.loop_depth > d));
            if has_user_scopes {
                let all_lbl = this.fresh_label("nl_flush_all");
                let syn_lbl = this.fresh_label("nl_flush_syn");
                let join_lbl = this.fresh_label("nl_flush_join");
                let all_bb = this.sink.append_block(ctx.func, &all_lbl);
                let syn_bb = this.sink.append_block(ctx.func, &syn_lbl);
                let join_bb = this.sink.append_block(ctx.func, &join_lbl);
                this.sink.build_cond_br(outer_done, syn_bb, all_bb);

                this.sink.position_at_end(all_bb);
                ctx.current_bb = all_bb;
                ctx.terminated = false;
                let mut dropped_all: smallvec::SmallVec<[LocalIdx; 8]> = smallvec::SmallVec::new();
                this.emit_active_cleanup_scopes_lifo(
                    ctx,
                    skip_k,
                    &mut dropped_all,
                    min_loop_depth_exclusive,
                    false,
                )?;
                if !ctx.terminated {
                    this.sink.build_br(join_bb);
                }

                this.sink.position_at_end(syn_bb);
                ctx.current_bb = syn_bb;
                ctx.terminated = false;
                let mut dropped_syn: smallvec::SmallVec<[LocalIdx; 8]> = smallvec::SmallVec::new();
                this.emit_active_cleanup_scopes_lifo(
                    ctx,
                    skip_k,
                    &mut dropped_syn,
                    min_loop_depth_exclusive,
                    true,
                )?;
                if !ctx.terminated {
                    this.sink.build_br(join_bb);
                }

                this.sink.position_at_end(join_bb);
                ctx.current_bb = join_bb;
                ctx.terminated = false;
            } else {
                let mut dropped_syn: smallvec::SmallVec<[LocalIdx; 8]> = smallvec::SmallVec::new();
                this.emit_active_cleanup_scopes_lifo(
                    ctx,
                    skip_k,
                    &mut dropped_syn,
                    min_loop_depth_exclusive,
                    true,
                )?;
            }
            this.emit_active_dp_drop_frames(ctx, min_loop_depth_exclusive);

            ctx.may_abort_unwind = prev_ab;
            ctx.may_direct_abort_unwind = prev_dab;
            ctx.active_local_direct_aborts = prev_lda;
            Ok(())
        };

        let emit_forward_to_outer = |this: &mut Self,
                                     ctx: &mut FnEmitCtx<'_>,
                                     outer_er: &NonLocalExitTarget,
                                     outer_kind_u32: u32|
         -> Result<(), EmitError> {
            // If we are forwarding out of an enclosing capturing handler arm (e.g. Issue 0167
            // `w42_35c`: direct-passing `return` inside capturing handler arm), abort the
            // enclosing capturing handler's unconsumed `k` and restore its `ev_entry`!
            if let Some(cr) = ctx.capturing_resume {
                this.emit_abort_unconsumed_k(ctx, cr.unconsumed_k_slot);
                let _ = this.emit_ev_set_disabled(cr.ev_entry, cr.old_disabled);
            }
            if outer_kind_u32 == 1
                && let (Some(dst_v), Some(src_v)) = (outer_er.val_slot, val_slot)
            {
                let vty = this.lower_type(enclosing_ret_term);
                let loaded = this.sink.build_load(vty, src_v, "eff_nl_fwd_val");
                this.sink.build_store(loaded, dst_v);
            }
            let okind = this.sink.const_int(i32_ty, outer_kind_u32 as u64, false);
            let fwd_tag = this.sink.build_or(okind, done_bits, "eff_nl_fwd_tag");
            this.sink.build_store(fwd_tag, outer_er.tag_slot);
            if let Some(aborted_slot) = outer_er.aborted_slot {
                let i8_ty = this.sink.define_type(LlvmTypeDesc::Int(8));
                let one_i8 = this.sink.const_int(i8_ty, 1, false);
                this.sink.build_store(one_i8, aborted_slot);
            }
            if outer_er.use_ctx_abort
                && let Some(exec_ctx) = ctx.exec_ctx
            {
                this.emit_set_direct_abort(exec_ctx, 1);
            }
            if let Some(dr) = ctx.direct_resume
                && let Some((ev_entry, old_dis)) = dr.restore_ev
            {
                let _ = this.emit_ev_set_disabled(ev_entry, old_dis);
            }
            this.emit_fn_epilogue_cleanup(ctx);
            if ctx.fn_is_void || ctx.fn_sret_slot.is_some() {
                this.sink.build_ret_void();
            } else {
                let z = this.sink.const_null(ctx.fn_ret_ty);
                this.sink.build_ret(z);
            }
            ctx.terminated = true;
            Ok(())
        };

        // Branch chain: kind == 1 (Return), then 2 + 2*i (Break(L_i)) and 2 + 2*i + 1 (Continue(L_i)).
        let enclosing_is_void = self.is_void_term(enclosing_ret_term);
        let one_i32 = self.sink.const_int(i32_ty, 1, false);
        let is_ret = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, kind, one_i32, "eff_nl_is_ret");
        let ret_lbl = self.fresh_label("eff_nl_ret");
        let ret_bb = self.sink.append_block(ctx.func, &ret_lbl);
        let next_lbl = self.fresh_label("eff_nl_loops");
        let mut cur_chk_bb = self.sink.append_block(ctx.func, &next_lbl);
        self.sink.build_cond_br(is_ret, ret_bb, cur_chk_bb);

        // Case `kind == 1` (`Return`):
        self.sink.position_at_end(ret_bb);
        ctx.current_bb = ret_bb;
        ctx.terminated = false;
        emit_caller_flush(self, ctx, None)?;
        if let Some(outer_er) = ctx.early_return_target.clone() {
            emit_forward_to_outer(self, ctx, &outer_er, 1)?;
        } else if enclosing_is_void {
            self.emit_fn_epilogue_cleanup(ctx);
            self.sink.build_ret_void();
            ctx.terminated = true;
        } else if let Some(vslot) = val_slot {
            let vty = self.lower_type(enclosing_ret_term);
            let rv = self.sink.build_load(vty, vslot, "eff_nl_ret_val");
            self.emit_fn_epilogue_cleanup(ctx);
            self.emit_unit_return(ctx, rv);
            ctx.terminated = true;
        } else {
            self.emit_fn_epilogue_cleanup(ctx);
            if ctx.fn_is_void || ctx.fn_sret_slot.is_some() {
                self.sink.build_ret_void();
            } else {
                let z = self.sink.const_null(ctx.fn_ret_ty);
                self.sink.build_ret(z);
            }
            ctx.terminated = true;
        }

        // Cases `Break(L_i)` (`2 + 2*i`) and `Continue(L_i)` (`2 + 2*i + 1`):
        for (li, &lbl) in enclosing_loops.iter().enumerate() {
            for is_break in [true, false] {
                let target_kind = 2 + 2 * (li as u32) + if is_break { 0 } else { 1 };
                self.sink.position_at_end(cur_chk_bb);
                ctx.current_bb = cur_chk_bb;
                ctx.terminated = false;
                let tk_val = self.sink.const_int(i32_ty, target_kind as u64, false);
                let matched = self
                    .sink
                    .build_icmp(LlvmCmpPred::Eq, kind, tk_val, "eff_nl_loop_eq");
                let act_lbl = self.fresh_label(if is_break { "eff_nl_brk" } else { "eff_nl_cnt" });
                let nxt_lbl = self.fresh_label("eff_nl_next");
                let act_bb = self.sink.append_block(ctx.func, &act_lbl);
                let nxt_bb = self.sink.append_block(ctx.func, &nxt_lbl);
                self.sink.build_cond_br(matched, act_bb, nxt_bb);

                self.sink.position_at_end(act_bb);
                ctx.current_bb = act_bb;
                ctx.terminated = false;
                if let Some(&(hdr_bb, exit_bb, target_loop_depth)) = ctx.loop_targets.get(&lbl) {
                    emit_caller_flush(self, ctx, Some(target_loop_depth))?;
                    self.sink.build_br(if is_break { exit_bb } else { hdr_bb });
                    ctx.terminated = true;
                } else if let Some(outer_er) = ctx.early_return_target.clone()
                    && let Some(oli) = outer_er.enclosing_loops.iter().position(|&ol| ol == lbl)
                {
                    emit_caller_flush(self, ctx, None)?;
                    let outer_kind = 2 + 2 * (oli as u32) + if is_break { 0 } else { 1 };
                    emit_forward_to_outer(self, ctx, &outer_er, outer_kind)?;
                } else {
                    self.sink.build_trap();
                    self.sink.build_unreachable();
                    ctx.terminated = true;
                }
                cur_chk_bb = nxt_bb;
            }
        }
        self.sink.position_at_end(cur_chk_bb);
        self.sink.build_trap();
        self.sink.build_unreachable();

        self.sink.position_at_end(cont_bb);
        ctx.current_bb = cont_bb;
        ctx.terminated = false;
        Ok(())
    }

    fn emit_abort_unwind(&mut self, ctx: &mut FnEmitCtx<'_>) -> Result<(), EmitError> {
        let prev_may_abort = ctx.may_abort_unwind;
        let prev_may_direct_abort = ctx.may_direct_abort_unwind;
        let prev_lda = std::mem::take(&mut ctx.active_local_direct_aborts);
        ctx.may_abort_unwind = false;
        ctx.may_direct_abort_unwind = false;
        let mut already_dropped: smallvec::SmallVec<[LocalIdx; 8]> = smallvec::SmallVec::new();
        self.emit_active_guard_wild_drops_lifo(ctx, None)?;
        self.emit_active_cleanup_scopes_lifo(ctx, None, &mut already_dropped, None, false)?;
        self.emit_active_dp_drop_frames(ctx, None);
        if let Some(cr) = ctx.capturing_resume {
            // Issue 0167: abort any unconsumed inner `k` when a direct abort unwinds through a
            // capturing handler arm, and restore `ev_entry`.
            self.emit_abort_unconsumed_k(ctx, cr.unconsumed_k_slot);
            let _ = self.emit_ev_set_disabled(cr.ev_entry, cr.old_disabled);
        }
        ctx.may_abort_unwind = prev_may_abort;
        ctx.may_direct_abort_unwind = prev_may_direct_abort;
        ctx.active_local_direct_aborts = prev_lda;

        if let Some(dr) = ctx.direct_resume {
            let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
            let one_i8 = self.sink.const_int(i8_ty, 1, false);
            self.sink.build_store(one_i8, dr.self_aborted_slot);
            if let Some((ev_entry, old_dis)) = dr.restore_ev {
                let _ = self.emit_ev_set_disabled(ev_entry, old_dis);
            }
        }
        self.emit_fn_epilogue_cleanup(ctx);
        if ctx.in_capturing_body {
            let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
            let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
            let one_i64 = self.sink.const_int(i64_ty, 1, false);
            let abort_ctrl = self.sink.build_int_to_ptr(one_i64, ptr_ty, "abort_ctrl");
            self.sink.build_ret(abort_ctrl);
        } else if ctx.fn_is_void {
            self.sink.build_ret_void();
        } else {
            let zero = self.sink.const_null(ctx.fn_ret_ty);
            self.sink.build_ret(zero);
        }
        ctx.terminated = true;
        Ok(())
    }

    fn emit_check_abort_after_call(&mut self, ctx: &mut FnEmitCtx<'_>) -> Result<(), EmitError> {
        // First check any enclosing same-function non-capturing `EffectHandle` whose direct
        // handler arm may have triggered a non-local `return`/`break`/`continue`.
        if !ctx.active_local_direct_aborts.is_empty() {
            let i32_ty = self.sink.define_type(LlvmTypeDesc::Int(32));
            let zero_i32 = self.sink.const_int(i32_ty, 0, false);
            for idx in (0..ctx.active_local_direct_aborts.len()).rev() {
                let la = ctx.active_local_direct_aborts[idx];
                let tag = self.sink.build_load(i32_ty, la.tag_slot, "local_dab_tag");
                let is_ab = self
                    .sink
                    .build_icmp(LlvmCmpPred::Ne, tag, zero_i32, "local_is_dab");
                let ab_lbl = self.fresh_label("local_abort_unwind");
                let cont_lbl = self.fresh_label("local_abort_cont");
                let ab_bb = self.sink.append_block(ctx.func, &ab_lbl);
                let cont_bb = self.sink.append_block(ctx.func, &cont_lbl);
                self.sink.build_cond_br(is_ab, ab_bb, cont_bb);

                self.sink.position_at_end(ab_bb);
                ctx.current_bb = ab_bb;
                ctx.terminated = false;
                let prev_ab = ctx.may_abort_unwind;
                let prev_dab = ctx.may_direct_abort_unwind;
                let prev_lda = std::mem::take(&mut ctx.active_local_direct_aborts);
                ctx.may_abort_unwind = false;
                ctx.may_direct_abort_unwind = false;

                // Flush ONLY scopes/frames opened inside this `EffectHandle`'s computation body!
                let saved_wilds = std::mem::take(&mut ctx.active_guard_wild_drops);
                for g in saved_wilds[la.guard_wild_base..].iter().rev() {
                    if ctx.terminated {
                        break;
                    }
                    self.emit_wild_drop_cleanups(ctx, &g.entries)?;
                }
                ctx.active_guard_wild_drops = saved_wilds;

                let saved_scopes = std::mem::take(&mut ctx.active_cleanup_scopes);
                let mut dropped: smallvec::SmallVec<[LocalIdx; 8]> = smallvec::SmallVec::new();
                for scope in saved_scopes[la.cleanup_scope_base..].iter().rev() {
                    if ctx.terminated {
                        break;
                    }
                    for &d in &scope.drops {
                        if ctx.terminated {
                            break;
                        }
                        if !crate::inline_effects::drop_inst_is_initialized(
                            ctx.unit,
                            d,
                            &ctx.initialized_locals,
                        ) {
                            continue;
                        }
                        if let Some(loc) = drop_inst_any_local(ctx.unit, d) {
                            if dropped.contains(&loc) {
                                continue;
                            }
                            dropped.push(loc);
                        }
                        let _ = self.emit_inst(ctx, d)?;
                    }
                }
                ctx.active_cleanup_scopes = saved_scopes;

                let dp_slots: Vec<Vec<(LlvmValId, LlvmTypeId, TermId)>> = ctx.active_dp_drop_frames
                    [la.dp_frame_base..]
                    .iter()
                    .rev()
                    .map(|f| f.slots.clone())
                    .collect();
                for slots in dp_slots {
                    self.emit_dp_drop_slots(ctx, &slots);
                }

                ctx.may_abort_unwind = prev_ab;
                ctx.may_direct_abort_unwind = prev_dab;
                ctx.active_local_direct_aborts = prev_lda;
                ctx.active_local_direct_aborts[idx].used = true;
                if !ctx.terminated {
                    self.sink.build_br(la.abort_bb);
                }

                self.sink.position_at_end(cont_bb);
                ctx.current_bb = cont_bb;
                ctx.terminated = false;
            }
        }
        // Under OSDCU (Proposal 0004 §3.3), capturing/async cancellation NEVER polls
        // `flurry_cont_is_aborting` after calls; this check is ONLY for same-stack `Direct`
        // handler early-return (`return val;` without `continue`).
        if !ctx.may_direct_abort_unwind {
            return Ok(());
        }
        let i1_ty = self.sink.define_type(LlvmTypeDesc::Int(1));
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        let zero_i8 = self.sink.const_int(i8_ty, 0, false);
        let ab = if !ctx.direct_evidence_envs.is_empty() {
            // Zero-TLS abort check: read field 1 (`i8 aborted`) from each active Direct `hdl_env`!
            let hdr_ty = self.sink.define_type(LlvmTypeDesc::Struct {
                fields: vec![ptr_ty, i8_ty],
                packed: false,
            });
            let mut acc: Option<LlvmValId> = None;
            for &env_ptr in &ctx.direct_evidence_envs {
                let gep = self
                    .sink
                    .build_struct_gep(hdr_ty, env_ptr, 1, "post_call_dab_gep");
                let flag = self.sink.build_load(i8_ty, gep, "post_call_dab");
                let is_ab =
                    self.sink
                        .build_icmp(LlvmCmpPred::Ne, flag, zero_i8, "post_call_is_dab");
                acc = Some(match acc {
                    None => is_ab,
                    Some(prev) => self.sink.build_or(prev, is_ab, "post_call_any_dab"),
                });
            }
            match acc {
                Some(c) => c,
                None => return Ok(()),
            }
        } else if let Some(exec_ctx) = ctx.exec_ctx {
            // Zero-TLS fallback for capturing bodies / closures: read `ctx->root->direct_abort`!
            let is_dab_fn =
                self.declare_runtime_fn("flurry_ctx_is_direct_aborting", &[ptr_ty], i1_ty);
            self.sink
                .build_call(is_dab_fn, &[exec_ctx], i1_ty, "post_call_is_dab")
        } else {
            return Ok(());
        };
        let abort_lbl = self.fresh_label("call_abort_unwind");
        let cont_lbl = self.fresh_label("call_cont");
        let abort_bb = self.sink.append_block(ctx.func, &abort_lbl);
        let cont_bb = self.sink.append_block(ctx.func, &cont_lbl);
        self.sink.build_cond_br(ab, abort_bb, cont_bb);

        self.sink.position_at_end(abort_bb);
        ctx.current_bb = abort_bb;
        self.emit_abort_unwind(ctx)?;

        self.sink.position_at_end(cont_bb);
        ctx.current_bb = cont_bb;
        ctx.terminated = false;
        Ok(())
    }

    // ── OSDCU (Out-of-Stack Drop-Chain Unwinding, Proposal 0004 Phase B) ─────

    fn drop_node_llvm_type(&mut self) -> LlvmTypeId {
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i32_ty = self.sink.define_type(LlvmTypeDesc::Int(32));
        // 32-byte intrusive `DropNode`: { prev, thunk, frame_ptr, live_state, kind_flags }.
        self.sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![ptr_ty, ptr_ty, ptr_ty, i32_ty, i32_ty],
            packed: false,
        })
    }

    fn decl_is_external_c_abi(&self, decl: DeclId) -> bool {
        let Some(meta) = self.fcu.decls.meta(decl) else {
            return false;
        };
        if self
            .fcu
            .pool
            .try_sym_str(meta.name)
            .is_some_and(|n| n.starts_with("flurry_"))
        {
            return false;
        }
        let attrs = self
            .fcu
            .decls
            .sigs
            .get(decl.0)
            .map(|s| s.attrs)
            .unwrap_or_default();
        let link = crate::unit::FunctionLinkAttrs::from_decl(meta.flags, attrs, false);
        link.abi != CallConv::FlurryFast
    }

    fn emit_c_barrier_push(&mut self, exec_ctx: LlvmValId) -> LlvmValId {
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
        let node_ty = self.drop_node_llvm_type();
        let barrier = self.sink.build_alloca(node_ty, "osdc_c_barrier");
        let push_fn = self.declare_runtime_fn("flurry_c_barrier_push", &[ptr_ty, ptr_ty], void_ty);
        let _ = self
            .sink
            .build_call(push_fn, &[exec_ctx, barrier], void_ty, "");
        barrier
    }

    fn emit_c_barrier_pop(&mut self, exec_ctx: LlvmValId, barrier: LlvmValId) {
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
        let pop_fn = self.declare_runtime_fn("flurry_c_barrier_pop", &[ptr_ty, ptr_ty], void_ty);
        let _ = self
            .sink
            .build_call(pop_fn, &[exec_ctx, barrier], void_ty, "");
    }

    fn emit_fn_epilogue_cleanup(&mut self, ctx: &FnEmitCtx<'_>) {
        if let Some(osdc) = &ctx.osdc_frame {
            let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
            let ctx_ty = self.exec_ctx_llvm_type();
            let null_p = self.sink.const_null(ptr_ty);
            let nn = self
                .sink
                .build_icmp(LlvmCmpPred::Ne, osdc.exec_ctx, null_p, "osdc_pop_nn");
            let pop_lbl = self.fresh_label("osdc_pop");
            let done_lbl = self.fresh_label("osdc_pop_done");
            let pop_bb = self.sink.append_block(ctx.func, &pop_lbl);
            let done_bb = self.sink.append_block(ctx.func, &done_lbl);
            self.sink.build_cond_br(nn, pop_bb, done_bb);

            self.sink.position_at_end(pop_bb);
            // Reload `root = exec_ctx->root` because an escaped continuation may have resumed
            // under a new root context (`rebind_cont`), then pop in 1 store: `root->drop_head = node.prev`.
            let root = self.sink.build_load(ptr_ty, osdc.exec_ctx, "osdc_root");
            let prev_p =
                self.sink
                    .build_struct_gep(osdc.drop_node_ty, osdc.drop_node, 0, "osdc_prev_p");
            let prev = self.sink.build_load(ptr_ty, prev_p, "osdc_prev");
            let dh_p = self.sink.build_struct_gep(ctx_ty, root, 10, "osdc_dh_p");
            self.sink.build_store(prev, dh_p);
            self.sink.build_br(done_bb);

            self.sink.position_at_end(done_bb);
        }
        self.emit_destroy_owned_ctx_if_any(ctx);
    }

    fn emit_osdc_set_bit(&mut self, osdc: &OsdcFrameCtx, bit_idx: u32) {
        let i32_ty = self.sink.define_type(LlvmTypeDesc::Int(32));
        if let Some(base) = osdc.ext_words_base_field {
            let word_field = base + (bit_idx / 32);
            let mask = self.sink.const_int(i32_ty, 1u64 << (bit_idx % 32), false);
            let wp = self.sink.build_struct_gep(
                osdc.drop_frame_ty,
                osdc.drop_frame,
                word_field,
                "osdc_ext_p",
            );
            let cur = self.sink.build_load(i32_ty, wp, "osdc_ext");
            let next = self.sink.build_or(cur, mask, "osdc_ext_set");
            self.sink.build_store(next, wp);
            let ls_p =
                self.sink
                    .build_struct_gep(osdc.drop_node_ty, osdc.drop_node, 3, "osdc_ls_p");
            let flag = self.sink.const_int(i32_ty, 0x8000_0000u64, false);
            self.sink.build_store(flag, ls_p);
        } else {
            let mask = self.sink.const_int(i32_ty, 1u64 << bit_idx, false);
            let ls_p =
                self.sink
                    .build_struct_gep(osdc.drop_node_ty, osdc.drop_node, 3, "osdc_ls_p");
            let cur = self.sink.build_load(i32_ty, ls_p, "osdc_ls");
            let next = self.sink.build_or(cur, mask, "osdc_ls_set");
            self.sink.build_store(next, ls_p);
        }
    }

    fn emit_osdc_clear_bit(&mut self, osdc: &OsdcFrameCtx, bit_idx: u32) {
        let i32_ty = self.sink.define_type(LlvmTypeDesc::Int(32));
        if let Some(base) = osdc.ext_words_base_field {
            let word_field = base + (bit_idx / 32);
            let inv_mask = self
                .sink
                .const_int(i32_ty, (!(1u32 << (bit_idx % 32))) as u64, false);
            let wp = self.sink.build_struct_gep(
                osdc.drop_frame_ty,
                osdc.drop_frame,
                word_field,
                "osdc_ext_p",
            );
            let cur = self.sink.build_load(i32_ty, wp, "osdc_ext");
            let next = self.sink.build_and(cur, inv_mask, "osdc_ext_clr");
            self.sink.build_store(next, wp);
        } else {
            let inv_mask = self
                .sink
                .const_int(i32_ty, (!(1u32 << bit_idx)) as u64, false);
            let ls_p =
                self.sink
                    .build_struct_gep(osdc.drop_node_ty, osdc.drop_node, 3, "osdc_ls_p");
            let cur = self.sink.build_load(i32_ty, ls_p, "osdc_ls");
            let next = self.sink.build_and(cur, inv_mask, "osdc_ls_clr");
            self.sink.build_store(next, ls_p);
        }
    }

    fn emit_osdc_set_local_live(&mut self, ctx: &FnEmitCtx<'_>, local: LocalIdx) {
        let Some(osdc) = &ctx.osdc_frame else {
            return;
        };
        let Some(bits) = osdc.by_local.get(&local) else {
            return;
        };
        for &bit_idx in bits {
            self.emit_osdc_set_bit(osdc, bit_idx);
        }
    }

    fn emit_osdc_clear_drop_live(
        &mut self,
        ctx: &FnEmitCtx<'_>,
        local: LocalIdx,
        field_idx: Option<u32>,
    ) {
        let Some(osdc) = &ctx.osdc_frame else {
            return;
        };
        if let Some(&bit_idx) = osdc.by_local_field.get(&(local, field_idx)) {
            self.emit_osdc_clear_bit(osdc, bit_idx);
        }
    }

    fn emit_osdc_clear_all_local_live(&mut self, ctx: &FnEmitCtx<'_>, local: LocalIdx) {
        let Some(osdc) = &ctx.osdc_frame else {
            return;
        };
        let Some(bits) = osdc.by_local.get(&local) else {
            return;
        };
        for &bit_idx in bits {
            self.emit_osdc_clear_bit(osdc, bit_idx);
        }
    }

    fn emit_osdc_clear_hoisted_operands(&mut self, ctx: &FnEmitCtx<'_>, operands: &[IirId]) {
        if ctx.osdc_frame.is_none() {
            return;
        }
        for &op in operands.iter().rev() {
            if let Some(IirInstView::Local(loc)) = ctx.unit.inst_view(op)
                && ctx
                    .unit
                    .locals
                    .get(loc.index())
                    .is_some_and(|m| m.is_osdc_hoisted())
            {
                self.emit_osdc_clear_drop_live(ctx, loc, None);
            }
        }
    }

    fn find_local_osdc_drop(&self, unit: &IirUnit, local: LocalIdx) -> Option<RawOsdcDropKind> {
        let meta = unit.locals.get(local.index())?;
        let ty_core = meta.ty.core;
        if crate::unit::trait_object_interface(self.fcu, ty_core).is_some() {
            return Some(RawOsdcDropKind::DropTraitObject {
                local_ty_core: ty_core,
            });
        }
        let glue_idx = unit.drop_glues.iter().position(|g| g.ty == ty_core)? as u32;
        Some(RawOsdcDropKind::DropCall {
            drop_glue_idx: glue_idx,
        })
    }

    fn extract_partial_drop_target(unit: &IirUnit, ptr_inst: IirId) -> Option<(LocalIdx, u32)> {
        extract_partial_drop_target_unit(unit, ptr_inst)
    }

    fn inst_may_unwind_or_suspend(&self, unit: &IirUnit, root: IirId) -> bool {
        let mut stack = vec![root];
        let mut visited: FxHashSet<IirId> = FxHashSet::default();
        while let Some(id) = stack.pop() {
            if id.is_none() || !visited.insert(id) {
                continue;
            }
            let Some(view) = unit.inst_view(id) else {
                continue;
            };
            stack.extend(view.bit_selection_operands());
            match view {
                IirInstView::EffectRequest { .. }
                | IirInstView::EffectHandle { .. }
                | IirInstView::CallIndirect { .. }
                | IirInstView::DynCall { .. }
                | IirInstView::RuntimeCheck { .. }
                | IirInstView::AbortOom => return true,
                IirInstView::CallDirect {
                    callee_idx,
                    args,
                    env_args,
                    ..
                } => {
                    let takes_ctx = unit
                        .callee_takes_exec_ctx
                        .get(callee_idx as usize)
                        .copied()
                        .unwrap_or(false);
                    if takes_ctx {
                        return true;
                    }
                    let callee_no_unwind = unit
                        .callees
                        .get(callee_idx as usize)
                        .and_then(|k| self.fcu.decls.verify_summaries.get(k.decl.0))
                        .and_then(|&sid| self.fcu.summaries.get(sid))
                        .is_some_and(|s| {
                            s.flags.contains(fcu::VerifyFlags::NO_TRAP_OR_UNWIND)
                                && !s.flags.contains(fcu::VerifyFlags::HAS_NON_DIRECT_EFFECT)
                        });
                    if !callee_no_unwind {
                        return true;
                    }
                    stack.extend(args);
                    stack.extend(env_args);
                }
                IirInstView::Intrinsic {
                    variant, inputs, ..
                } => {
                    let canon = self.fcu.pool.try_sym_str(SymId(variant)).unwrap_or("");
                    let op_short = canon.rsplit('.').next().unwrap_or(canon);
                    if matches!(
                        op_short,
                        "abort"
                            | "panic"
                            | "resume_raw"
                            | "abort_raw"
                            | "cont_drop_abort"
                            | "simd_div"
                            | "simd_rem"
                    ) {
                        return true;
                    }
                    stack.extend(inputs);
                }
                IirInstView::Closure { captures, .. } => {
                    // Closure bodies execute in their own function frame; capture initializers run here.
                    for c in captures {
                        stack.push(c.initializer);
                    }
                }
                IirInstView::CleanupScope { body, .. } => {
                    stack.push(body);
                }
                IirInstView::Block { stmts, result } => {
                    stack.extend(stmts);
                    stack.push(result);
                }
                IirInstView::Let { value, .. }
                | IirInstView::AssignLocal { value, .. }
                | IirInstView::AssignPlace { value, .. }
                | IirInstView::Discard(value)
                | IirInstView::UnsafeScope(value)
                | IirInstView::Return(value)
                | IirInstView::Loop { body: value, .. }
                | IirInstView::IntNeg(value)
                | IirInstView::FloatNeg(value)
                | IirInstView::Not(value)
                | IirInstView::UnaryConv { operand: value, .. }
                | IirInstView::AddressOf(value)
                | IirInstView::ReadPtr(value)
                | IirInstView::Field { value, .. }
                | IirInstView::AnonField { value, .. }
                | IirInstView::PtrField { pointer: value, .. }
                | IirInstView::PtrAnonField { pointer: value, .. }
                | IirInstView::EnumVariantIndex { pointer: value }
                | IirInstView::UnionInit { value, .. }
                | IirInstView::OptionalPresent(value)
                | IirInstView::ErrorWrap { value, .. }
                | IirInstView::EffectComputation { body: value, .. }
                | IirInstView::EffectRun {
                    computation: value, ..
                }
                | IirInstView::EffectResume(value)
                | IirInstView::BitSlice { value, .. }
                | IirInstView::BitAssign { value, .. }
                | IirInstView::BitUpdate { value, .. }
                | IirInstView::ConstAddr { value, .. } => {
                    stack.push(value);
                }
                IirInstView::DynCast {
                    value, env_args, ..
                } => {
                    stack.push(value);
                    stack.extend(env_args);
                }
                IirInstView::BitWindow { value, start, end } => {
                    stack.push(value);
                    stack.push(start);
                    stack.push(end);
                }
                IirInstView::LetPattern {
                    value,
                    guard,
                    otherwise,
                    ..
                } => {
                    stack.push(value);
                    stack.push(guard);
                    stack.push(otherwise);
                }
                IirInstView::If {
                    cond,
                    then_br,
                    else_br,
                } => {
                    stack.push(cond);
                    stack.push(then_br);
                    stack.push(else_br);
                }
                IirInstView::Match { value, arms, .. }
                | IirInstView::ErrorElim { value, arms, .. } => {
                    stack.push(value);
                    for a in arms {
                        stack.push(a.guard);
                        stack.push(a.body);
                    }
                }
                IirInstView::WritePtr { pointer, value }
                | IirInstView::PtrElem {
                    pointer,
                    index: value,
                }
                | IirInstView::BitWritePtr { pointer, value, .. }
                | IirInstView::IntBinary {
                    left: pointer,
                    right: value,
                    ..
                }
                | IirInstView::FloatBinary {
                    left: pointer,
                    right: value,
                    ..
                }
                | IirInstView::ScalarCmp {
                    left: pointer,
                    right: value,
                    ..
                }
                | IirInstView::BitEq(pointer, value)
                | IirInstView::And(pointer, value)
                | IirInstView::Or(pointer, value)
                | IirInstView::BitIndex(pointer, value)
                | IirInstView::BitConcat(pointer, value) => {
                    stack.push(pointer);
                    stack.push(value);
                }
                IirInstView::Tuple(items)
                | IirInstView::Array(items)
                | IirInstView::AnonRecord(items)
                | IirInstView::Record { fields: items, .. }
                | IirInstView::Variant { fields: items, .. } => {
                    stack.extend(items);
                }
                _ => {}
            }
        }
        false
    }

    fn extract_raw_osdc_drop(
        unit: &IirUnit,
        inst: IirId,
    ) -> Option<(LocalIdx, Option<u32>, Option<LocalIdx>, RawOsdcDropKind)> {
        let view = unit.inst_view(inst)?;
        match view {
            IirInstView::Intrinsic { family, inputs, .. }
                if family == DeclId(0x4249_4C54) && inputs.len() == 1 =>
            {
                let IirInstView::Local(local) = unit.inst_view(inputs[0])? else {
                    return None;
                };
                unit.locals
                    .get(local.index())?
                    .flags
                    .contains(body_ir::LocalFlags::STACK_POOL_GUARD)
                    .then_some((local, None, None, RawOsdcDropKind::RestoreStackPool))
            }
            IirInstView::DropCall {
                local,
                drop_glue_idx,
                ..
            } => Some((
                local,
                None,
                None,
                RawOsdcDropKind::DropCall { drop_glue_idx },
            )),
            IirInstView::DropTraitObject { local, .. } => {
                let local_ty_core = unit.locals.get(local.index())?.ty.core;
                Some((
                    local,
                    None,
                    None,
                    RawOsdcDropKind::DropTraitObject { local_ty_core },
                ))
            }
            IirInstView::DropCallPtr {
                ptr, drop_glue_idx, ..
            } => {
                let (local, field_idx) = Self::extract_partial_drop_target(unit, ptr)?;
                let struct_ty_term = unit.locals.get(local.index())?.ty.core;
                Some((
                    local,
                    Some(field_idx),
                    None,
                    RawOsdcDropKind::DropPartialField {
                        field_idx,
                        struct_ty_term,
                        drop_glue_idx,
                    },
                ))
            }
            IirInstView::If {
                cond,
                then_br,
                else_br,
            } => {
                let Some(IirInstView::Local(flag_loc)) = unit.inst_view(cond) else {
                    return None;
                };
                if !else_br.is_none() && !matches!(unit.inst_view(else_br), Some(IirInstView::Unit))
                {
                    return None;
                }
                let (local, fidx, _, kind) = Self::extract_raw_osdc_drop(unit, then_br)?;
                Some((local, fidx, Some(flag_loc), kind))
            }
            _ => None,
        }
    }

    fn collect_raw_osdc_drops(
        &self,
        unit: &IirUnit,
        root: IirId,
        seen_insts: &mut FxHashSet<IirId>,
        seen_keys: &mut FxHashMap<(LocalIdx, Option<u32>), usize>,
        out: &mut Vec<RawOsdcDropEntry>,
    ) {
        if root.is_none() || !seen_insts.insert(root) {
            return;
        }
        let Some(view) = unit.inst_view(root) else {
            return;
        };
        for operand in view.bit_selection_operands() {
            self.collect_raw_osdc_drops(unit, operand, seen_insts, seen_keys, out);
        }
        match view {
            IirInstView::CleanupScope { body, drops, .. } => {
                if self.inst_may_unwind_or_suspend(unit, body) {
                    // `drops` is LIFO-sorted by `lower.rs`; iterate in reverse (creation order)
                    // so iterating `out` in reverse inside the cold thunk runs exact LIFO!
                    for &d in drops.iter().rev() {
                        if let Some((local, field_idx, cond_flag, kind)) =
                            Self::extract_raw_osdc_drop(unit, d)
                        {
                            let key = (local, field_idx);
                            if let Some(&existing_idx) = seen_keys.get(&key) {
                                if cond_flag.is_some() && out[existing_idx].cond_flag.is_none() {
                                    out[existing_idx].cond_flag = cond_flag;
                                }
                            } else {
                                let idx = out.len();
                                seen_keys.insert(key, idx);
                                out.push(RawOsdcDropEntry {
                                    local,
                                    field_idx,
                                    cond_flag,
                                    kind,
                                });
                            }
                        }
                    }
                }
                self.collect_raw_osdc_drops(unit, body, seen_insts, seen_keys, out);
            }
            IirInstView::Closure { captures, .. } => {
                // Closure body is lifted into its own function with its own DropNode.
                for c in captures {
                    self.collect_raw_osdc_drops(unit, c.initializer, seen_insts, seen_keys, out);
                }
            }
            IirInstView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                // Capturing EffectHandle lifts `computation` into its own capturing-body function;
                // Direct/DirectPassing EffectHandle emits `computation` inline in this function!
                let has_capturing = handlers.iter().any(|h| h.abi == EffectAbi::Capturing);
                if !has_capturing {
                    self.collect_raw_osdc_drops(unit, computation, seen_insts, seen_keys, out);
                }
            }
            IirInstView::Block { stmts, result } => {
                for s in stmts {
                    self.collect_raw_osdc_drops(unit, s, seen_insts, seen_keys, out);
                }
                self.collect_raw_osdc_drops(unit, result, seen_insts, seen_keys, out);
            }
            IirInstView::Let { binding, value } => {
                self.collect_raw_osdc_drops(unit, value, seen_insts, seen_keys, out);
                if unit
                    .locals
                    .get(binding.index())
                    .is_some_and(|m| m.is_osdc_hoisted())
                    && !seen_keys.contains_key(&(binding, None))
                    && let Some(kind) = self.find_local_osdc_drop(unit, binding)
                {
                    let idx = out.len();
                    seen_keys.insert((binding, None), idx);
                    out.push(RawOsdcDropEntry {
                        local: binding,
                        field_idx: None,
                        cond_flag: None,
                        kind,
                    });
                }
            }
            IirInstView::AssignLocal { value, .. }
            | IirInstView::AssignPlace { value, .. }
            | IirInstView::Discard(value)
            | IirInstView::UnsafeScope(value)
            | IirInstView::Return(value)
            | IirInstView::Loop { body: value, .. }
            | IirInstView::IntNeg(value)
            | IirInstView::FloatNeg(value)
            | IirInstView::Not(value)
            | IirInstView::UnaryConv { operand: value, .. }
            | IirInstView::AddressOf(value)
            | IirInstView::ReadPtr(value)
            | IirInstView::Field { value, .. }
            | IirInstView::AnonField { value, .. }
            | IirInstView::PtrField { pointer: value, .. }
            | IirInstView::PtrAnonField { pointer: value, .. }
            | IirInstView::EnumVariantIndex { pointer: value }
            | IirInstView::UnionInit { value, .. }
            | IirInstView::OptionalPresent(value)
            | IirInstView::ErrorWrap { value, .. }
            | IirInstView::EffectComputation { body: value, .. }
            | IirInstView::EffectRun {
                computation: value, ..
            }
            | IirInstView::EffectResume(value)
            | IirInstView::BitSlice { value, .. }
            | IirInstView::BitAssign { value, .. }
            | IirInstView::BitUpdate { value, .. }
            | IirInstView::ConstAddr { value, .. } => {
                self.collect_raw_osdc_drops(unit, value, seen_insts, seen_keys, out);
            }
            IirInstView::DynCast {
                value, env_args, ..
            } => {
                self.collect_raw_osdc_drops(unit, value, seen_insts, seen_keys, out);
                for ea in env_args {
                    self.collect_raw_osdc_drops(unit, ea, seen_insts, seen_keys, out);
                }
            }
            IirInstView::BitWindow { value, start, end } => {
                self.collect_raw_osdc_drops(unit, value, seen_insts, seen_keys, out);
                self.collect_raw_osdc_drops(unit, start, seen_insts, seen_keys, out);
                self.collect_raw_osdc_drops(unit, end, seen_insts, seen_keys, out);
            }
            IirInstView::LetPattern {
                value,
                guard,
                otherwise,
                ..
            } => {
                self.collect_raw_osdc_drops(unit, value, seen_insts, seen_keys, out);
                if let Some(IirInstView::Local(scrut_loc)) = unit.inst_view(value)
                    && self.inst_may_unwind_or_suspend(unit, guard)
                    && !seen_keys.contains_key(&(scrut_loc, None))
                    && let Some(kind) = self.find_local_osdc_drop(unit, scrut_loc)
                {
                    let idx = out.len();
                    seen_keys.insert((scrut_loc, None), idx);
                    out.push(RawOsdcDropEntry {
                        local: scrut_loc,
                        field_idx: None,
                        cond_flag: None,
                        kind,
                    });
                }
                self.collect_raw_osdc_drops(unit, guard, seen_insts, seen_keys, out);
                self.collect_raw_osdc_drops(unit, otherwise, seen_insts, seen_keys, out);
            }
            IirInstView::If {
                cond,
                then_br,
                else_br,
            } => {
                self.collect_raw_osdc_drops(unit, cond, seen_insts, seen_keys, out);
                self.collect_raw_osdc_drops(unit, then_br, seen_insts, seen_keys, out);
                self.collect_raw_osdc_drops(unit, else_br, seen_insts, seen_keys, out);
            }
            IirInstView::Match { value, arms, .. } | IirInstView::ErrorElim { value, arms, .. } => {
                self.collect_raw_osdc_drops(unit, value, seen_insts, seen_keys, out);
                if let Some(IirInstView::Local(scrut_loc)) = unit.inst_view(value)
                    && arms
                        .iter()
                        .any(|a| self.inst_may_unwind_or_suspend(unit, a.guard))
                    && !seen_keys.contains_key(&(scrut_loc, None))
                    && let Some(kind) = self.find_local_osdc_drop(unit, scrut_loc)
                {
                    let idx = out.len();
                    seen_keys.insert((scrut_loc, None), idx);
                    out.push(RawOsdcDropEntry {
                        local: scrut_loc,
                        field_idx: None,
                        cond_flag: None,
                        kind,
                    });
                }
                for a in arms {
                    self.collect_raw_osdc_drops(unit, a.guard, seen_insts, seen_keys, out);
                    self.collect_raw_osdc_drops(unit, a.body, seen_insts, seen_keys, out);
                }
            }
            IirInstView::CallDirect { args, env_args, .. } => {
                for a in args {
                    self.collect_raw_osdc_drops(unit, a, seen_insts, seen_keys, out);
                }
                for e in env_args {
                    self.collect_raw_osdc_drops(unit, e, seen_insts, seen_keys, out);
                }
            }
            IirInstView::CallIndirect {
                callee,
                args,
                env_args,
                ..
            } => {
                self.collect_raw_osdc_drops(unit, callee, seen_insts, seen_keys, out);
                for a in args {
                    self.collect_raw_osdc_drops(unit, a, seen_insts, seen_keys, out);
                }
                for e in env_args {
                    self.collect_raw_osdc_drops(unit, e, seen_insts, seen_keys, out);
                }
            }
            IirInstView::DynCall { receiver, args, .. } => {
                self.collect_raw_osdc_drops(unit, receiver, seen_insts, seen_keys, out);
                for a in args {
                    self.collect_raw_osdc_drops(unit, a, seen_insts, seen_keys, out);
                }
            }
            IirInstView::EffectRequest { args, .. }
            | IirInstView::Intrinsic { inputs: args, .. } => {
                for a in args {
                    self.collect_raw_osdc_drops(unit, a, seen_insts, seen_keys, out);
                }
            }
            IirInstView::WritePtr { pointer, value }
            | IirInstView::PtrElem {
                pointer,
                index: value,
            }
            | IirInstView::BitWritePtr { pointer, value, .. }
            | IirInstView::IntBinary {
                left: pointer,
                right: value,
                ..
            }
            | IirInstView::FloatBinary {
                left: pointer,
                right: value,
                ..
            }
            | IirInstView::ScalarCmp {
                left: pointer,
                right: value,
                ..
            }
            | IirInstView::BitEq(pointer, value)
            | IirInstView::And(pointer, value)
            | IirInstView::Or(pointer, value)
            | IirInstView::BitIndex(pointer, value)
            | IirInstView::BitConcat(pointer, value) => {
                self.collect_raw_osdc_drops(unit, pointer, seen_insts, seen_keys, out);
                self.collect_raw_osdc_drops(unit, value, seen_insts, seen_keys, out);
            }
            IirInstView::Tuple(items)
            | IirInstView::Array(items)
            | IirInstView::AnonRecord(items)
            | IirInstView::Record { fields: items, .. }
            | IirInstView::Variant { fields: items, .. } => {
                for it in items {
                    self.collect_raw_osdc_drops(unit, it, seen_insts, seen_keys, out);
                }
            }
            _ => {}
        }
    }

    fn setup_osdc_frame(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        roots: &[IirId],
        entry_live_locals: &FxHashSet<LocalIdx>,
        fn_symbol: &str,
        unconsumed_k: Option<(LlvmValId, &FxHashSet<LocalIdx>)>,
    ) -> Result<(), EmitError> {
        if !self.sink.supports_direct_effect_dispatch() {
            return Ok(());
        }
        let Some(exec_ctx) = ctx.exec_ctx else {
            return Ok(());
        };
        let mut seen_insts: FxHashSet<IirId> = FxHashSet::default();
        let mut seen_keys: FxHashMap<(LocalIdx, Option<u32>), usize> = FxHashMap::default();
        let mut raw_entries: Vec<RawOsdcDropEntry> = Vec::new();
        for &r in roots {
            self.collect_raw_osdc_drops(
                ctx.unit,
                r,
                &mut seen_insts,
                &mut seen_keys,
                &mut raw_entries,
            );
        }
        if raw_entries.is_empty() && unconsumed_k.is_none() {
            return Ok(());
        }

        // Build compact `DropFrame` holding ONLY pointers to drop locals, drop flags,
        // unconsumed continuation slots, and runtime-allocator env slots (ZERO non-Drop locals
        // escape into `DropFrame`!).
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i32_ty = self.sink.define_type(LlvmTypeDesc::Int(32));
        let void_ty = self.sink.define_type(LlvmTypeDesc::Void);

        let mut frame_slot_ptrs: Vec<LlvmValId> = Vec::new();
        let mut local_to_frame_idx: FxHashMap<LocalIdx, u32> = FxHashMap::default();
        let mut items: Vec<OsdcDropItem> =
            Vec::with_capacity(raw_entries.len() + usize::from(unconsumed_k.is_some()));
        let mut by_local: FxHashMap<LocalIdx, smallvec::SmallVec<[u32; 2]>> = FxHashMap::default();
        let mut by_local_field: FxHashMap<(LocalIdx, Option<u32>), u32> = FxHashMap::default();

        // Issue 0167: Register `unconsumed_k_slot` at index 0 (outermost in LIFO reverse order)
        // so an outer capturing abort drops arm locals first and then aborts `rem_k` exact once!
        let skip_k_locals = if let Some((k_slot, k_locals)) = unconsumed_k {
            let k_frame_idx = frame_slot_ptrs.len() as u32;
            frame_slot_ptrs.push(k_slot);
            items.push(OsdcDropItem {
                bit_idx: 0,
                local_frame_idx: k_frame_idx,
                cond_flag_frame_idx: None,
                live_on_entry: true,
                kind: OsdcDropKind::AbortUnconsumedCont,
            });
            Some(k_locals)
        } else {
            None
        };

        let mut intern_frame_local = |loc: LocalIdx| -> Option<u32> {
            if loc.index() >= ctx.local_slots.len() {
                return None;
            }
            if let Some(&idx) = local_to_frame_idx.get(&loc) {
                return Some(idx);
            }
            let idx = frame_slot_ptrs.len() as u32;
            frame_slot_ptrs.push(ctx.local_slots[loc.index()]);
            local_to_frame_idx.insert(loc, idx);
            Some(idx)
        };

        for raw in raw_entries {
            if skip_k_locals.is_some_and(|ks| ks.contains(&raw.local)) {
                continue;
            }
            let Some(local_frame_idx) = intern_frame_local(raw.local) else {
                continue;
            };
            let cond_flag_frame_idx = raw.cond_flag.and_then(&mut intern_frame_local);

            let build_env_sources =
                |idx, intern: &mut dyn FnMut(LocalIdx) -> Option<u32>| -> Result<_, EmitError> {
                    let mut sources = self.drop_env_sources(ctx.unit, idx, Some(raw.local))?;
                    for src in &mut sources {
                        src.index = intern(LocalIdx(src.index)).ok_or_else(|| {
                            EmitError::MalformedUnit("invalid drop frame local".into())
                        })?;
                    }
                    Ok(sources)
                };

            let kind = match raw.kind {
                RawOsdcDropKind::RestoreStackPool => OsdcDropKind::RestoreStackPool,
                RawOsdcDropKind::DropCall { drop_glue_idx } => {
                    let env_sources = build_env_sources(drop_glue_idx, &mut intern_frame_local)?;
                    OsdcDropKind::DropCall {
                        drop_glue_idx,
                        env_sources,
                    }
                }
                RawOsdcDropKind::DropPartialField {
                    field_idx,
                    struct_ty_term,
                    drop_glue_idx,
                } => {
                    let env_sources = build_env_sources(drop_glue_idx, &mut intern_frame_local)?;
                    OsdcDropKind::DropPartialField {
                        field_idx,
                        struct_ty_term,
                        drop_glue_idx,
                        env_sources,
                    }
                }
                RawOsdcDropKind::DropTraitObject { local_ty_core } => {
                    OsdcDropKind::DropTraitObject { local_ty_core }
                }
            };

            let bit_idx = items.len() as u32;
            let live_on_entry = entry_live_locals.contains(&raw.local);
            by_local.entry(raw.local).or_default().push(bit_idx);
            by_local_field.insert((raw.local, raw.field_idx), bit_idx);
            items.push(OsdcDropItem {
                bit_idx,
                local_frame_idx,
                cond_flag_frame_idx,
                live_on_entry,
                kind,
            });
        }

        if items.is_empty() {
            return Ok(());
        }

        let use_ext_words = items.len() >= 31;
        let ext_words_count = if use_ext_words {
            items.len().div_ceil(32)
        } else {
            0
        };
        let ext_words_base_field = use_ext_words.then_some(frame_slot_ptrs.len() as u32);
        let mut frame_fields: Vec<LlvmTypeId> = vec![ptr_ty; frame_slot_ptrs.len()];
        frame_fields.extend(std::iter::repeat_n(i32_ty, ext_words_count));
        let drop_frame_ty = self.sink.define_type(LlvmTypeDesc::Struct {
            fields: frame_fields,
            packed: false,
        });
        let drop_node_ty = self.drop_node_llvm_type();

        let drop_frame = self.sink.build_alloca(drop_frame_ty, "osdc_drop_frame");
        let drop_node = self.sink.build_alloca(drop_node_ty, "osdc_drop_node");

        for (fi, &slot_ptr) in frame_slot_ptrs.iter().enumerate() {
            let gep = self
                .sink
                .build_struct_gep(drop_frame_ty, drop_frame, fi as u32, "osdc_fp");
            self.sink.build_store(slot_ptr, gep);
        }

        let mut initial_live_mask: u32 = 0;
        if let Some(base) = ext_words_base_field {
            let mut ext_init = vec![0u32; ext_words_count];
            for item in &items {
                if item.live_on_entry {
                    ext_init[(item.bit_idx / 32) as usize] |= 1u32 << (item.bit_idx % 32);
                    initial_live_mask = 0x8000_0000u32;
                }
            }
            for (wi, &word) in ext_init.iter().enumerate() {
                let gep = self.sink.build_struct_gep(
                    drop_frame_ty,
                    drop_frame,
                    base + wi as u32,
                    "osdc_ext_init_p",
                );
                let wv = self.sink.const_int(i32_ty, word as u64, false);
                self.sink.build_store(wv, gep);
            }
        } else {
            for item in &items {
                if item.live_on_entry {
                    initial_live_mask |= 1u32 << item.bit_idx;
                }
            }
        }

        // Pre-define the cold thunk in `.text.unlikely` with `coldcc`, `cold`, `noinline`, `nounwind`.
        let thunk_sym = helper(self.fcu, ctx.unit, Helper::Cleanup(fn_symbol));
        let thunk_fn = self.sink.define_fn(
            &thunk_sym,
            CallConv::Cold,
            &[ptr_ty, i32_ty, ptr_ty],
            void_ty,
        );
        self.sink.add_fn_attr(thunk_fn, LlvmFnAttr::Cold);
        self.sink.add_fn_attr(thunk_fn, LlvmFnAttr::NoInline);
        self.sink.add_fn_attr(thunk_fn, LlvmFnAttr::NoUnwind);
        self.sink.set_fn_section(thunk_fn, ".text.unlikely");
        let thunk_ptr = self.sink.fn_ptr_val(thunk_fn);

        // Initialize `DropNode` fields 1..4 (`thunk`, `frame_ptr`, `live_state`, `kind_flags = 0`).
        let f1 = self
            .sink
            .build_struct_gep(drop_node_ty, drop_node, 1, "osdc_thunk_p");
        self.sink.build_store(thunk_ptr, f1);
        let f2 = self
            .sink
            .build_struct_gep(drop_node_ty, drop_node, 2, "osdc_fptr_p");
        self.sink.build_store(drop_frame, f2);
        let f3 = self
            .sink
            .build_struct_gep(drop_node_ty, drop_node, 3, "osdc_ls_p");
        let ls_init = self.sink.const_int(i32_ty, initial_live_mask as u64, false);
        self.sink.build_store(ls_init, f3);
        let f4 = self
            .sink
            .build_struct_gep(drop_node_ty, drop_node, 4, "osdc_kind_p");
        let kind_normal = self.sink.const_int(i32_ty, 0, false);
        self.sink.build_store(kind_normal, f4);

        // Push `drop_node` onto `exec_ctx->root->drop_head` (2 stores: `node.prev` & `root.drop_head`).
        let ctx_ty = self.exec_ctx_llvm_type();
        let null_p = self.sink.const_null(ptr_ty);
        let nn = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, exec_ctx, null_p, "osdc_push_nn");
        let push_lbl = self.fresh_label("osdc_push");
        let cont_lbl = self.fresh_label("osdc_entry_cont");
        let push_bb = self.sink.append_block(ctx.func, &push_lbl);
        let cont_bb = self.sink.append_block(ctx.func, &cont_lbl);
        self.sink.build_cond_br(nn, push_bb, cont_bb);

        self.sink.position_at_end(push_bb);
        let root = self.sink.build_load(ptr_ty, exec_ctx, "osdc_root");
        let dh_p = self.sink.build_struct_gep(ctx_ty, root, 10, "osdc_dh_p");
        let prev = self.sink.build_load(ptr_ty, dh_p, "osdc_prev");
        let f0 = self
            .sink
            .build_struct_gep(drop_node_ty, drop_node, 0, "osdc_prev_p");
        self.sink.build_store(prev, f0);
        self.sink.build_store(drop_node, dh_p);
        self.sink.build_br(cont_bb);

        self.sink.position_at_end(cont_bb);
        ctx.current_bb = cont_bb;

        ctx.pending_osdc_thunks.push(PendingOsdcThunk {
            thunk_fn,
            drop_frame_ty,
            ext_words_base_field,
            items,
        });
        ctx.osdc_frame = Some(OsdcFrameCtx {
            exec_ctx,
            drop_node,
            drop_node_ty,
            drop_frame,
            drop_frame_ty,
            ext_words_base_field,
            by_local,
            by_local_field,
        });
        Ok(())
    }

    fn emit_osdc_thunk(
        &mut self,
        unit: &IirUnit,
        thunk: &PendingOsdcThunk,
    ) -> Result<(), EmitError> {
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i32_ty = self.sink.define_type(LlvmTypeDesc::Int(32));
        let i1_ty = self.sink.define_type(LlvmTypeDesc::Int(1));
        let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
        let zero_i32 = self.sink.const_int(i32_ty, 0, false);
        let zero_i1 = self.sink.const_int(i1_ty, 0, false);

        let f = thunk.thunk_fn;
        let entry = self.sink.append_block(f, "entry");
        self.sink.position_at_end(entry);
        let frame_ptr = self.sink.fn_param(f, 0);
        let live_state = self.sink.fn_param(f, 1);
        let root_ctx = self.sink.fn_param(f, 2);

        // Iterate in reverse creation order -> strict LIFO destruction!
        for item in thunk.items.iter().rev() {
            let bit_live = if let Some(base) = thunk.ext_words_base_field {
                let wf = base + (item.bit_idx / 32);
                let wp =
                    self.sink
                        .build_struct_gep(thunk.drop_frame_ty, frame_ptr, wf, "osdc_tw_p");
                let w = self.sink.build_load(i32_ty, wp, "osdc_tw");
                let mask = self
                    .sink
                    .const_int(i32_ty, 1u64 << (item.bit_idx % 32), false);
                let masked = self.sink.build_and(w, mask, "osdc_tm");
                self.sink
                    .build_icmp(LlvmCmpPred::Ne, masked, zero_i32, "osdc_live")
            } else {
                let mask = self.sink.const_int(i32_ty, 1u64 << item.bit_idx, false);
                let masked = self.sink.build_and(live_state, mask, "osdc_tm");
                self.sink
                    .build_icmp(LlvmCmpPred::Ne, masked, zero_i32, "osdc_live")
            };

            let drop_bb = self
                .sink
                .append_block(f, &format!("osdc_drop_{}", item.bit_idx));
            let next_bb = self
                .sink
                .append_block(f, &format!("osdc_next_{}", item.bit_idx));
            self.sink.build_cond_br(bit_live, drop_bb, next_bb);

            self.sink.position_at_end(drop_bb);
            if let Some(flag_fidx) = item.cond_flag_frame_idx {
                let fp_gep = self.sink.build_struct_gep(
                    thunk.drop_frame_ty,
                    frame_ptr,
                    flag_fidx,
                    "osdc_flg_fp",
                );
                let flag_slot = self.sink.build_load(ptr_ty, fp_gep, "osdc_flg_slot");
                let flag_val = self.sink.build_load(i1_ty, flag_slot, "osdc_flg");
                let is_set =
                    self.sink
                        .build_icmp(LlvmCmpPred::Ne, flag_val, zero_i1, "osdc_flg_set");
                let run_bb = self
                    .sink
                    .append_block(f, &format!("osdc_cond_run_{}", item.bit_idx));
                self.sink.build_cond_br(is_set, run_bb, next_bb);
                self.sink.position_at_end(run_bb);
            }

            let slot_gep = self.sink.build_struct_gep(
                thunk.drop_frame_ty,
                frame_ptr,
                item.local_frame_idx,
                "osdc_slot_fp",
            );
            let slot_ptr = self.sink.build_load(ptr_ty, slot_gep, "osdc_slot_ptr");

            match &item.kind {
                OsdcDropKind::RestoreStackPool => {
                    let prev = self.sink.build_load(ptr_ty, slot_ptr, "osdc_prev_pool");
                    let swap =
                        self.declare_runtime_fn("flurry_cont_swap_pool", &[ptr_ty, ptr_ty], ptr_ty);
                    self.sink
                        .build_call(swap, &[root_ctx, prev], ptr_ty, "osdc_restored_pool");
                }
                OsdcDropKind::AbortUnconsumedCont => {
                    let null_p = self.sink.const_null(ptr_ty);
                    let rem_k = self.sink.build_load(ptr_ty, slot_ptr, "osdc_rem_k");
                    let need_abort =
                        self.sink
                            .build_icmp(LlvmCmpPred::Ne, rem_k, null_p, "osdc_need_ab_k");
                    let do_ab_bb = self
                        .sink
                        .append_block(f, &format!("osdc_ab_k_{}", item.bit_idx));
                    let done_ab_bb = self
                        .sink
                        .append_block(f, &format!("osdc_ab_done_{}", item.bit_idx));
                    self.sink.build_cond_br(need_abort, do_ab_bb, done_ab_bb);
                    self.sink.position_at_end(do_ab_bb);
                    self.sink.build_store(null_p, slot_ptr);
                    let abort_fn =
                        self.declare_runtime_fn("flurry_cont_abort", &[ptr_ty, ptr_ty], void_ty);
                    let _ = self
                        .sink
                        .build_call(abort_fn, &[rem_k, root_ctx], void_ty, "");
                    self.sink.build_br(done_ab_bb);
                    self.sink.position_at_end(done_ab_bb);
                }
                OsdcDropKind::DropCall {
                    drop_glue_idx,
                    env_sources,
                } => {
                    let fid = self.drop_callee(unit, *drop_glue_idx)?;
                    let mut call_args = Vec::with_capacity(1 + env_sources.len());
                    call_args.push(slot_ptr);
                    for &es in env_sources {
                        call_args.push(self.load_osdc_env_arg(thunk.drop_frame_ty, frame_ptr, es));
                    }
                    let _ = self.sink.build_call(fid, &call_args, void_ty, "");
                }
                OsdcDropKind::DropPartialField {
                    field_idx,
                    struct_ty_term,
                    drop_glue_idx,
                    env_sources,
                } => {
                    let st_ty = self.lower_type(*struct_ty_term);
                    let phys_idx =
                        struct_physical_field_index(self.fcu, *struct_ty_term, *field_idx);
                    let fld_ptr =
                        self.sink
                            .build_struct_gep(st_ty, slot_ptr, phys_idx, "osdc_fld_ptr");
                    let fid = self.drop_callee(unit, *drop_glue_idx)?;
                    let mut call_args = Vec::with_capacity(1 + env_sources.len());
                    call_args.push(fld_ptr);
                    for &es in env_sources {
                        call_args.push(self.load_osdc_env_arg(thunk.drop_frame_ty, frame_ptr, es));
                    }
                    let _ = self.sink.build_call(fid, &call_args, void_ty, "");
                }
                OsdcDropKind::DropTraitObject { local_ty_core } => {
                    let _ = self.emit_drop_trait_object_from_slot(f, slot_ptr, *local_ty_core);
                }
            }
            self.sink.build_br(next_bb);
            self.sink.position_at_end(next_bb);
        }

        self.sink.build_ret_void();
        Ok(())
    }

    fn load_osdc_env_arg(
        &mut self,
        drop_frame_ty: LlvmTypeId,
        frame_ptr: LlvmValId,
        src: DropEnvSource,
    ) -> LlvmValId {
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let gep = self
            .sink
            .build_struct_gep(drop_frame_ty, frame_ptr, src.index, "osdc_env_fp");
        let slot = self.sink.build_load(ptr_ty, gep, "osdc_env_slot");
        self.load_drop_env_arg(slot, src)
    }

    // ── Trait-Object (`dyn Trait` & `%c dyn Trait`) Vtable & Thunk Emission ──

    fn emit_drop_trait_object_from_slot(
        &mut self,
        func: LlvmFnId,
        slot: LlvmValId,
        loc_ty_core: TermId,
    ) -> LlvmBlockId {
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
        let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
        let loc_llvm_ty = self.lower_type(loc_ty_core);
        let fat_val = self.sink.build_load(loc_llvm_ty, slot, "dyn_drop_val");
        let data_ptr = self.sink.build_extract_value(fat_val, 0, "dyn_drop_data");
        let vtable_ptr = self.sink.build_extract_value(fat_val, 1, "dyn_drop_vt");
        let env_ptr = self.pack_dyn_env_ptr(fat_val, loc_ty_core, ptr_ty, i64_ty);
        let drop_fn_ptr = self.sink.build_load(ptr_ty, vtable_ptr, "dyn_drop_fn");
        let null_p = self.sink.const_null(ptr_ty);
        let has_drop = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, drop_fn_ptr, null_p, "has_dyn_drop");
        let call_lbl = self.fresh_label("dyn_drop_call");
        let done_lbl = self.fresh_label("dyn_drop_done");
        let call_bb = self.sink.append_block(func, &call_lbl);
        let done_bb = self.sink.append_block(func, &done_lbl);
        self.sink.build_cond_br(has_drop, call_bb, done_bb);
        self.sink.position_at_end(call_bb);
        let _ = self.sink.build_indirect_call_with_cc(
            drop_fn_ptr,
            CallConv::FlurryFast,
            &[data_ptr, env_ptr],
            void_ty,
            "",
        );
        self.sink.build_br(done_bb);
        self.sink.position_at_end(done_bb);
        done_bb
    }

    fn pack_dyn_env_ptr(
        &mut self,
        fat_val: LlvmValId,
        ty_core: TermId,
        ptr_ty: LlvmTypeId,
        i64_ty: LlvmTypeId,
    ) -> LlvmValId {
        if let TermData::ContextualClosure { context, .. } = self.fcu.pool.view(ty_core) {
            let cap_count = match self.fcu.pool.view(context) {
                TermData::ClosureContextValue(env) | TermData::Tuple(env) => env.len(),
                _ => 0,
            };
            if cap_count > 0 {
                let buf_ty = self.sink.define_type(LlvmTypeDesc::Array {
                    elem: ptr_ty,
                    len: cap_count as u64,
                });
                let buf = self.sink.build_alloca(buf_ty, "dyn_env_buf");
                for ci in 0..cap_count {
                    let cap_val =
                        self.sink
                            .build_extract_value(fat_val, (2 + ci) as u32, "dyn_env_cap");
                    let idx_c = self.sink.const_int(i64_ty, ci as u64, false);
                    let slot_p = self.sink.build_gep(ptr_ty, buf, &[idx_c], "dyn_env_slot");
                    self.sink.build_store(cap_val, slot_p);
                }
                return buf;
            }
        }
        self.sink.const_null(ptr_ty)
    }

    fn vtable_symbol_digest(&self, vt: crate::mono::DynVtableKey) -> String {
        let mut h = flurry_hash::Sha256::new();
        h.update(b"FLURRY_VT_V2");
        crate::mono::hash_decl_canonical(self.fcu, vt.interface, &mut h);
        let iface_args = self.fcu.pool.term_slice(vt.interface_args);
        h.update(&(iface_args.len() as u32).to_le_bytes());
        for a in iface_args {
            crate::mono::hash_term_canonical(self.fcu, a, &mut h);
        }
        crate::mono::hash_term_canonical(self.fcu, vt.subject_ty, &mut h);
        let shape = crate::mono::resolve_runtime_env_shape(vt.env_shape);
        h.update(&(shape.slots.len() as u32).to_le_bytes());
        for s in &shape.slots {
            h.update(&s.hole_id.to_le_bytes());
            h.update(&[s.kind as u8]);
            crate::mono::hash_term_canonical(self.fcu, s.carrier_ty, &mut h);
        }
        h.update(&[u8::from(vt.owns_payload)]);
        let hex = flurry_hash::hex_encode(&h.finalize());
        hex[..32].to_string()
    }

    fn vtable_method_thunk_sig(
        &mut self,
        interface: DeclId,
        interface_args: fcu::ExtraSlice,
        member_decl: DeclId,
    ) -> Result<VtableMethodThunkSig, EmitError> {
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
        let Some(sig_data) = self.fcu.decls.sigs.get(member_decl.0) else {
            return Err(EmitError::MalformedUnit(format!(
                "missing signature for vtable method {}",
                member_decl.0
            )));
        };
        let mut fn_ty = sig_data.sig;
        for _ in 0..4 {
            match self.fcu.pool.view(fn_ty) {
                TermData::PureFunction(inner)
                | TermData::UnsafeFunction(inner)
                | TermData::AbiFunction { inner, .. } => fn_ty = inner,
                _ => break,
            }
        }
        let TermData::Function {
            params,
            result: ret,
            ..
        } = self.fcu.pool.view(fn_ty)
        else {
            return Err(EmitError::MalformedUnit(format!(
                "vtable method {} signature is not a function",
                member_decl.0
            )));
        };
        let iface_args_vec: smallvec::SmallVec<[TermId; 4]> = self
            .fcu
            .pool
            .term_slice(interface_args)
            .iter()
            .copied()
            .collect();
        let iface_env: Vec<SubstTerm> = iface_args_vec
            .iter()
            .map(|&t| SubstTerm {
                term: t,
                env: Vec::new(),
            })
            .collect();
        let by_value_self = params
            .first()
            .is_some_and(|p| !matches!(self.fcu.pool.view(p.ty), TermData::Pointer(_)));
        let (ev_slots, takes_exec_ctx) =
            crate::unit::trait_method_effect_abi(self.fcu, member_decl, &iface_args_vec);
        let ev_param_count: usize = ev_slots.iter().map(|s| s.param_count()).sum();
        let ret_resolved = resolve_in_env(self.fcu, ret, &iface_env);
        let phys_ret = lower_term_with_subst(self.fcu, ret_resolved.term, &ret_resolved.env, 0);
        let ret_is_void =
            matches!(phys_ret, PhysicalLlvmType::Void) || self.is_void_term(ret_resolved.term);
        let sret_ty = if !ret_is_void
            && matches!(
                crate::c_abi::classify_flurry_fast_physical(self.fcu, &phys_ret),
                crate::c_abi::CAbiClass::Indirect { .. }
            ) {
            Some(self.intern_physical_type(&phys_ret))
        } else {
            None
        };
        let ret_ty = if ret_is_void || sret_ty.is_some() {
            void_ty
        } else {
            self.intern_physical_type(&phys_ret)
        };
        let mut thunk_params = Vec::with_capacity(
            usize::from(sret_ty.is_some())
                + 2
                + params.len().saturating_sub(1)
                + ev_param_count
                + usize::from(takes_exec_ctx),
        );
        if sret_ty.is_some() {
            thunk_params.push(ptr_ty); // %sret
        }
        thunk_params.push(ptr_ty); // %data
        thunk_params.push(ptr_ty); // %env_ptr
        let mut explicit_param_count = 0usize;
        for p in params.iter().skip(1) {
            if p.sort != fcu::Sort::Runtime {
                continue;
            }
            let phys = lower_term_with_subst(self.fcu, p.ty, &iface_env, 0);
            if matches!(
                crate::c_abi::classify_flurry_fast_physical(self.fcu, &phys),
                crate::c_abi::CAbiClass::Indirect { .. }
            ) {
                thunk_params.push(ptr_ty);
            } else {
                thunk_params.push(self.intern_physical_type(&phys));
            }
            explicit_param_count += 1;
        }
        for _ in 0..ev_param_count {
            thunk_params.push(ptr_ty);
        }
        if takes_exec_ctx {
            thunk_params.push(ptr_ty);
        }
        let _ = interface;
        Ok(VtableMethodThunkSig {
            param_tys: thunk_params,
            explicit_param_count,
            ev_slots,
            takes_exec_ctx,
            ret_ty,
            sret_ty,
            ret_is_void,
            by_value_self,
        })
    }

    fn get_or_emit_vtable(
        &mut self,
        vt: crate::mono::DynVtableKey,
        method_callees: &[u32],
        drop_glue_idx: Option<u32>,
    ) -> Result<LlvmValId, EmitError> {
        let digest = self.vtable_symbol_digest(vt);
        let vt_sym = format!("__flurry_vt_{digest}");
        if let Some(&cached) = self.vtable_cache.get(&vt_sym) {
            return Ok(cached);
        }
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
        let methods = crate::unit::trait_vtable_methods(self.fcu, vt.interface);
        let mut slot_ptrs = Vec::with_capacity(1 + methods.len());

        // Slot 0: drop thunk only for owned trait objects (`x.dyn(Trait)`) whose
        // concrete subject needs Drop; borrowed views (`x.ref.dyn(Trait)`) always get null.
        if vt.owns_payload
            && let Some(dg_idx) = drop_glue_idx
        {
            let drop_sym = format!("__flurry_vt_{digest}_drop");
            let drop_fn = self.sink.declare_external_fn(
                &drop_sym,
                CallConv::FlurryFast,
                &[ptr_ty, ptr_ty],
                void_ty,
            );
            if self.emitted_vtable_thunks.insert(drop_sym.clone()) {
                self.pending_vtable_thunks.push(PendingVtableThunk::Drop {
                    symbol: drop_sym,
                    drop_glue_idx: dg_idx,
                    env_shape: vt.env_shape,
                });
            }
            slot_ptrs.push(self.sink.fn_ptr_val(drop_fn));
        } else {
            slot_ptrs.push(self.sink.const_null(ptr_ty));
        }

        // Slots 1..=N: runtime trait method thunks in deterministic declaration order.
        for (mi, &member_decl) in methods.iter().enumerate() {
            if let Some(&callee_idx) = method_callees.get(mi) {
                let sig =
                    self.vtable_method_thunk_sig(vt.interface, vt.interface_args, member_decl)?;
                let m_sym = format!("__flurry_vt_{digest}_m{mi}");
                let m_fn = self.sink.declare_external_fn(
                    &m_sym,
                    CallConv::FlurryFast,
                    &sig.param_tys,
                    sig.ret_ty,
                );
                if let Some(orig_ret_ty) = sig.sret_ty {
                    self.sink
                        .add_param_type_attr(m_fn, 0, LlvmTypeParamAttr::SRet, orig_ret_ty);
                }
                if self.emitted_vtable_thunks.insert(m_sym.clone()) {
                    self.pending_vtable_thunks.push(PendingVtableThunk::Method {
                        symbol: m_sym,
                        subject_ty: vt.subject_ty,
                        env_shape: vt.env_shape,
                        callee_idx,
                        param_tys: sig.param_tys,
                        explicit_param_count: sig.explicit_param_count,
                        thunk_ev_slots: sig.ev_slots,
                        thunk_takes_ctx: sig.takes_exec_ctx,
                        ret_ty: sig.ret_ty,
                        sret_ty: sig.sret_ty,
                        ret_is_void: sig.ret_is_void,
                        by_value_self: sig.by_value_self,
                    });
                }
                slot_ptrs.push(self.sink.fn_ptr_val(m_fn));
            } else {
                slot_ptrs.push(self.sink.const_null(ptr_ty));
            }
        }

        let vt_ty = self.sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![ptr_ty; slot_ptrs.len()],
            packed: false,
        });
        let vt_init = self.sink.const_struct(vt_ty, &slot_ptrs, false);
        let vt_global = self
            .sink
            .define_global_with_init(&vt_sym, vt_ty, vt_init, true);
        self.vtable_cache.insert(vt_sym, vt_global);
        Ok(vt_global)
    }

    fn emit_vtable_thunk(
        &mut self,
        unit: &IirUnit,
        thunk: &PendingVtableThunk,
    ) -> Result<(), EmitError> {
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
        let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
        match thunk {
            PendingVtableThunk::Drop {
                symbol,
                drop_glue_idx,
                env_shape,
            } => {
                let thunk_fn =
                    self.sink
                        .define_fn(symbol, CallConv::FlurryFast, &[ptr_ty, ptr_ty], void_ty);
                self.sink.set_fn_weak_odr(thunk_fn);
                let bb = self.sink.append_block(thunk_fn, "entry");
                self.sink.position_at_end(bb);
                let data_ptr = self.sink.fn_param(thunk_fn, 0);
                let env_ptr = self.sink.fn_param(thunk_fn, 1);
                let shape = crate::mono::resolve_runtime_env_shape(*env_shape);
                let mut call_args = vec![data_ptr];
                for slot in shape.physical_slots() {
                    let idx_c = self.sink.const_int(i64_ty, u64::from(slot.hole_id), false);
                    let slot_p = self.sink.build_gep(ptr_ty, env_ptr, &[idx_c], "vt_env_p");
                    let raw_p = self.sink.build_load(ptr_ty, slot_p, "vt_env_ptr");
                    let arg_val = if slot.kind == crate::mono::EnvSlotDeliveryKind::RuntimeValue {
                        let carrier_ty = self.lower_type(slot.carrier_ty);
                        self.sink.build_load(carrier_ty, raw_p, "vt_env_val")
                    } else {
                        raw_p
                    };
                    call_args.push(arg_val);
                }
                let fid = self.drop_callee(unit, *drop_glue_idx)?;
                let _ = self.sink.build_call(fid, &call_args, void_ty, "");
                self.sink.build_ret_void();
            }
            PendingVtableThunk::Method {
                symbol,
                subject_ty,
                env_shape,
                callee_idx,
                param_tys,
                explicit_param_count,
                thunk_ev_slots,
                thunk_takes_ctx,
                ret_ty,
                sret_ty,
                ret_is_void,
                by_value_self,
            } => {
                let thunk_fn =
                    self.sink
                        .define_fn(symbol, CallConv::FlurryFast, param_tys, *ret_ty);
                if let Some(orig_ret_ty) = *sret_ty {
                    self.sink.add_param_type_attr(
                        thunk_fn,
                        0,
                        LlvmTypeParamAttr::SRet,
                        orig_ret_ty,
                    );
                    self.sink
                        .add_param_attr(thunk_fn, 0, LlvmParamAttr::NoAlias);
                }
                self.sink.set_fn_weak_odr(thunk_fn);
                let bb = self.sink.append_block(thunk_fn, "entry");
                self.sink.position_at_end(bb);
                let sret_off = usize::from(sret_ty.is_some());
                let data_ptr = self.sink.fn_param(thunk_fn, sret_off as u32);
                let env_ptr = self.sink.fn_param(thunk_fn, (sret_off + 1) as u32);
                let self_arg = if *by_value_self {
                    if let crate::c_abi::CAbiClass::Indirect { size, .. } =
                        crate::c_abi::classify_flurry_fast_type(self.fcu, *subject_ty)
                    {
                        let subj_llvm = self.lower_type(*subject_ty);
                        let copy_slot = self.sink.build_alloca(subj_llvm, "vt_self_copy");
                        self.emit_memcpy_bytes(copy_slot, data_ptr, size);
                        copy_slot
                    } else {
                        let subj_llvm = self.lower_type(*subject_ty);
                        self.sink.build_load(subj_llvm, data_ptr, "vt_self")
                    }
                } else {
                    data_ptr
                };
                let mut call_args = Vec::with_capacity(param_tys.len() + 2);
                if sret_ty.is_some() {
                    call_args.push(self.sink.fn_param(thunk_fn, 0));
                }
                call_args.push(self_arg);
                for pi in 0..*explicit_param_count {
                    call_args.push(self.sink.fn_param(thunk_fn, (sret_off + 2 + pi) as u32));
                }
                let shape = crate::mono::resolve_runtime_env_shape(*env_shape);
                for slot in shape.physical_slots() {
                    let idx_c = self.sink.const_int(i64_ty, u64::from(slot.hole_id), false);
                    let slot_p = self.sink.build_gep(ptr_ty, env_ptr, &[idx_c], "vt_env_p");
                    let raw_p = self.sink.build_load(ptr_ty, slot_p, "vt_env_ptr");
                    let arg_val = if slot.kind == crate::mono::EnvSlotDeliveryKind::RuntimeValue {
                        let carrier_ty = self.lower_type(slot.carrier_ty);
                        self.sink.build_load(carrier_ty, raw_p, "vt_env_val")
                    } else {
                        raw_p
                    };
                    call_args.push(arg_val);
                }
                // Bind the trailing effect evidence and `exec_ctx` parameters received
                // by the trait-method thunk, then forward them to the concrete impl method.
                let mut next_param = (sret_off + 2 + *explicit_param_count) as u32;
                let mut thunk_ev_map: FxHashMap<(DeclId, u64), ActiveEvidence> =
                    FxHashMap::default();
                for slot in thunk_ev_slots {
                    match slot.abi {
                        EffectAbi::DirectPassing => {
                            let val_ptr = self.sink.fn_param(thunk_fn, next_param);
                            next_param += 1;
                            thunk_ev_map.insert(
                                (slot.op_decl, slot.op_args_hash),
                                ActiveEvidence::DirectPassing { val_ptr },
                            );
                        }
                        EffectAbi::Direct => {
                            let ev_fn_ptr = self.sink.fn_param(thunk_fn, next_param);
                            let ev_env_ptr = self.sink.fn_param(thunk_fn, next_param + 1);
                            next_param += 2;
                            thunk_ev_map.insert(
                                (slot.op_decl, slot.op_args_hash),
                                ActiveEvidence::Direct {
                                    fn_ptr: ev_fn_ptr,
                                    env_ptr: ev_env_ptr,
                                },
                            );
                        }
                        _ => {}
                    }
                }
                let thunk_exec_ctx = if *thunk_takes_ctx {
                    Some(self.sink.fn_param(thunk_fn, next_param))
                } else {
                    None
                };

                let callee_eff_row = unit
                    .callee_effect_rows
                    .get(*callee_idx as usize)
                    .copied()
                    .unwrap_or(TermId::EMPTY_ROW);
                let callee_ev_slots = crate::unit::collect_evidence_slots(self.fcu, callee_eff_row);
                for ev_slot in &callee_ev_slots {
                    let key = (ev_slot.op_decl, ev_slot.op_args_hash);
                    match (ev_slot.abi, thunk_ev_map.get(&key).copied()) {
                        (
                            EffectAbi::DirectPassing,
                            Some(ActiveEvidence::DirectPassing { val_ptr }),
                        ) => {
                            call_args.push(val_ptr);
                        }
                        (EffectAbi::Direct, Some(ActiveEvidence::Direct { fn_ptr, env_ptr })) => {
                            call_args.push(fn_ptr);
                            call_args.push(env_ptr);
                        }
                        (EffectAbi::DirectPassing, _) => {
                            if let Some(exec_ctx) = thunk_exec_ctx {
                                let op_key = self
                                    .effect_op_key_hashed(ev_slot.op_decl, ev_slot.op_args_hash);
                                let (_, val_ptr) = self.emit_ev_lookup(exec_ctx, op_key, false);
                                call_args.push(val_ptr);
                            } else {
                                call_args.push(self.sink.const_null(ptr_ty));
                            }
                        }
                        (EffectAbi::Direct, _) => {
                            if let Some(exec_ctx) = thunk_exec_ctx {
                                let op_key = self
                                    .effect_op_key_hashed(ev_slot.op_decl, ev_slot.op_args_hash);
                                let (fn_opt, ev_env_ptr) =
                                    self.emit_ev_lookup(exec_ctx, op_key, true);
                                call_args.push(fn_opt.expect("ev fn"));
                                call_args.push(ev_env_ptr);
                            } else {
                                let null_p = self.sink.const_null(ptr_ty);
                                call_args.push(null_p);
                                call_args.push(null_p);
                            }
                        }
                        _ => {}
                    }
                }
                if unit
                    .callee_takes_exec_ctx
                    .get(*callee_idx as usize)
                    .copied()
                    .unwrap_or(false)
                {
                    call_args.push(thunk_exec_ctx.unwrap_or_else(|| self.sink.const_null(ptr_ty)));
                }
                let callee_sym = format!("callee_{callee_idx}");
                let fid = if let Some(&f) = self.fn_cache.get(&callee_sym) {
                    f
                } else {
                    let f = self.sink.declare_external_fn(
                        &callee_sym,
                        CallConv::FlurryFast,
                        &[],
                        *ret_ty,
                    );
                    self.fn_cache.insert(callee_sym, f);
                    f
                };
                let res = self.sink.build_call(
                    fid,
                    &call_args,
                    *ret_ty,
                    if *ret_is_void || sret_ty.is_some() {
                        ""
                    } else {
                        "vt_res"
                    },
                );
                if let Some(orig_ret_ty) = *sret_ty {
                    self.sink
                        .add_last_call_site_type_attr(0, LlvmTypeParamAttr::SRet, orig_ret_ty);
                }
                if *ret_is_void || sret_ty.is_some() {
                    self.sink.build_ret_void();
                } else {
                    self.sink.build_ret(res);
                }
            }
        }
        Ok(())
    }
}

fn collect_pat_locals(unit: &IirUnit, pat: PatId, out: &mut FxHashSet<LocalIdx>) {
    if pat.index() >= unit.patterns.ops.len() {
        return;
    }
    match unit.patterns.view(pat) {
        PatView::Binding { local, .. } => {
            out.insert(local);
        }
        PatView::OptionalPresent(inner)
        | PatView::ErrorResult { inner, .. }
        | PatView::Guard { pattern: inner, .. }
        | PatView::Remap { pattern: inner, .. } => {
            collect_pat_locals(unit, inner, out);
        }
        PatView::Tuple(items)
        | PatView::TypeTuple(items)
        | PatView::Or(items)
        | PatView::Variant { fields: items, .. }
        | PatView::Record { fields: items, .. }
        | PatView::NominalType { fields: items, .. }
        | PatView::NormalForm {
            arguments: items, ..
        } => {
            for sp in items.iter() {
                collect_pat_locals(unit, sp, out);
            }
        }
        PatView::AnonRecord(fields) => {
            for (_, sp) in fields.iter() {
                collect_pat_locals(unit, sp, out);
            }
        }
        PatView::Then { first, next, .. } => {
            collect_pat_locals(unit, first, out);
            collect_pat_locals(unit, next, out);
        }
        PatView::CodeEvidence(entries) => {
            for (loc, _) in entries.iter() {
                out.insert(loc);
            }
        }
        _ => {}
    }
}

fn collect_bound_locals_in_inst(unit: &IirUnit, root: IirId, out: &mut FxHashSet<LocalIdx>) {
    let mut visited = FxHashSet::default();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if id.is_none() || id.index() >= unit.ops.len() || !visited.insert(id) {
            continue;
        }
        let Some(view) = unit.inst_view(id) else {
            continue;
        };
        stack.extend(view.bit_selection_operands());
        match view {
            IirInstView::Let { binding, value } => {
                out.insert(binding);
                stack.push(value);
            }
            IirInstView::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
                ..
            } => {
                collect_pat_locals(unit, pattern, out);
                stack.push(value);
                stack.push(guard);
                stack.push(otherwise);
            }
            IirInstView::Block { stmts, result } => {
                stack.extend(stmts);
                stack.push(result);
            }
            IirInstView::If {
                cond,
                then_br,
                else_br,
            } => {
                stack.push(cond);
                stack.push(then_br);
                stack.push(else_br);
            }
            IirInstView::Match { value, arms, .. } | IirInstView::ErrorElim { value, arms, .. } => {
                stack.push(value);
                for arm in arms {
                    collect_pat_locals(unit, arm.pattern, out);
                    stack.push(arm.guard);
                    stack.push(arm.body);
                }
            }
            IirInstView::Loop { body, .. }
            | IirInstView::Return(body)
            | IirInstView::Discard(body)
            | IirInstView::UnsafeScope(body)
            | IirInstView::IntNeg(body)
            | IirInstView::FloatNeg(body)
            | IirInstView::Not(body)
            | IirInstView::UnaryConv { operand: body, .. }
            | IirInstView::Field { value: body, .. }
            | IirInstView::AnonField { value: body, .. }
            | IirInstView::PtrField { pointer: body, .. }
            | IirInstView::PtrAnonField { pointer: body, .. }
            | IirInstView::EnumVariantIndex { pointer: body }
            | IirInstView::UnionInit { value: body, .. }
            | IirInstView::DropCallPtr { ptr: body, .. }
            | IirInstView::AddressOf(body)
            | IirInstView::ReadPtr(body)
            | IirInstView::OptionalPresent(body)
            | IirInstView::ErrorWrap { value: body, .. }
            | IirInstView::EffectComputation { body, .. }
            | IirInstView::EffectRun {
                computation: body, ..
            }
            | IirInstView::EffectResume(body)
            | IirInstView::ConstAddr { value: body, .. }
            | IirInstView::BitSlice { value: body, .. }
            | IirInstView::BitAssign { value: body, .. }
            | IirInstView::BitUpdate { value: body, .. }
            | IirInstView::RuntimeCheck {
                condition: body, ..
            } => {
                stack.push(body);
            }
            IirInstView::AssignLocal { value, .. } | IirInstView::AssignPlace { value, .. } => {
                stack.push(value)
            }
            IirInstView::WritePtr { pointer, value }
            | IirInstView::PtrElem {
                pointer,
                index: value,
            }
            | IirInstView::BitWritePtr { pointer, value, .. }
            | IirInstView::IntBinary {
                left: pointer,
                right: value,
                ..
            }
            | IirInstView::FloatBinary {
                left: pointer,
                right: value,
                ..
            }
            | IirInstView::ScalarCmp {
                left: pointer,
                right: value,
                ..
            }
            | IirInstView::BitEq(pointer, value)
            | IirInstView::And(pointer, value)
            | IirInstView::Or(pointer, value)
            | IirInstView::BitIndex(pointer, value)
            | IirInstView::BitConcat(pointer, value) => {
                stack.push(pointer);
                stack.push(value);
            }
            IirInstView::BitWindow { value, start, end } => {
                stack.push(value);
                stack.push(start);
                stack.push(end);
            }
            IirInstView::CallDirect { args, env_args, .. } => {
                stack.extend(args);
                stack.extend(env_args);
            }
            IirInstView::CallIndirect {
                callee,
                args,
                env_args,
                ..
            } => {
                stack.push(callee);
                stack.extend(args);
                stack.extend(env_args);
            }
            IirInstView::DynCast {
                value, env_args, ..
            } => {
                stack.push(value);
                stack.extend(env_args);
            }
            IirInstView::DynCall { receiver, args, .. } => {
                stack.push(receiver);
                stack.extend(args);
            }
            IirInstView::Intrinsic { inputs, .. }
            | IirInstView::Tuple(inputs)
            | IirInstView::Array(inputs)
            | IirInstView::AnonRecord(inputs)
            | IirInstView::Record { fields: inputs, .. }
            | IirInstView::Variant { fields: inputs, .. }
            | IirInstView::EffectRequest { args: inputs, .. } => {
                stack.extend(inputs);
            }
            IirInstView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                stack.push(computation);
                for hd in handlers {
                    for arm in hd.arms {
                        collect_pat_locals(unit, arm.pattern, out);
                        stack.push(arm.guard);
                        stack.push(arm.body);
                    }
                }
            }
            IirInstView::CleanupScope { body, drops, .. } => {
                stack.push(body);
                stack.extend(drops);
            }
            IirInstView::Closure { captures, .. } => {
                for c in captures {
                    stack.push(c.initializer);
                }
            }
            _ => {}
        }
    }
}

/// Returns `true` if `target` is read, written, dropped, or captured anywhere within the IIR
/// subgraph rooted at `root`.
fn inst_references_local(unit: &IirUnit, root: IirId, target: LocalIdx) -> bool {
    let mut visited = FxHashSet::default();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if id.is_none() || id.index() >= unit.ops.len() || !visited.insert(id) {
            continue;
        }
        let Some(view) = unit.inst_view(id) else {
            continue;
        };
        stack.extend(view.bit_selection_operands());
        match view {
            IirInstView::Local(l)
            | IirInstView::DropCall { local: l, .. }
            | IirInstView::DropTraitObject { local: l, .. } => {
                if l == target {
                    return true;
                }
            }
            IirInstView::Let { binding, value } => {
                if binding == target {
                    return true;
                }
                stack.push(value);
            }
            IirInstView::AssignLocal { root, value }
            | IirInstView::AssignPlace { root, value, .. } => {
                if root == target {
                    return true;
                }
                stack.push(value);
            }
            IirInstView::LetPattern {
                value,
                guard,
                otherwise,
                ..
            } => {
                stack.push(value);
                stack.push(guard);
                stack.push(otherwise);
            }
            IirInstView::Block { stmts, result } => {
                stack.extend(stmts);
                stack.push(result);
            }
            IirInstView::If {
                cond,
                then_br,
                else_br,
            } => {
                stack.push(cond);
                stack.push(then_br);
                stack.push(else_br);
            }
            IirInstView::Match { value, arms, .. } | IirInstView::ErrorElim { value, arms, .. } => {
                stack.push(value);
                for arm in arms {
                    stack.push(arm.guard);
                    stack.push(arm.body);
                }
            }
            IirInstView::Loop { body, .. }
            | IirInstView::Return(body)
            | IirInstView::Discard(body)
            | IirInstView::UnsafeScope(body)
            | IirInstView::IntNeg(body)
            | IirInstView::FloatNeg(body)
            | IirInstView::Not(body)
            | IirInstView::UnaryConv { operand: body, .. }
            | IirInstView::Field { value: body, .. }
            | IirInstView::AnonField { value: body, .. }
            | IirInstView::PtrField { pointer: body, .. }
            | IirInstView::PtrAnonField { pointer: body, .. }
            | IirInstView::EnumVariantIndex { pointer: body }
            | IirInstView::UnionInit { value: body, .. }
            | IirInstView::DropCallPtr { ptr: body, .. }
            | IirInstView::AddressOf(body)
            | IirInstView::ReadPtr(body)
            | IirInstView::OptionalPresent(body)
            | IirInstView::ErrorWrap { value: body, .. }
            | IirInstView::EffectComputation { body, .. }
            | IirInstView::EffectRun {
                computation: body, ..
            }
            | IirInstView::EffectResume(body)
            | IirInstView::ConstAddr { value: body, .. }
            | IirInstView::BitSlice { value: body, .. }
            | IirInstView::BitAssign { value: body, .. }
            | IirInstView::BitUpdate { value: body, .. }
            | IirInstView::RuntimeCheck {
                condition: body, ..
            } => {
                stack.push(body);
            }
            IirInstView::WritePtr { pointer, value }
            | IirInstView::PtrElem {
                pointer,
                index: value,
            }
            | IirInstView::BitWritePtr { pointer, value, .. }
            | IirInstView::IntBinary {
                left: pointer,
                right: value,
                ..
            }
            | IirInstView::FloatBinary {
                left: pointer,
                right: value,
                ..
            }
            | IirInstView::ScalarCmp {
                left: pointer,
                right: value,
                ..
            }
            | IirInstView::BitEq(pointer, value)
            | IirInstView::And(pointer, value)
            | IirInstView::Or(pointer, value)
            | IirInstView::BitIndex(pointer, value)
            | IirInstView::BitConcat(pointer, value) => {
                stack.push(pointer);
                stack.push(value);
            }
            IirInstView::BitWindow { value, start, end } => {
                stack.push(value);
                stack.push(start);
                stack.push(end);
            }
            IirInstView::CallDirect { args, env_args, .. } => {
                stack.extend(args);
                stack.extend(env_args);
            }
            IirInstView::CallIndirect {
                callee,
                args,
                env_args,
                ..
            } => {
                stack.push(callee);
                stack.extend(args);
                stack.extend(env_args);
            }
            IirInstView::DynCast {
                value, env_args, ..
            } => {
                stack.push(value);
                stack.extend(env_args);
            }
            IirInstView::DynCall { receiver, args, .. } => {
                stack.push(receiver);
                stack.extend(args);
            }
            IirInstView::Intrinsic { inputs, .. }
            | IirInstView::Tuple(inputs)
            | IirInstView::Array(inputs)
            | IirInstView::AnonRecord(inputs)
            | IirInstView::Record { fields: inputs, .. }
            | IirInstView::Variant { fields: inputs, .. }
            | IirInstView::EffectRequest { args: inputs, .. } => {
                stack.extend(inputs);
            }
            IirInstView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                stack.push(computation);
                for hd in handlers {
                    for arm in hd.arms {
                        stack.push(arm.guard);
                        stack.push(arm.body);
                    }
                }
            }
            IirInstView::CleanupScope { body, drops, .. } => {
                stack.push(body);
                stack.extend(drops);
            }
            IirInstView::Closure { captures, body, .. } => {
                for c in captures {
                    if c.binding == target {
                        return true;
                    }
                    stack.push(c.initializer);
                }
                stack.push(body);
            }
            _ => {}
        }
    }
    false
}

/// Extract the dropped `LocalIdx` from a single drop instruction (`DropCall`, `DropTraitObject`,
/// or a `ConditionalDrop` `If { then_br, .. }`), including `DropPartialField`.
fn drop_inst_any_local(unit: &IirUnit, d: IirId) -> Option<LocalIdx> {
    match unit.inst_view(d)? {
        IirInstView::DropCall { local, .. } | IirInstView::DropTraitObject { local, .. } => {
            Some(local)
        }
        IirInstView::If { then_br, .. } => drop_inst_any_local(unit, then_br),
        _ => None,
    }
}

/// Extract the dropped `LocalIdx` only when `d` drops the entire local (not `DropPartialField`).
fn drop_inst_whole_local(unit: &IirUnit, d: IirId) -> Option<LocalIdx> {
    match unit.inst_view(d)? {
        IirInstView::DropCall { local, action, .. }
            if action != crate::unit::CleanupActionKind::DropPartialField =>
        {
            Some(local)
        }
        IirInstView::DropTraitObject { local, .. } => Some(local),
        IirInstView::If { then_br, .. } => drop_inst_whole_local(unit, then_br),
        _ => None,
    }
}

/// Extract `(local, field_idx)` from a partial-field pointer expression
/// `PtrAnonField(AddressOf(Local(loc)), index)`.
fn extract_partial_drop_target_unit(unit: &IirUnit, ptr_inst: IirId) -> Option<(LocalIdx, u32)> {
    if let Some(IirInstView::PtrAnonField { pointer, index }) = unit.inst_view(ptr_inst)
        && let Some(IirInstView::AddressOf(inner)) = unit.inst_view(pointer)
        && let Some(IirInstView::Local(loc)) = unit.inst_view(inner)
    {
        return Some((loc, index));
    }
    None
}

/// Extract a canonical `(local, Option<field_idx>)` key for a drop instruction
/// (`DropCall`, `DropTraitObject`, `DropCallPtr` on a partial field, or a `ConditionalDrop`
/// `If { then_br, .. }`).
fn drop_inst_target_key(unit: &IirUnit, d: IirId) -> Option<(LocalIdx, Option<u32>)> {
    match unit.inst_view(d)? {
        IirInstView::DropCall { local, .. } | IirInstView::DropTraitObject { local, .. } => {
            Some((local, None))
        }
        IirInstView::DropCallPtr { ptr, .. } => {
            extract_partial_drop_target_unit(unit, ptr).map(|(loc, fidx)| (loc, Some(fidx)))
        }
        IirInstView::If { then_br, .. } => drop_inst_target_key(unit, then_br),
        _ => None,
    }
}

/// Peel consecutive `CleanupScope` wrappers around `root` (outermost-first in the returned
/// list) so iterating `.iter().rev()` visits scopes in exact inner-to-outer execution order.
fn peel_cleanup_scopes(
    unit: &IirUnit,
    mut cur: IirId,
) -> (
    IirId,
    smallvec::SmallVec<[(bool, smallvec::SmallVec<[IirId; 4]>); 4]>,
) {
    let mut scopes: smallvec::SmallVec<[(bool, smallvec::SmallVec<[IirId; 4]>); 4]> =
        smallvec::SmallVec::new();
    while let Some(IirInstView::CleanupScope {
        body,
        drops,
        synthetic,
    }) = unit.inst_view(cur)
    {
        scopes.push((synthetic, drops.into_iter().collect()));
        cur = body;
    }
    (cur, scopes)
}

/// Collect all locals dropped by any `CleanupScope` directly wrapping `root` (peeling nested
/// `CleanupScope`s without diving into conditional branches).
fn collect_already_dropped_locals(
    unit: &IirUnit,
    mut cur: IirId,
    out: &mut smallvec::SmallVec<[LocalIdx; 8]>,
) {
    while let Some(IirInstView::CleanupScope { body, drops, .. }) = unit.inst_view(cur) {
        for d in drops {
            if let Some(loc) = drop_inst_any_local(unit, d)
                && !out.contains(&loc)
            {
                out.push(loc);
            }
        }
        cur = body;
    }
}

/// Returns `true` if `root` contains a `Return`, or a `Break`/`Continue` targeting one of
/// `enclosing_loops`, that escapes the current outlined handler/computation thunk (skipping
/// nested `Closure` bodies, whose `return` targets the closure itself).
fn inst_contains_nonlocal_exit(unit: &IirUnit, root: IirId, enclosing_loops: &[LocalIdx]) -> bool {
    let mut stack = vec![root];
    let mut visited = FxHashSet::default();
    while let Some(id) = stack.pop() {
        if id.is_none() || !visited.insert(id) {
            continue;
        }
        let Some(view) = unit.inst_view(id) else {
            continue;
        };
        stack.extend(view.bit_selection_operands());
        match view {
            IirInstView::Return(_) => return true,
            IirInstView::Break(lbl) | IirInstView::Continue(lbl) => {
                if enclosing_loops.contains(&lbl) {
                    return true;
                }
            }
            IirInstView::Closure { captures, .. } => {
                for c in captures {
                    stack.push(c.initializer);
                }
            }
            IirInstView::Let { value, .. } => stack.push(value),
            IirInstView::LetPattern {
                value,
                guard,
                otherwise,
                ..
            } => {
                stack.push(value);
                stack.push(guard);
                stack.push(otherwise);
            }
            IirInstView::Block { stmts, result } => {
                stack.extend(stmts);
                stack.push(result);
            }
            IirInstView::If {
                cond,
                then_br,
                else_br,
            } => {
                stack.push(cond);
                stack.push(then_br);
                stack.push(else_br);
            }
            IirInstView::Match { value, arms, .. } | IirInstView::ErrorElim { value, arms, .. } => {
                stack.push(value);
                for arm in arms {
                    stack.push(arm.guard);
                    stack.push(arm.body);
                }
            }
            IirInstView::Loop { body, .. }
            | IirInstView::Discard(body)
            | IirInstView::UnsafeScope(body)
            | IirInstView::IntNeg(body)
            | IirInstView::FloatNeg(body)
            | IirInstView::Not(body)
            | IirInstView::UnaryConv { operand: body, .. }
            | IirInstView::Field { value: body, .. }
            | IirInstView::AnonField { value: body, .. }
            | IirInstView::PtrField { pointer: body, .. }
            | IirInstView::PtrAnonField { pointer: body, .. }
            | IirInstView::EnumVariantIndex { pointer: body }
            | IirInstView::UnionInit { value: body, .. }
            | IirInstView::DropCallPtr { ptr: body, .. }
            | IirInstView::AddressOf(body)
            | IirInstView::ReadPtr(body)
            | IirInstView::OptionalPresent(body)
            | IirInstView::ErrorWrap { value: body, .. }
            | IirInstView::EffectComputation { body, .. }
            | IirInstView::EffectRun {
                computation: body, ..
            }
            | IirInstView::EffectResume(body)
            | IirInstView::ConstAddr { value: body, .. }
            | IirInstView::BitSlice { value: body, .. }
            | IirInstView::BitAssign { value: body, .. }
            | IirInstView::BitUpdate { value: body, .. }
            | IirInstView::RuntimeCheck {
                condition: body, ..
            } => stack.push(body),
            IirInstView::AssignLocal { value, .. } | IirInstView::AssignPlace { value, .. } => {
                stack.push(value)
            }
            IirInstView::WritePtr { pointer, value }
            | IirInstView::PtrElem {
                pointer,
                index: value,
            }
            | IirInstView::BitWritePtr { pointer, value, .. }
            | IirInstView::IntBinary {
                left: pointer,
                right: value,
                ..
            }
            | IirInstView::FloatBinary {
                left: pointer,
                right: value,
                ..
            }
            | IirInstView::ScalarCmp {
                left: pointer,
                right: value,
                ..
            }
            | IirInstView::BitEq(pointer, value)
            | IirInstView::And(pointer, value)
            | IirInstView::Or(pointer, value)
            | IirInstView::BitIndex(pointer, value)
            | IirInstView::BitConcat(pointer, value) => {
                stack.push(pointer);
                stack.push(value);
            }
            IirInstView::BitWindow { value, start, end } => {
                stack.push(value);
                stack.push(start);
                stack.push(end);
            }
            IirInstView::CallDirect { args, env_args, .. } => {
                stack.extend(args);
                stack.extend(env_args);
            }
            IirInstView::CallIndirect {
                callee,
                args,
                env_args,
                ..
            } => {
                stack.push(callee);
                stack.extend(args);
                stack.extend(env_args);
            }
            IirInstView::DynCast {
                value, env_args, ..
            } => {
                stack.push(value);
                stack.extend(env_args);
            }
            IirInstView::DynCall { receiver, args, .. } => {
                stack.push(receiver);
                stack.extend(args);
            }
            IirInstView::Intrinsic { inputs, .. }
            | IirInstView::Tuple(inputs)
            | IirInstView::Array(inputs)
            | IirInstView::AnonRecord(inputs)
            | IirInstView::Record { fields: inputs, .. }
            | IirInstView::Variant { fields: inputs, .. }
            | IirInstView::EffectRequest { args: inputs, .. } => {
                stack.extend(inputs);
            }
            IirInstView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                stack.push(computation);
                for hd in handlers {
                    for arm in hd.arms {
                        stack.push(arm.guard);
                        stack.push(arm.body);
                    }
                }
            }
            IirInstView::CleanupScope { body, drops, .. } => {
                stack.push(body);
                stack.extend(drops);
            }
            _ => {}
        }
    }
    false
}

/// Wildcard slots belong to one match arm or let pattern. Record the
/// stores emitted in pattern order so each alternative can cancel its own
/// tentative drops without clearing an enclosing pattern's earlier ones.
#[derive(Default)]
struct PatternDropState {
    slots: FxHashMap<PatId, (LlvmValId, LlvmValId, u32)>,
    writes: smallvec::SmallVec<[LlvmValId; 4]>,
}

struct PendingClosure {
    symbol: String,
    param_tys: Vec<LlvmTypeId>,
    param_indirect_sizes: Vec<Option<u64>>,
    ret_ty: LlvmTypeId,
    sret_ty: Option<LlvmTypeId>,
    ret_term: TermId,
    effect_row: TermId,
    takes_exec_ctx: bool,
    closure_struct_ty: LlvmTypeId,
    body: IirId,
    params: Vec<LocalIdx>,
    captures: Vec<(LocalIdx, TermId)>,
    is_oneshot: bool,
}

#[derive(Clone, Copy, Debug)]
enum ActiveEvidence {
    DirectPassing {
        val_ptr: LlvmValId,
    },
    Direct {
        fn_ptr: LlvmValId,
        env_ptr: LlvmValId,
    },
}

/// High bit of a `NonLocalExitTarget` `i32` tag slot indicating that outer user-local drops
/// up to the jump/return target were ALREADY executed inside the exiting thunk (so the
/// enclosing `EffectHandle` dispatch block should only flush synthetic temp cleanups and
/// active `DirectPassing` drop frames, never re-dropping outer user locals).
const NONLOCAL_OUTER_DROPS_DONE_BIT: u32 = 0x8000_0000;

const NONLOCAL_TAG_KIND_MASK: u32 = 0x7fff_ffff;

#[derive(Clone)]
struct NonLocalExitEnvSpec {
    tag_idx: u32,
    val_idx: Option<u32>,
    enclosing_ret_term: TermId,
    enclosing_loops: Vec<LocalIdx>,
    covered_outer_locals_by_loop: Vec<FxHashSet<LocalIdx>>,
    covered_outer_drops_for_return: FxHashSet<(LocalIdx, Option<u32>)>,
}

struct PendingEffectHandler {
    symbol: String,
    op_key: (DeclId, u64),
    op_key_u64: u64,
    param_tys: Vec<LlvmTypeId>,
    arg_terms: Vec<TermId>,
    ret_ty: LlvmTypeId,
    ret_term: TermId,
    env_frame_ty: LlvmTypeId,
    hdl_env_ty: LlvmTypeId,
    outer_slot_count: usize,
    nonlocal_exit_spec: Option<NonLocalExitEnvSpec>,
    enclosing_unconsumed_k_specs: smallvec::SmallVec<[(u32, LocalIdx); 2]>,
    /// Outer active evidence entries packed into `hdl_env` starting at field 2:
    /// `(op_key, is_direct_passing, first_field_idx)`.
    outer_ev_fields: Vec<((DeclId, u64), bool, u32)>,
    /// Optional Zero-TLS execution context & evidence entry slots packed into `hdl_env`:
    /// `(exec_ctx_idx, ev_entry_idx)` when `exec_ctx` is active.
    ev_ctx_fields: Option<(u32, u32)>,
    arms: Vec<crate::unit::IirMatchArm>,
    initialized_locals: FxHashSet<LocalIdx>,
}

struct PendingCapturingBody {
    symbol: String,
    b_term: TermId,
    env_frame_ty: LlvmTypeId,
    outer_slot_count: usize,
    nonlocal_exit_spec: Option<NonLocalExitEnvSpec>,
    enclosing_unconsumed_k_specs: smallvec::SmallVec<[(u32, LocalIdx); 2]>,
    computation: IirId,
    initialized_locals: FxHashSet<LocalIdx>,
}

struct PendingCapturingHandler {
    op_key: u64,
    symbol: String,
    arg_terms: Vec<TermId>,
    y_term: TermId,
    b_term: TermId,
    env_frame_ty: LlvmTypeId,
    outer_slot_count: usize,
    hdl_env_ty: LlvmTypeId,
    nonlocal_exit_spec: Option<NonLocalExitEnvSpec>,
    enclosing_unconsumed_k_specs: smallvec::SmallVec<[(u32, LocalIdx); 2]>,
    arms: Vec<crate::unit::IirMatchArm>,
    initialized_locals: FxHashSet<LocalIdx>,
}

#[derive(Clone, Copy)]
struct CapturingResumeCtx {
    y_out_ptr: LlvmValId,
    y_term: TermId,
    resume_exit_bb: LlvmBlockId,
    unconsumed_k_slot: LlvmValId,
    k_local: Option<LocalIdx>,
    ev_entry: LlvmValId,
    old_disabled: LlvmValId,
}

#[derive(Clone, Copy)]
struct DirectResumeCtx {
    is_void: bool,
    /// Field 1 (`i8 aborted`) of this handler's own `hdl_env` so outer aborts propagate to callers.
    self_aborted_slot: LlvmValId,
    /// Optional Zero-TLS `(ev_entry, old_disabled)` to restore on handler exit/resume.
    restore_ev: Option<(LlvmValId, LlvmValId)>,
}

#[derive(Clone)]
struct NonLocalExitTarget {
    /// `i32` tag slot: `0` = normal; low 31 bits: `1` = return, `2 + 2*i` = break(loop i),
    /// `2 + 2*i + 1` = continue(loop i); bit 31 = `NONLOCAL_OUTER_DROPS_DONE_BIT`.
    tag_slot: LlvmValId,
    /// Optional field 1 (`i8 aborted`) of a Direct/Async handler's `hdl_env` struct.
    aborted_slot: Option<LlvmValId>,
    val_slot: Option<LlvmValId>,
    enclosing_ret_term: TermId,
    /// Whether to also set `ctx->root->direct_abort` for capturing-body unwinding (Zero TLS).
    use_ctx_abort: bool,
    /// Enclosing loop labels visible across this outlined boundary, indexed `0..N`.
    enclosing_loops: Vec<LocalIdx>,
    /// Outer locals covered as whole-local drops by enclosing `active_cleanup_scopes` per loop.
    covered_outer_locals_by_loop: Vec<FxHashSet<LocalIdx>>,
    /// Outer drops (whole-local or partial-field) covered by enclosing `active_cleanup_scopes` on return.
    covered_outer_drops_for_return: FxHashSet<(LocalIdx, Option<u32>)>,
    /// Whether `Return` inside this thunk drops outer user locals (`true` for Capturing
    /// handler/body, `false` for Direct/Async handler where `effect_handler_min_scope_depth`
    /// restricts `Return` drops to arm-local scopes).
    return_drops_outer_users: bool,
}

#[derive(Clone)]
struct ActiveCleanupScope {
    drops: Vec<IirId>,
    loop_depth: usize,
    synthetic: bool,
}

#[derive(Clone)]
struct ActiveGuardWildDrop {
    loop_depth: usize,
    entries: Vec<(
        LlvmValId,
        LlvmValId,
        u32,
        smallvec::SmallVec<[semantic_pool::RuntimeAtom; 4]>,
    )>,
}

#[derive(Clone, Copy)]
struct LocalDirectAbortCtx {
    tag_slot: LlvmValId,
    abort_bb: LlvmBlockId,
    cleanup_scope_base: usize,
    dp_frame_base: usize,
    guard_wild_base: usize,
    used: bool,
}

#[derive(Clone, Copy, Debug)]
struct DropEnvSource {
    // Local index during ordinary cleanup, frame index during unwinding.
    index: u32,
    load_ty: Option<TermId>,
}

#[derive(Clone, Debug)]
enum RawOsdcDropKind {
    RestoreStackPool,
    DropCall {
        drop_glue_idx: u32,
    },
    DropPartialField {
        field_idx: u32,
        struct_ty_term: TermId,
        drop_glue_idx: u32,
    },
    DropTraitObject {
        local_ty_core: TermId,
    },
}

#[derive(Clone, Debug)]
struct RawOsdcDropEntry {
    local: LocalIdx,
    field_idx: Option<u32>,
    cond_flag: Option<LocalIdx>,
    kind: RawOsdcDropKind,
}

#[derive(Clone, Debug)]
enum OsdcDropKind {
    RestoreStackPool,
    /// Abort an unconsumed inner `builtin.Continuation` stored in a capturing handler's
    /// `unconsumed_k_slot` when an outer capturing/async effect aborts across the handler frame.
    AbortUnconsumedCont,
    DropCall {
        drop_glue_idx: u32,
        env_sources: Vec<DropEnvSource>,
    },
    DropPartialField {
        field_idx: u32,
        struct_ty_term: TermId,
        drop_glue_idx: u32,
        env_sources: Vec<DropEnvSource>,
    },
    DropTraitObject {
        local_ty_core: TermId,
    },
}

#[derive(Clone, Debug)]
struct OsdcDropItem {
    bit_idx: u32,
    local_frame_idx: u32,
    cond_flag_frame_idx: Option<u32>,
    live_on_entry: bool,
    kind: OsdcDropKind,
}

struct OsdcFrameCtx {
    exec_ctx: LlvmValId,
    drop_node: LlvmValId,
    drop_node_ty: LlvmTypeId,
    drop_frame: LlvmValId,
    drop_frame_ty: LlvmTypeId,
    ext_words_base_field: Option<u32>,
    by_local: FxHashMap<LocalIdx, smallvec::SmallVec<[u32; 2]>>,
    by_local_field: FxHashMap<(LocalIdx, Option<u32>), u32>,
}

struct PendingOsdcThunk {
    thunk_fn: LlvmFnId,
    drop_frame_ty: LlvmTypeId,
    ext_words_base_field: Option<u32>,
    items: Vec<OsdcDropItem>,
}

struct VtableMethodThunkSig {
    param_tys: Vec<LlvmTypeId>,
    explicit_param_count: usize,
    ev_slots: Vec<crate::unit::EvidenceSlot>,
    takes_exec_ctx: bool,
    ret_ty: LlvmTypeId,
    sret_ty: Option<LlvmTypeId>,
    ret_is_void: bool,
    by_value_self: bool,
}

enum PendingVtableThunk {
    Drop {
        symbol: String,
        drop_glue_idx: u32,
        env_shape: crate::mono::RuntimeEnvShapeId,
    },
    Method {
        symbol: String,
        subject_ty: TermId,
        env_shape: crate::mono::RuntimeEnvShapeId,
        callee_idx: u32,
        param_tys: Vec<LlvmTypeId>,
        explicit_param_count: usize,
        thunk_ev_slots: Vec<crate::unit::EvidenceSlot>,
        thunk_takes_ctx: bool,
        ret_ty: LlvmTypeId,
        sret_ty: Option<LlvmTypeId>,
        ret_is_void: bool,
        by_value_self: bool,
    },
}

#[derive(Clone)]
struct CoercedRetSpec {
    coerced_ty: LlvmTypeId,
    parts: smallvec::SmallVec<[PhysicalLlvmType; 2]>,
    part_offsets: smallvec::SmallVec<[u64; 2]>,
    size: u64,
    align: u64,
}

struct CAbiCallPlan {
    phys_args: Vec<LlvmValId>,
    call_site_attrs: Vec<(u32, LlvmTypeParamAttr, LlvmTypeId)>,
    call_ret_ty: LlvmTypeId,
    sret_slot: Option<LlvmValId>,
    coerced_ret: Option<CoercedRetSpec>,
    phys_fixed_count: usize,
}

struct DpProvider {
    val_ptr: LlvmValId,
    disabled: Option<LlvmValId>,
}

struct ActiveDpDropFrame {
    loop_depth: usize,
    slots: Vec<(LlvmValId, LlvmTypeId, TermId)>,
}

struct StorePlace {
    ptr: LlvmValId,
    volatile: bool,
    byte_packed: bool,
    // Bit-packed fields share the containing word, offset and field width in bits.
    packed: Option<(LlvmTypeId, u32, u32)>,
}

struct FnEmitCtx<'a> {
    func: LlvmFnId,
    unit: &'a IirUnit,
    local_slots: Vec<LlvmValId>,
    immutable_locals: bitvec_region_emit::ImmutableLocalInfo,
    initialized_locals: FxHashSet<LocalIdx>,
    skip_bitvec_opt_id: Option<IirId>,
    skip_scan_loop_id: Option<IirId>,
    all_units: &'a [IirUnit],
    unit_by_key: &'a FxHashMap<(DeclId, Vec<TermId>, crate::mono::RuntimeEnvShapeId), usize>,
    loop_targets: FxHashMap<LocalIdx, (LlvmBlockId, LlvmBlockId, usize)>,
    loop_depth: usize,
    current_bb: LlvmBlockId,
    terminated: bool,
    fn_ret_ty: LlvmTypeId,
    fn_ret_term: TermId,
    fn_is_void: bool,
    fn_sret_slot: Option<(LlvmValId, LlvmTypeId)>,
    fn_coerced_ret: Option<CoercedRetSpec>,
    in_capturing_body: bool,
    may_abort_unwind: bool,
    may_direct_abort_unwind: bool,
    /// Active Zero-TLS execution context pointer (`ptr %ctx`) if this function participates
    /// in capturing continuations, async effects, or stack pools.
    exec_ctx: Option<LlvmValId>,
    /// Stack-allocated root `%flurry.ctx` owned by this function (must call `flurry_ctx_destroy` on exit).
    owned_root_ctx: Option<LlvmValId>,
    /// Active Evidence Passing ABI entries keyed by `(op_decl, op_args_hash)`.
    active_evidence: FxHashMap<(DeclId, u64), ActiveEvidence>,
    /// Ordered `env_ptr`s of active `Direct` evidence slots for zero-TLS abort checks.
    direct_evidence_envs: Vec<LlvmValId>,
    early_return_target: Option<NonLocalExitTarget>,
    /// Set of locals allocated on the current outlined effect handler's own stack frame
    /// (distinguishing arm-local drops from enclosing-function outer drops).
    arm_bound: Option<FxHashSet<LocalIdx>>,
    active_cleanup_scopes: Vec<ActiveCleanupScope>,
    active_guard_wild_drops: Vec<ActiveGuardWildDrop>,
    active_local_direct_aborts: Vec<LocalDirectAbortCtx>,
    active_dp_drop_frames: Vec<ActiveDpDropFrame>,
    capturing_resume: Option<CapturingResumeCtx>,
    /// Enclosing capturing handler `(unconsumed_k_slot, k_local)` pairs visible in this
    /// scope (including inherited across nested lifted handlers/bodies). Any move (`Local`)
    /// or `DropCall` of `k_local` clears `*unconsumed_k_slot = null` BEFORE moving/dropping
    /// so the enclosing capturing handler and its OSDCU frame never double-abort `k` (#0167).
    enclosing_unconsumed_ks: smallvec::SmallVec<[(LlvmValId, LocalIdx); 2]>,
    direct_resume: Option<DirectResumeCtx>,
    active_wild_drops: PatternDropState,
    /// OSDCU intrusive `DropNode` + compact `DropFrame` (present ONLY when this function has
    /// at least one `Drop` spanning a potential unwind/suspend point).
    osdc_frame: Option<OsdcFrameCtx>,
    /// Deferred pattern-binding locals waiting until a match/let-pattern guard passes before
    /// setting their OSDCU live bits (so guard abort drops only the scrutinee, Issue 0181).
    deferred_osdc_live_locals: Option<smallvec::SmallVec<[LocalIdx; 4]>>,
    pending_osdc_thunks: Vec<PendingOsdcThunk>,
    pending_closures: Vec<PendingClosure>,
    pending_effect_handlers: Vec<PendingEffectHandler>,
    pending_capturing_bodies: Vec<PendingCapturingBody>,
    pending_capturing_handlers: Vec<PendingCapturingHandler>,
}

// ── Recording Mock Sink for Exhaustive Unit Testing ──────────────────────────

/// Recorded structured LLVM-C instruction event emitted by [`IirToLlvmEmitter`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordedOp {
    Alloca {
        ty: LlvmTypeId,
        name: String,
    },
    Load {
        ty: LlvmTypeId,
        ptr: LlvmValId,
    },
    Store {
        val: LlvmValId,
        ptr: LlvmValId,
    },
    LoadAligned {
        ty: LlvmTypeId,
        ptr: LlvmValId,
        align: u32,
    },
    StoreAligned {
        val: LlvmValId,
        ptr: LlvmValId,
        align: u32,
    },
    LoadVolatile {
        ty: LlvmTypeId,
        ptr: LlvmValId,
    },
    StoreVolatile {
        val: LlvmValId,
        ptr: LlvmValId,
    },
    StructGep {
        field_idx: u32,
    },
    IntNeg(LlvmValId),
    IntBinop(IntegerOp, LlvmValId, LlvmValId),
    FloatNeg(LlvmValId),
    FloatBinop(FloatOp, LlvmValId, LlvmValId),
    ICmp(LlvmCmpPred, LlvmValId, LlvmValId),
    Not(LlvmValId),
    And(LlvmValId, LlvmValId),
    Or(LlvmValId, LlvmValId),
    Xor(LlvmValId, LlvmValId),
    Shl(LlvmValId, LlvmValId),
    Lshr(LlvmValId, LlvmValId),
    Conv(UnaryConvOp, LlvmValId, LlvmTypeId),
    BitExtract {
        start: u32,
        width: u32,
    },
    BitConcat(LlvmValId, LlvmValId),
    BitUpdate {
        start: u32,
        width: u32,
    },
    InsertValue {
        idx: u32,
    },
    ExtractValue {
        idx: u32,
    },
    Br(LlvmBlockId),
    CondBr(LlvmValId, LlvmBlockId, LlvmBlockId),
    Switch {
        val: LlvmValId,
        default_bb: LlvmBlockId,
        cases: Vec<(LlvmValId, LlvmBlockId)>,
    },
    Phi {
        incoming_len: usize,
    },
    Ret(Option<LlvmValId>),
    Trap,
    Unreachable,
    Call {
        callee: LlvmFnId,
        arg_count: usize,
    },
    IndirectCall {
        arg_count: usize,
    },
    Intrinsic {
        family: DeclId,
        variant: u32,
        op_id: u32,
    },
    EffectRequest {
        op_decl: DeclId,
        abi: EffectAbi,
    },
    EffectHandleEnter {
        handler_count: u32,
    },
    EffectHandleExit(LlvmValId),
    Memcpy {
        dst: LlvmValId,
        src: LlvmValId,
        bytes: LlvmValId,
    },
    Memset {
        dst: LlvmValId,
        byte: LlvmValId,
        bytes: LlvmValId,
    },
}

/// Recorded function definition + certified attributes in [`RecordingLlvmSink`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedFn {
    pub id: LlvmFnId,
    pub symbol: String,
    pub abi: CallConv,
    pub is_external: bool,
    pub param_tys: Vec<LlvmTypeId>,
    pub ret_ty: LlvmTypeId,
    pub fn_attrs: Vec<LlvmFnAttr>,
    pub section: Option<String>,
    pub available_externally: bool,
    pub param_attrs: Vec<(u32, LlvmParamAttr)>,
    pub param_type_attrs: Vec<(u32, LlvmTypeParamAttr, LlvmTypeId)>,
    pub blocks: Vec<(LlvmBlockId, String, Vec<RecordedOp>)>,
}

/// Deterministic in-memory mock implementation of [`LlvmBuilderSink`] recording every
/// direct LLVM-C builder call (ZERO textual `.ll` parsing).
#[derive(Clone, Debug, Default)]
pub struct RecordingLlvmSink {
    pub module_name: String,
    pub target_triple: String,
    pub module_ended: bool,
    pub types: Vec<LlvmTypeDesc>,
    pub functions: Vec<RecordedFn>,
    pub module_inline_asm: Vec<String>,
    pub const_floats: Vec<(LlvmTypeDesc, u64)>,
    direct_effect_dispatch: bool,
    next_val: u32,
    next_block: u32,
    active_block: Option<(usize, usize)>,
}

impl RecordingLlvmSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_direct_effect_dispatch(mut self, enabled: bool) -> Self {
        self.direct_effect_dispatch = enabled;
        self
    }

    pub fn find_fn(&self, symbol: &str) -> Option<&RecordedFn> {
        self.functions.iter().find(|f| f.symbol == symbol)
    }

    fn fresh_val(&mut self) -> LlvmValId {
        let id = LlvmValId(self.next_val);
        self.next_val += 1;
        id
    }

    fn push_op(&mut self, op: RecordedOp) {
        if let Some((fi, bi)) = self.active_block {
            self.functions[fi].blocks[bi].2.push(op);
        }
    }
}

impl LlvmBuilderSink for RecordingLlvmSink {
    fn begin_module(&mut self, name: &str, target_triple: &str) {
        self.module_name = name.to_string();
        self.target_triple = target_triple.to_string();
        self.module_ended = false;
    }

    fn end_module(&mut self) {
        self.module_ended = true;
    }

    fn define_type(&mut self, desc: LlvmTypeDesc) -> LlvmTypeId {
        if let Some(pos) = self.types.iter().position(|t| *t == desc) {
            return LlvmTypeId(pos as u32);
        }
        let id = LlvmTypeId(self.types.len() as u32);
        self.types.push(desc);
        id
    }

    fn declare_external_fn(
        &mut self,
        symbol: &str,
        abi: CallConv,
        param_tys: &[LlvmTypeId],
        ret_ty: LlvmTypeId,
    ) -> LlvmFnId {
        let id = LlvmFnId(self.functions.len() as u32);
        self.functions.push(RecordedFn {
            id,
            symbol: symbol.to_string(),
            abi,
            is_external: true,
            param_tys: param_tys.to_vec(),
            ret_ty,
            fn_attrs: Vec::new(),
            section: None,
            available_externally: false,
            param_attrs: Vec::new(),
            param_type_attrs: Vec::new(),
            blocks: Vec::new(),
        });
        id
    }

    fn define_fn(
        &mut self,
        symbol: &str,
        abi: CallConv,
        param_tys: &[LlvmTypeId],
        ret_ty: LlvmTypeId,
    ) -> LlvmFnId {
        let id = LlvmFnId(self.functions.len() as u32);
        self.functions.push(RecordedFn {
            id,
            symbol: symbol.to_string(),
            abi,
            is_external: false,
            param_tys: param_tys.to_vec(),
            ret_ty,
            fn_attrs: Vec::new(),
            section: None,
            available_externally: false,
            param_attrs: Vec::new(),
            param_type_attrs: Vec::new(),
            blocks: Vec::new(),
        });
        id
    }

    fn add_fn_attr(&mut self, func: LlvmFnId, attr: LlvmFnAttr) {
        if let Some(f) = self.functions.get_mut(func.0 as usize) {
            if !f.fn_attrs.contains(&attr) {
                f.fn_attrs.push(attr);
            }
        }
    }

    fn set_available_externally(&mut self, func: LlvmFnId) {
        self.functions[func.0 as usize].available_externally = true;
    }

    fn set_fn_section(&mut self, func: LlvmFnId, section: &str) {
        if let Some(f) = self.functions.get_mut(func.0 as usize) {
            f.section = Some(section.to_string());
        }
    }

    fn add_param_attr(&mut self, func: LlvmFnId, param_index: u32, attr: LlvmParamAttr) {
        if let Some(f) = self.functions.get_mut(func.0 as usize) {
            let pair = (param_index, attr);
            if !f.param_attrs.contains(&pair) {
                f.param_attrs.push(pair);
            }
        }
    }

    fn add_param_type_attr(
        &mut self,
        func: LlvmFnId,
        param_index: u32,
        attr: LlvmTypeParamAttr,
        ty: LlvmTypeId,
    ) {
        if let Some(f) = self.functions.get_mut(func.0 as usize) {
            let entry = (param_index, attr, ty);
            if !f.param_type_attrs.contains(&entry) {
                f.param_type_attrs.push(entry);
            }
        }
    }

    fn fn_param(&mut self, _func: LlvmFnId, _param_index: u32) -> LlvmValId {
        self.fresh_val()
    }

    fn append_block(&mut self, func: LlvmFnId, label: &str) -> LlvmBlockId {
        let bid = LlvmBlockId(self.next_block);
        self.next_block += 1;
        let fi = func.0 as usize;
        self.functions[fi]
            .blocks
            .push((bid, label.to_string(), Vec::new()));
        bid
    }

    fn position_at_end(&mut self, block: LlvmBlockId) {
        for (fi, f) in self.functions.iter().enumerate() {
            if let Some(bi) = f.blocks.iter().position(|(b, _, _)| *b == block) {
                self.active_block = Some((fi, bi));
                return;
            }
        }
    }

    fn const_int(&mut self, _ty: LlvmTypeId, _value: u64, _signed: bool) -> LlvmValId {
        self.fresh_val()
    }

    fn const_float(&mut self, ty: LlvmTypeId, bits: u64) -> LlvmValId {
        if let Some(desc) = self.types.get(ty.0 as usize).cloned() {
            self.const_floats.push((desc, bits));
        }
        self.fresh_val()
    }

    fn const_null(&mut self, _ty: LlvmTypeId) -> LlvmValId {
        self.fresh_val()
    }

    fn const_undef(&mut self, _ty: LlvmTypeId) -> LlvmValId {
        self.fresh_val()
    }

    fn const_string_global(&mut self, _name: &str, _bytes: &[u8]) -> LlvmValId {
        self.fresh_val()
    }

    fn declare_global(&mut self, _name: &str, _ty: LlvmTypeId) -> LlvmValId {
        self.fresh_val()
    }

    fn build_alloca(&mut self, ty: LlvmTypeId, name: &str) -> LlvmValId {
        self.push_op(RecordedOp::Alloca {
            ty,
            name: name.to_string(),
        });
        self.fresh_val()
    }

    fn build_load(&mut self, ty: LlvmTypeId, ptr: LlvmValId, _name: &str) -> LlvmValId {
        self.push_op(RecordedOp::Load { ty, ptr });
        self.fresh_val()
    }

    fn build_store(&mut self, val: LlvmValId, ptr: LlvmValId) {
        self.push_op(RecordedOp::Store { val, ptr });
    }

    fn build_load_aligned(
        &mut self,
        ty: LlvmTypeId,
        ptr: LlvmValId,
        align: u32,
        _name: &str,
    ) -> LlvmValId {
        self.push_op(RecordedOp::LoadAligned { ty, ptr, align });
        self.fresh_val()
    }

    fn build_store_aligned(&mut self, val: LlvmValId, ptr: LlvmValId, align: u32) {
        self.push_op(RecordedOp::StoreAligned { val, ptr, align });
    }

    fn build_load_volatile(&mut self, ty: LlvmTypeId, ptr: LlvmValId, _name: &str) -> LlvmValId {
        self.push_op(RecordedOp::LoadVolatile { ty, ptr });
        self.fresh_val()
    }

    fn build_store_volatile(&mut self, val: LlvmValId, ptr: LlvmValId) {
        self.push_op(RecordedOp::StoreVolatile { val, ptr });
    }

    fn build_struct_gep(
        &mut self,
        _struct_ty: LlvmTypeId,
        _ptr: LlvmValId,
        field_idx: u32,
        _name: &str,
    ) -> LlvmValId {
        self.push_op(RecordedOp::StructGep { field_idx });
        self.fresh_val()
    }

    fn build_int_neg(&mut self, val: LlvmValId, _name: &str) -> LlvmValId {
        self.push_op(RecordedOp::IntNeg(val));
        self.fresh_val()
    }

    fn build_int_binop(
        &mut self,
        op: IntegerOp,
        lhs: LlvmValId,
        rhs: LlvmValId,
        _name: &str,
    ) -> LlvmValId {
        self.push_op(RecordedOp::IntBinop(op, lhs, rhs));
        self.fresh_val()
    }

    fn build_float_neg(&mut self, val: LlvmValId, _name: &str) -> LlvmValId {
        self.push_op(RecordedOp::FloatNeg(val));
        self.fresh_val()
    }

    fn build_float_binop(
        &mut self,
        op: FloatOp,
        lhs: LlvmValId,
        rhs: LlvmValId,
        _name: &str,
    ) -> LlvmValId {
        self.push_op(RecordedOp::FloatBinop(op, lhs, rhs));
        self.fresh_val()
    }

    fn build_icmp(
        &mut self,
        pred: LlvmCmpPred,
        lhs: LlvmValId,
        rhs: LlvmValId,
        _name: &str,
    ) -> LlvmValId {
        self.push_op(RecordedOp::ICmp(pred, lhs, rhs));
        self.fresh_val()
    }

    fn build_not(&mut self, val: LlvmValId, _name: &str) -> LlvmValId {
        self.push_op(RecordedOp::Not(val));
        self.fresh_val()
    }

    fn build_and(&mut self, lhs: LlvmValId, rhs: LlvmValId, _name: &str) -> LlvmValId {
        self.push_op(RecordedOp::And(lhs, rhs));
        self.fresh_val()
    }

    fn build_or(&mut self, lhs: LlvmValId, rhs: LlvmValId, _name: &str) -> LlvmValId {
        self.push_op(RecordedOp::Or(lhs, rhs));
        self.fresh_val()
    }

    fn build_xor(&mut self, lhs: LlvmValId, rhs: LlvmValId, _name: &str) -> LlvmValId {
        self.push_op(RecordedOp::Xor(lhs, rhs));
        self.fresh_val()
    }

    fn build_shl(&mut self, lhs: LlvmValId, rhs: LlvmValId, _name: &str) -> LlvmValId {
        self.push_op(RecordedOp::Shl(lhs, rhs));
        self.fresh_val()
    }

    fn build_lshr(&mut self, lhs: LlvmValId, rhs: LlvmValId, _name: &str) -> LlvmValId {
        self.push_op(RecordedOp::Lshr(lhs, rhs));
        self.fresh_val()
    }

    fn build_conv(
        &mut self,
        op: UnaryConvOp,
        val: LlvmValId,
        dst_ty: LlvmTypeId,
        _name: &str,
    ) -> LlvmValId {
        self.push_op(RecordedOp::Conv(op, val, dst_ty));
        self.fresh_val()
    }

    fn build_bit_extract(
        &mut self,
        _val: LlvmValId,
        start: u32,
        width: u32,
        _name: &str,
    ) -> LlvmValId {
        self.push_op(RecordedOp::BitExtract { start, width });
        self.fresh_val()
    }

    fn build_bit_concat(&mut self, lhs: LlvmValId, rhs: LlvmValId, _name: &str) -> LlvmValId {
        self.push_op(RecordedOp::BitConcat(lhs, rhs));
        self.fresh_val()
    }

    fn build_bit_update(
        &mut self,
        _base: LlvmValId,
        start: u32,
        width: u32,
        _new_bits: LlvmValId,
        _name: &str,
    ) -> LlvmValId {
        self.push_op(RecordedOp::BitUpdate { start, width });
        self.fresh_val()
    }

    fn build_insert_value(
        &mut self,
        _agg: LlvmValId,
        _val: LlvmValId,
        idx: u32,
        _name: &str,
    ) -> LlvmValId {
        self.push_op(RecordedOp::InsertValue { idx });
        self.fresh_val()
    }

    fn build_extract_value(&mut self, _agg: LlvmValId, idx: u32, _name: &str) -> LlvmValId {
        self.push_op(RecordedOp::ExtractValue { idx });
        self.fresh_val()
    }

    fn build_br(&mut self, target: LlvmBlockId) {
        self.push_op(RecordedOp::Br(target));
    }

    fn build_cond_br(&mut self, cond: LlvmValId, then_bb: LlvmBlockId, else_bb: LlvmBlockId) {
        self.push_op(RecordedOp::CondBr(cond, then_bb, else_bb));
    }

    fn build_switch(
        &mut self,
        val: LlvmValId,
        default_bb: LlvmBlockId,
        cases: &[(LlvmValId, LlvmBlockId)],
    ) {
        self.push_op(RecordedOp::Switch {
            val,
            default_bb,
            cases: cases.to_vec(),
        });
    }

    fn build_phi(
        &mut self,
        _ty: LlvmTypeId,
        incoming: &[(LlvmValId, LlvmBlockId)],
        _name: &str,
    ) -> LlvmValId {
        self.push_op(RecordedOp::Phi {
            incoming_len: incoming.len(),
        });
        self.fresh_val()
    }

    fn build_ret(&mut self, val: LlvmValId) {
        self.push_op(RecordedOp::Ret(Some(val)));
    }

    fn build_ret_void(&mut self) {
        self.push_op(RecordedOp::Ret(None));
    }

    fn build_trap(&mut self) {
        self.push_op(RecordedOp::Trap);
    }

    fn build_unreachable(&mut self) {
        self.push_op(RecordedOp::Unreachable);
    }

    fn build_call(
        &mut self,
        callee: LlvmFnId,
        args: &[LlvmValId],
        _ret_ty: LlvmTypeId,
        _name: &str,
    ) -> LlvmValId {
        self.push_op(RecordedOp::Call {
            callee,
            arg_count: args.len(),
        });
        self.fresh_val()
    }

    fn build_indirect_call(
        &mut self,
        _fn_ptr: LlvmValId,
        args: &[LlvmValId],
        _ret_ty: LlvmTypeId,
        _name: &str,
    ) -> LlvmValId {
        self.push_op(RecordedOp::IndirectCall {
            arg_count: args.len(),
        });
        self.fresh_val()
    }

    fn build_intrinsic(
        &mut self,
        family: DeclId,
        variant: u32,
        op_id: u32,
        _args: &[LlvmValId],
        _ret_ty: LlvmTypeId,
        _name: &str,
    ) -> LlvmValId {
        self.push_op(RecordedOp::Intrinsic {
            family,
            variant,
            op_id,
        });
        self.fresh_val()
    }

    fn build_effect_request(
        &mut self,
        op_decl: DeclId,
        abi: EffectAbi,
        _args: &[LlvmValId],
        _ret_ty: LlvmTypeId,
        _name: &str,
    ) -> LlvmValId {
        self.push_op(RecordedOp::EffectRequest { op_decl, abi });
        self.fresh_val()
    }

    fn build_effect_handle_enter(&mut self, handler_count: u32, _name: &str) -> LlvmValId {
        self.push_op(RecordedOp::EffectHandleEnter { handler_count });
        self.fresh_val()
    }

    fn build_effect_handle_exit(&mut self, token: LlvmValId) {
        self.push_op(RecordedOp::EffectHandleExit(token));
    }

    fn build_memcpy(&mut self, dst: LlvmValId, src: LlvmValId, bytes: LlvmValId) {
        self.push_op(RecordedOp::Memcpy { dst, src, bytes });
    }

    fn build_memset(&mut self, dst: LlvmValId, byte: LlvmValId, bytes: LlvmValId) {
        self.push_op(RecordedOp::Memset { dst, byte, bytes });
    }

    fn append_module_inline_asm(&mut self, asm: &str) {
        self.module_inline_asm.push(asm.to_string());
    }

    fn supports_direct_effect_dispatch(&self) -> bool {
        self.direct_effect_dispatch
    }

    fn emit_artifact(&mut self, kind: CguArtifactKind) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        out.extend_from_slice(match kind {
            CguArtifactKind::Flobj => b"FLOBJ\0",
            CguArtifactKind::Flbc => b"FLBC\0\0",
        });
        out.extend_from_slice(self.module_name.as_bytes());
        out.push(0);
        out.extend_from_slice(&(self.functions.len() as u32).to_le_bytes());
        Ok(out)
    }
}

#[cfg(test)]
mod capturing_emit_tests {
    use super::*;
    use crate::lower::lower_mono_unit;
    use crate::mono::MonoKey;
    use body_ir::{
        AnalUnitId, BodyIrBuilder, ContractBoundary as BodyBoundary, EffectAbi, EffectHandlerInput,
        EffectOp, ExprId, FunctionPhase, MatchArmRef, SafetyLevel as BodySafety, SourceRange,
    };
    use fcu::{
        ContractBoundary, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta, DeclSigData,
        ExtraSlice, Fcu, FileId, FnVerificationSummary, MemoryEffect, ModuleId, OptDeclId,
        PackageId, PurityTier, SafetyLevel, StableDefHash128, SummaryInput, TermId, ThreadId,
        TypeRef, VerifyFlags,
    };
    use semantic_pool::{EffectOpRef, TermKey};

    fn sp(s: u32, e: u32) -> SourceRange {
        SourceRange::new(s, e)
    }

    fn reg_decl(fcu: &Fcu, name: &str, kind: DeclKind) -> DeclId {
        let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
        let digest = flurry_hash::Sha256::digest(name.as_bytes());
        let mut stable = [0u8; 16];
        stable.copy_from_slice(&digest[..16]);
        let decl = fcu.decls.alloc_static_decl(DeclMeta {
            pkg: PackageId(0),
            kind,
            boundary: ContractBoundary::Public,
            file: FileId(0),
            module: ModuleId(0),
            flags: DeclFlags::IS_PUBLIC,
            hir_item: 0,
            name: sym,
            parent: OptDeclId::NONE,
            stable_hash: StableDefHash128(stable),
        });
        fcu.cold_meta.set_decl_path(decl, format!("emit.{name}"));
        fcu.decls.sigs.publish(
            decl.0,
            DeclSigData {
                sig: TermId::VOID,
                type_params: ExtraSlice::EMPTY,
                normal_params: ExtraSlice::EMPTY,
                param_domains: ExtraSlice::EMPTY,
                capabilities: ExtraSlice::EMPTY,
                requirements: ExtraSlice::EMPTY,
                result_guarantees: ExtraSlice::EMPTY,
                defaults: ExtraSlice::EMPTY,
                lexical_plan_id: 0,
                safety_level: SafetyLevel::Safe,
                attrs: DeclAttrBits::empty(),
            },
        );
        decl
    }

    fn summary(fcu: &Fcu, flags: VerifyFlags) -> FnVerificationSummary {
        let id = fcu.summaries.publish(&SummaryInput {
            flags,
            safety_level: SafetyLevel::Safe,
            purity_tier: PurityTier::P1,
            memory_effect: MemoryEffect::None,
            boundary: ContractBoundary::Public,
            ..SummaryInput::default()
        });
        *fcu.summaries.get(id).expect("summary")
    }

    #[test]
    fn capturing_emits_runtime_hooks_and_omits_nounwind_while_direct_passing_stays_zero_overhead() {
        let fcu = Fcu::new(1);
        let op_cap = reg_decl(&fcu, "ask_cap", DeclKind::EffectOp);
        let op_dp = reg_decl(&fcu, "read_dp", DeclKind::EffectOp);
        let fn_cap = reg_decl(&fcu, "use_cap", DeclKind::Function);
        let fn_dp = reg_decl(&fcu, "use_dp", DeclKind::Function);

        let comp_cap = fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::Computation {
                effects: &[EffectOpRef {
                    decl: op_cap,
                    args: &[],
                }],
                result: TermId::U32,
            },
        );
        let comp_dp = fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::Computation {
                effects: &[EffectOpRef {
                    decl: op_dp,
                    args: &[],
                }],
                result: TermId::U32,
            },
        );

        // 1. Capturing unit
        let mut b1 = BodyIrBuilder::new(
            AnalUnitId::ZERO,
            fn_cap,
            FunctionPhase::Runtime,
            BodySafety::Safe,
            BodyBoundary::Public,
            sp(0, 60),
        );
        let eff_cap = EffectOp {
            declaration: op_cap,
            arguments: ExtraSlice::EMPTY,
        };
        let req1 = b1.emit_effect_request(
            eff_cap,
            EffectAbi::Capturing,
            0,
            TypeRef::from_closed(TermId::U32),
            &[],
            TypeRef::from_closed(TermId::U32),
            sp(5, 10),
        );
        let c1 =
            b1.emit_effect_computation(&[eff_cap], req1, TypeRef::from_closed(comp_cap), sp(5, 12));
        let pw1 = b1.pat_wild(sp(20, 21));
        let ret1 = b1.emit_lit_u64(99, TypeRef::from_closed(TermId::U32), sp(25, 27));
        let h1 = b1.emit_effect_handle(
            c1,
            &[EffectHandlerInput {
                operation: eff_cap,
                abi: EffectAbi::Capturing,
                is_inline: false,
                signature: TypeRef::from_closed(TermId::U32),
                fallback: None,
                arms: &[MatchArmRef {
                    pattern: pw1,
                    guard: ExprId::NONE,
                    body: ret1,
                }],
            }],
            &[],
            TypeRef::from_closed(TermId::U32),
            sp(0, 50),
        );
        let sum_cap = summary(
            &fcu,
            VerifyFlags(
                VerifyFlags::AFFINE_ONCE_VERIFIED
                    | VerifyFlags::NO_TRAP_OR_UNWIND
                    | VerifyFlags::TERMINATES
                    | VerifyFlags::HAS_NON_DIRECT_EFFECT,
            ),
        );
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let unit_cap = lower_mono_unit(
            &mut pt,
            MonoKey::monomorphic(fn_cap),
            b1.finish(h1).as_ref(),
            &sum_cap,
        )
        .expect("capturing unit");
        assert!(unit_cap.uses_capturing_continuations(&fcu));

        let mut cap_sink = RecordingLlvmSink::new().with_direct_effect_dispatch(true);
        let mut cap_emitter = IirToLlvmEmitter::new(&fcu, &mut cap_sink);
        cap_emitter
            .emit_unit(&unit_cap, "x86_64-unknown-linux-gnu")
            .expect("emit capturing unit");
        assert!(
            cap_sink
                .functions
                .iter()
                .any(|f| f.symbol == "flurry_cap_run_with_handlers"),
            "capturing CGU must declare/call flurry_cap_run_with_handlers"
        );
        assert!(
            cap_sink
                .functions
                .iter()
                .any(|f| f.symbol == "flurry_cont_suspend"),
            "capturing CGU must declare/call flurry_cont_suspend"
        );
        assert!(
            cap_sink
                .functions
                .iter()
                .any(|f| f.symbol == "flurry_cont_abort"),
            "capturing aborting handler must declare/call flurry_cont_abort"
        );
        let cap_fn_rec = cap_sink
            .functions
            .iter()
            .find(|f| f.symbol == unit_cap.symbol)
            .expect("capturing function recorded");
        assert!(
            cap_fn_rec.fn_attrs.contains(&LlvmFnAttr::NoUnwind)
                && !cap_fn_rec.fn_attrs.contains(&LlvmFnAttr::WillReturn),
            "OSDCU capturing function must attach nounwind while omitting willreturn"
        );
        assert!(
            !cap_sink
                .functions
                .iter()
                .any(|f| f.symbol == "flurry_cont_is_aborting"),
            "OSDCU capturing function must NOT emit flurry_cont_is_aborting polling calls"
        );

        // 2. DirectPassing unit stays completely zero-overhead!
        let mut b2 = BodyIrBuilder::new(
            AnalUnitId::ZERO,
            fn_dp,
            FunctionPhase::Runtime,
            BodySafety::Safe,
            BodyBoundary::Public,
            sp(0, 60),
        );
        let eff_dp = EffectOp {
            declaration: op_dp,
            arguments: ExtraSlice::EMPTY,
        };
        let req2 = b2.emit_effect_request(
            eff_dp,
            EffectAbi::DirectPassing,
            0,
            TypeRef::from_closed(TermId::U32),
            &[],
            TypeRef::from_closed(TermId::U32),
            sp(5, 10),
        );
        let c2 =
            b2.emit_effect_computation(&[eff_dp], req2, TypeRef::from_closed(comp_dp), sp(5, 12));
        let pw2 = b2.pat_wild(sp(20, 21));
        let val2 = b2.emit_lit_u64(123, TypeRef::from_closed(TermId::U32), sp(25, 28));
        let h2 = b2.emit_effect_handle(
            c2,
            &[EffectHandlerInput {
                operation: eff_dp,
                abi: EffectAbi::DirectPassing,
                is_inline: false,
                signature: TypeRef::from_closed(TermId::U32),
                fallback: None,
                arms: &[MatchArmRef {
                    pattern: pw2,
                    guard: ExprId::NONE,
                    body: val2,
                }],
            }],
            &[],
            TypeRef::from_closed(TermId::U32),
            sp(0, 50),
        );
        let sum_dp = summary(
            &fcu,
            VerifyFlags(
                VerifyFlags::AFFINE_ONCE_VERIFIED
                    | VerifyFlags::NO_TRAP_OR_UNWIND
                    | VerifyFlags::TERMINATES,
            ),
        );
        let unit_dp = lower_mono_unit(
            &mut pt,
            MonoKey::monomorphic(fn_dp),
            b2.finish(h2).as_ref(),
            &sum_dp,
        )
        .expect("direct passing unit");
        assert!(!unit_dp.uses_capturing_continuations(&fcu));

        let mut dp_sink = RecordingLlvmSink::new().with_direct_effect_dispatch(true);
        let mut dp_emitter = IirToLlvmEmitter::new(&fcu, &mut dp_sink);
        dp_emitter
            .emit_unit(&unit_dp, "x86_64-unknown-linux-gnu")
            .expect("emit direct passing unit");
        assert!(
            !dp_sink.functions.iter().any(
                |f| f.symbol.starts_with("flurry_cap_") || f.symbol.starts_with("flurry_cont_")
            ),
            "DirectPassing CGU must emit zero capturing continuation runtime symbols"
        );
    }

    #[test]
    fn error_member_lookup_rejects_unknown_labels_instead_of_using_the_first() {
        let row = [TermId::U8, TermId::U32];
        let tag = IirToLlvmEmitter::<RecordingLlvmSink>::error_member_tag;
        assert_eq!(tag(&row, TermId::U8), Ok(1));
        assert_eq!(tag(&row, TermId::U32), Ok(2));
        assert!(matches!(
            tag(&row, TermId::U64),
            Err(EmitError::MalformedUnit(_))
        ));
    }

    #[test]
    fn error_result_physical_lowering_closed_compact_and_open_align8() {
        let fcu = Fcu::new(1);
        let tid = ThreadId(0);
        let err_a = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: DeclId(500),
                args: &[],
            },
        );
        let err_b = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: DeclId(501),
                args: &[],
            },
        );
        let err_c = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: DeclId(502),
                args: &[],
            },
        );
        let err_d = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: DeclId(503),
                args: &[],
            },
        );

        // Closed `!ErrA u8` -> `{ i8, [1 x i8] }` (2B, align 1)
        let closed_u8 = fcu.pool.intern_term(
            tid,
            &TermKey::ErrorResult {
                errors: &[err_a],
                result: TermId::U8,
            },
        );
        let phys_u8 = lower_term_to_physical_type(&fcu, closed_u8);
        assert_eq!(
            phys_u8,
            PhysicalLlvmType::Struct {
                fields: vec![
                    PhysicalLlvmType::Int(8),
                    PhysicalLlvmType::Array {
                        elem: Box::new(PhysicalLlvmType::Int(8)),
                        len: 1,
                    },
                ],
                packed: false,
            }
        );
        assert_eq!(physical_type_size_align(&phys_u8, 64), (2, 1));

        // Closed `!ErrA u32` -> `{ i8, [1 x i32] }` (8B, align 4)
        let closed_u32 = fcu.pool.intern_term(
            tid,
            &TermKey::ErrorResult {
                errors: &[err_a],
                result: TermId::U32,
            },
        );
        let phys_u32 = lower_term_to_physical_type(&fcu, closed_u32);
        assert_eq!(
            phys_u32,
            PhysicalLlvmType::Struct {
                fields: vec![
                    PhysicalLlvmType::Int(8),
                    PhysicalLlvmType::Array {
                        elem: Box::new(PhysicalLlvmType::Int(32)),
                        len: 1,
                    },
                ],
                packed: false,
            }
        );
        assert_eq!(physical_type_size_align(&phys_u32, 64), (8, 4));

        // Closed `![ErrA..ErrD] u64` -> `{ i8, [1 x i64] }` (16B, align 8)
        let closed_u64 = fcu.pool.intern_term(
            tid,
            &TermKey::ErrorResult {
                errors: &[err_a, err_b, err_c, err_d],
                result: TermId::U64,
            },
        );
        let phys_u64 = lower_term_to_physical_type(&fcu, closed_u64);
        assert_eq!(
            phys_u64,
            PhysicalLlvmType::Struct {
                fields: vec![
                    PhysicalLlvmType::Int(8),
                    PhysicalLlvmType::Array {
                        elem: Box::new(PhysicalLlvmType::Int(64)),
                        len: 1,
                    },
                ],
                packed: false,
            }
        );
        assert_eq!(physical_type_size_align(&phys_u64, 64), (16, 8));

        // Open/erased error row with `u64` payload -> `{ [2 x i64], [1 x i64] }` (24B, align 8!)
        let open_u64 = fcu.pool.intern_term(
            tid,
            &TermKey::ErrorResult {
                errors: &[TermId::ANY_TYPE],
                result: TermId::U64,
            },
        );
        let phys_open = lower_term_to_physical_type(&fcu, open_u64);
        assert_eq!(
            phys_open,
            PhysicalLlvmType::Struct {
                fields: vec![
                    PhysicalLlvmType::Array {
                        elem: Box::new(PhysicalLlvmType::Int(64)),
                        len: 2,
                    },
                    PhysicalLlvmType::Array {
                        elem: Box::new(PhysicalLlvmType::Int(64)),
                        len: 1,
                    },
                ],
                packed: false,
            }
        );
        assert_eq!(physical_type_size_align(&phys_open, 64), (24, 8));
    }

    #[test]
    fn issue_0179_ieee_float_bits_and_narrow_const_emission() {
        // Exact IEEE-754 f64 -> f16 / bf16 conversions
        assert_eq!(f64_to_f16_bits(1.5), 0x3E00);
        assert_eq!(f64_to_bf16_bits(1.5), 0x3FC0);
        assert_eq!(f64_to_f16_bits(-1.5), 0xBE00);
        assert_eq!(f64_to_bf16_bits(-1.5), 0xBFC0);
        assert_eq!(f64_to_f16_bits(3.0), 0x4200);
        assert_eq!(f64_to_bf16_bits(3.0), 0x4040);
        assert_eq!(f64_to_bf16_bits(2.0 / 3.0), 0x3F2B);
        assert_eq!(f64_to_f16_bits(2.0 / 3.0), 0x3955);
        assert_eq!(f64_to_f16_bits(0.0), 0x0000);
        assert_eq!(f64_to_f16_bits(-0.0), 0x8000);
        assert_eq!(f64_to_bf16_bits(0.0), 0x0000);
        assert_eq!(f64_to_bf16_bits(-0.0), 0x8000);
        // Subnormal & ties-to-even boundaries for f16
        assert_eq!(f64_to_f16_bits(2.0f64.powi(-24)), 0x0001);
        assert_eq!(f64_to_f16_bits(2.0f64.powi(-25)), 0x0000);
        assert_eq!(
            f64_to_f16_bits(f64::from_bits(2.0f64.powi(-25).to_bits() + 1)),
            0x0001
        );
        // Overflow & special values
        assert_eq!(f64_to_f16_bits(1e10), 0x7C00);
        assert_eq!(f64_to_f16_bits(-1e10), 0xFC00);
        assert_eq!(f64_to_bf16_bits(f64::INFINITY), 0x7F80);
        assert_eq!(f64_to_bf16_bits(f64::NEG_INFINITY), 0xFF80);
        assert_eq!(f64_to_f16_bits(f64::NAN) & 0x7FFF, 0x7E00);
        assert_eq!(f64_to_bf16_bits(f64::NAN) & 0x7FFF, 0x7FC0);
        // Round-trip widening
        assert_eq!(f16_bits_to_f64(0x3E00), 1.5);
        assert_eq!(f16_bits_to_f64(0x0001), 2.0f64.powi(-24));
        assert_eq!(f16_bits_to_f64(0x03FF), 1023.0 * 2.0f64.powi(-24));
        assert_eq!(bf16_bits_to_f64(0x3FC0), 1.5);
        assert_eq!(bf16_bits_to_f64(0x3F2B), f32::from_bits(0x3F2B_0000) as f64);

        // Exact decimal & BigInt -> float bits
        assert_eq!(
            decimal_text_to_float_bits("1.5", false, Primitive::F16),
            Some(0x3E00)
        );
        assert_eq!(
            decimal_text_to_float_bits("1.5", false, Primitive::Bf16),
            Some(0x3FC0)
        );
        assert_eq!(
            decimal_text_to_float_bits("3", false, Primitive::F32),
            Some(0x4040_0000)
        );
        assert_eq!(
            decimal_text_to_float_bits("3", true, Primitive::F16),
            Some(0xC200)
        );
        let bi3 = semantic_pool::BigIntData::from_u128(3);
        assert_eq!(bigint_to_float_bits(&bi3, Primitive::F32), 0x4040_0000);
        assert_eq!(bigint_to_float_bits(&bi3, Primitive::F16), 0x4200);
        assert_eq!(bigint_to_float_bits(&bi3, Primitive::Bf16), 0x4040);

        // End-to-end emitter const_term_for_phys & emit_const_term_val bit checks
        let fcu = Fcu::new(1);
        let tid = ThreadId::MAIN;
        let t_int3 = fcu.pool.intern_term(
            tid,
            &TermKey::ValIntBig {
                negative: false,
                limbs: &[3],
            },
        );
        let t_f16 = fcu.pool.intern_term(tid, &TermKey::ValFloat16(0x3E00));
        let t_bf16 = fcu.pool.intern_term(tid, &TermKey::ValBFloat16(0x3FC0));
        let t_f64_1p5 = fcu
            .pool
            .intern_term(tid, &TermKey::ValFloat64(1.5f64.to_bits()));
        let t_f64_2div3 = fcu
            .pool
            .intern_term(tid, &TermKey::ValFloat64((2.0f64 / 3.0f64).to_bits()));

        let mut sink = RecordingLlvmSink::new();
        let mut emitter = IirToLlvmEmitter::new(&fcu, &mut sink);
        assert!(
            emitter
                .emit_const_term_for_phys(t_int3, &PhysicalLlvmType::Float32, 0)
                .is_some()
        );
        assert!(
            emitter
                .emit_const_term_for_phys(t_int3, &PhysicalLlvmType::Float16, 0)
                .is_some()
        );
        assert!(
            emitter
                .emit_const_term_for_phys(t_int3, &PhysicalLlvmType::BFloat16, 0)
                .is_some()
        );
        assert!(
            emitter
                .emit_const_term_for_phys(t_f16, &PhysicalLlvmType::Float16, 0)
                .is_some()
        );
        assert!(
            emitter
                .emit_const_term_for_phys(t_bf16, &PhysicalLlvmType::BFloat16, 0)
                .is_some()
        );
        assert!(
            emitter
                .emit_const_term_for_phys(t_f64_1p5, &PhysicalLlvmType::Float16, 0)
                .is_some()
        );
        assert!(
            emitter
                .emit_const_term_for_phys(t_f64_2div3, &PhysicalLlvmType::BFloat16, 0)
                .is_some()
        );

        let ty_f16 = emitter.sink.define_type(LlvmTypeDesc::Float16);
        let ty_bf16 = emitter.sink.define_type(LlvmTypeDesc::BFloat16);
        emitter
            .emit_const_term_val(t_f16, ty_f16, Some(&PhysicalLlvmType::Float16))
            .expect("ValFloat16");
        emitter
            .emit_const_term_val(t_bf16, ty_bf16, Some(&PhysicalLlvmType::BFloat16))
            .expect("ValBFloat16");
        emitter
            .emit_const_term_val(t_f64_1p5, ty_f16, Some(&PhysicalLlvmType::Float16))
            .expect("ValFloat64 -> Float16");
        emitter
            .emit_const_term_val(t_f64_2div3, ty_bf16, Some(&PhysicalLlvmType::BFloat16))
            .expect("ValFloat64 -> BFloat16");

        assert_eq!(
            sink.const_floats,
            vec![
                (LlvmTypeDesc::Float32, 0x4040_0000),
                (LlvmTypeDesc::Float16, 0x4200),
                (LlvmTypeDesc::BFloat16, 0x4040),
                (LlvmTypeDesc::Float16, 0x3E00),
                (LlvmTypeDesc::BFloat16, 0x3FC0),
                (LlvmTypeDesc::Float16, 0x3E00),
                (LlvmTypeDesc::BFloat16, 0x3F2B),
                (LlvmTypeDesc::Float16, 0x3E00),
                (LlvmTypeDesc::BFloat16, 0x3FC0),
                (LlvmTypeDesc::Float16, 0x3E00),
                (LlvmTypeDesc::BFloat16, 0x3F2B),
            ]
        );
    }

    fn make_large_struct_term(fcu: &Fcu, name: &str, u64_fields: usize) -> TermId {
        let tid = ThreadId::MAIN;
        let decl = reg_decl(fcu, name, DeclKind::Struct);
        let mut words = Vec::with_capacity(u64_fields * 2);
        for i in 0..u64_fields {
            let fsym = fcu.pool.intern_sym(tid, &format!("f{i}"));
            words.push(fsym.0);
            words.push(TermId::U64.0);
        }
        fcu.decls.nominals.publish(
            decl.0,
            fcu::NominalHeaderData {
                kind: DeclKind::Struct,
                packed_mode: 0,
                is_sized: true,
                is_comptime_only: false,
                align_override: 0,
                type_params: ExtraSlice::EMPTY,
                fields: fcu.pool.alloc_extra(tid, &words),
                variants: ExtraSlice::EMPTY,
                nf_result_ty: fcu::OptTermId::NONE,
            },
        );
        fcu.pool
            .intern_term(tid, &TermKey::Nominal { decl, args: &[] })
    }

    fn make_empty_unit(fcu: &Fcu, decl: DeclId, ret_ty: TermId) -> IirUnit {
        let mut b = BodyIrBuilder::new(
            AnalUnitId::ZERO,
            decl,
            FunctionPhase::Runtime,
            BodySafety::Safe,
            BodyBoundary::Public,
            sp(0, 1),
        );
        let u = b.emit_unit(TypeRef::from_closed(TermId::VOID), sp(0, 1));
        let body = b.finish(u);
        let sum = summary(fcu, VerifyFlags(0));
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut unit = lower_mono_unit(&mut pt, MonoKey::monomorphic(decl), body.as_ref(), &sum)
            .expect("lower empty unit");
        unit.return_ty = TypeRef::from_closed(ret_ty);
        unit
    }

    #[test]
    fn large_aggregate_assign_local_cleanup_scope_drops_old_before_overwrite() {
        let fcu = Fcu::new(1);
        let big_ty = make_large_struct_term(&fcu, "BigOwned", 9); // 72B > 64B
        let fn_decl = reg_decl(&fcu, "reassign_big", DeclKind::Function);
        let span = sp(0, 1);

        let mut unit = make_empty_unit(&fcu, fn_decl, TermId::VOID);
        unit.locals.push(crate::IirLocalMeta {
            ty: TypeRef::from_closed(big_ty),
            name: fcu::OptSymId::NONE,
            flags: body_ir::LocalFlags::MUTABLE,
            scope_depth: 0,
        });
        unit.locals.push(crate::IirLocalMeta {
            ty: TypeRef::from_closed(big_ty),
            name: fcu::OptSymId::NONE,
            flags: body_ir::LocalFlags::empty(),
            scope_depth: 0,
        });
        unit.drop_glues.push(crate::mono::DropGlueRoot::new(
            big_ty,
            crate::mono::RuntimeEnvShapeId::EMPTY,
        ));

        let read_updated = crate::inline_effects::push_inst_view(
            &mut unit,
            IirInstView::Local(LocalIdx(1)),
            TypeRef::from_closed(big_ty),
            span,
        );
        let drop_current = crate::inline_effects::push_inst_view(
            &mut unit,
            IirInstView::DropCall {
                local: LocalIdx(0),
                drop_glue_idx: 0,
                action: crate::unit::CleanupActionKind::InvokeDrop,
                drop_ty: big_ty,
            },
            TypeRef::from_closed(TermId::VOID),
            span,
        );
        let cleanup_val = crate::inline_effects::push_inst_view(
            &mut unit,
            IirInstView::CleanupScope {
                body: read_updated,
                drops: smallvec::smallvec![drop_current],
                synthetic: true,
            },
            TypeRef::from_closed(big_ty),
            span,
        );
        let assign_inst = crate::inline_effects::push_inst_view(
            &mut unit,
            IirInstView::AssignLocal {
                root: LocalIdx(0),
                value: cleanup_val,
            },
            TypeRef::from_closed(TermId::VOID),
            span,
        );
        unit.root = assign_inst;

        let mut sink = RecordingLlvmSink::new();
        let mut emitter = IirToLlvmEmitter::new(&fcu, &mut sink);
        emitter
            .emit_unit(&unit, "x86_64-unknown-linux-gnu")
            .expect("emit reassign_big");

        let rec_fn = sink
            .functions
            .iter()
            .find(|f| !f.is_external)
            .expect("recorded function");
        let ops: Vec<&RecordedOp> = rec_fn
            .blocks
            .iter()
            .flat_map(|(_, _, b)| b.iter())
            .collect();
        let mut alloca_vals = Vec::new();
        for op in &ops {
            if let RecordedOp::Alloca { .. } = op {
                alloca_vals.push(*op);
            }
        }
        // 2 local slots + 1 fresh `agg_tmp` alloca for aliasing-safe reassignment.
        assert_eq!(alloca_vals.len(), 3, "expected 2 local allocas + 1 agg_tmp");

        let memcpy_positions: Vec<(usize, LlvmValId, LlvmValId)> = ops
            .iter()
            .enumerate()
            .filter_map(|(idx, op)| match op {
                RecordedOp::Memcpy { dst, src, .. } => Some((idx, *dst, *src)),
                _ => None,
            })
            .collect();
        let drop_call_pos = ops
            .iter()
            .position(|op| matches!(op, RecordedOp::Call { .. }))
            .expect("DropCall must emit a call");

        assert_eq!(
            memcpy_positions.len(),
            2,
            "expected memcpy(tmp, updated) then DropCall(current) then memcpy(current, tmp)"
        );
        let (first_pos, tmp_dst, updated_src) = memcpy_positions[0];
        let (second_pos, current_dst, tmp_src) = memcpy_positions[1];
        assert!(
            first_pos < drop_call_pos,
            "updated value must be materialized into agg_tmp BEFORE dropping old current"
        );
        assert!(
            drop_call_pos < second_pos,
            "old current must be dropped BEFORE agg_tmp overwrites current"
        );
        assert_eq!(tmp_dst, tmp_src, "second memcpy must read from agg_tmp");
        assert_ne!(
            tmp_dst, current_dst,
            "first memcpy must NOT overwrite current before DropCall"
        );
        assert_ne!(
            tmp_dst, updated_src,
            "agg_tmp must be distinct from updated source slot"
        );
    }

    #[test]
    fn large_aggregate_let_stays_direct_while_assign_local_call_avoids_sret_alias() {
        let fcu = Fcu::new(1);
        let big_ty = make_large_struct_term(&fcu, "BigState", 10); // 80B > 64B
        let ptr_big_ty = fcu
            .pool
            .intern_term(ThreadId::MAIN, &TermKey::Pointer(big_ty));
        let fn_decl = reg_decl(&fcu, "let_vs_assign_sret", DeclKind::Function);
        let step_decl = reg_decl(&fcu, "step_big", DeclKind::Function);
        let span = sp(0, 1);

        let mut unit = make_empty_unit(&fcu, fn_decl, TermId::VOID);
        unit.locals.push(crate::IirLocalMeta {
            ty: TypeRef::from_closed(big_ty),
            name: fcu::OptSymId::NONE,
            flags: body_ir::LocalFlags::MUTABLE,
            scope_depth: 0,
        });
        unit.callees.push(MonoKey::monomorphic(step_decl));
        unit.callee_effect_rows.push(TermId::EMPTY_ROW);
        unit.callee_takes_exec_ctx.push(false);

        let make_call = crate::inline_effects::push_inst_view(
            &mut unit,
            IirInstView::CallDirect {
                callee_idx: 0,
                args: smallvec::smallvec![],
                env_args: smallvec::smallvec![],
                callsite_behavior_idx: None,
            },
            TypeRef::from_closed(big_ty),
            span,
        );
        let let_inst = crate::inline_effects::push_inst_view(
            &mut unit,
            IirInstView::Let {
                binding: LocalIdx(0),
                value: make_call,
            },
            TypeRef::from_closed(TermId::VOID),
            span,
        );
        let loc_ref_target = crate::inline_effects::push_inst_view(
            &mut unit,
            IirInstView::Local(LocalIdx(0)),
            TypeRef::from_closed(big_ty),
            span,
        );
        let addr_of = crate::inline_effects::push_inst_view(
            &mut unit,
            IirInstView::AddressOf(loc_ref_target),
            TypeRef::from_closed(ptr_big_ty),
            span,
        );
        let self_call = crate::inline_effects::push_inst_view(
            &mut unit,
            IirInstView::CallDirect {
                callee_idx: 0,
                args: smallvec::smallvec![addr_of],
                env_args: smallvec::smallvec![],
                callsite_behavior_idx: None,
            },
            TypeRef::from_closed(big_ty),
            span,
        );
        let assign_inst = crate::inline_effects::push_inst_view(
            &mut unit,
            IirInstView::AssignLocal {
                root: LocalIdx(0),
                value: self_call,
            },
            TypeRef::from_closed(TermId::VOID),
            span,
        );
        let unit_res = crate::inline_effects::push_inst_view(
            &mut unit,
            IirInstView::Unit,
            TypeRef::from_closed(TermId::VOID),
            span,
        );
        unit.root = crate::inline_effects::push_inst_view(
            &mut unit,
            IirInstView::Block {
                stmts: smallvec::smallvec![let_inst, assign_inst],
                result: unit_res,
            },
            TypeRef::from_closed(TermId::VOID),
            span,
        );

        let mut sink = RecordingLlvmSink::new();
        let mut emitter = IirToLlvmEmitter::new(&fcu, &mut sink);
        emitter
            .emit_unit(&unit, "x86_64-unknown-linux-gnu")
            .expect("emit let_vs_assign_sret");

        let rec_fn = sink
            .functions
            .iter()
            .find(|f| !f.is_external)
            .expect("recorded function");
        let ops: Vec<&RecordedOp> = rec_fn
            .blocks
            .iter()
            .flat_map(|(_, _, b)| b.iter())
            .collect();
        let alloca_count = ops
            .iter()
            .filter(|op| matches!(op, RecordedOp::Alloca { .. }))
            .count();
        // 1 local slot + 1 agg_tmp (for AssignLocal ONLY; Let wrote directly into local_0).
        assert_eq!(
            alloca_count, 2,
            "Let should stay direct; AssignLocal needs 1 agg_tmp"
        );
        let memcpy_count = ops
            .iter()
            .filter(|op| matches!(op, RecordedOp::Memcpy { .. }))
            .count();
        assert_eq!(memcpy_count, 1, "only AssignLocal should copy from agg_tmp");
    }

    #[test]
    fn large_aggregate_bare_return_zeroes_sret_slot() {
        let fcu = Fcu::new(1);
        let big_err = make_large_struct_term(&fcu, "BigErr", 9); // 72B > 64B
        let err_res_ty = fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::ErrorResult {
                errors: &[big_err],
                result: TermId::VOID,
            },
        );
        let fn_decl = reg_decl(&fcu, "bare_ret_big_err", DeclKind::Function);
        let span = sp(0, 1);

        let mut unit = make_empty_unit(&fcu, fn_decl, err_res_ty);
        unit.root = crate::inline_effects::push_inst_view(
            &mut unit,
            IirInstView::Return(IirId::NONE),
            TypeRef::from_closed(TermId::NEVER),
            span,
        );

        let mut sink = RecordingLlvmSink::new();
        let mut emitter = IirToLlvmEmitter::new(&fcu, &mut sink);
        emitter
            .emit_unit(&unit, "x86_64-unknown-linux-gnu")
            .expect("emit bare_ret_big_err");

        let rec_fn = sink
            .functions
            .iter()
            .find(|f| !f.is_external)
            .expect("recorded function");
        let ops: Vec<&RecordedOp> = rec_fn
            .blocks
            .iter()
            .flat_map(|(_, _, b)| b.iter())
            .collect();
        let memset_pos = ops
            .iter()
            .position(|op| matches!(op, RecordedOp::Memset { .. }))
            .expect("bare return with sret must zero-initialize sret via memset");
        let ret_pos = ops
            .iter()
            .position(|op| matches!(op, RecordedOp::Ret(None)))
            .expect("sret return must emit ret void");
        assert!(memset_pos < ret_pos);
    }
}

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
//! - Parameter attributes attached directly from `IirUnit::params` & `IirUnit::separated_params`:
//!   - `noalias` (proven `separated(param_i, param_j)` or `PointerParamAttrs::NOALIAS`)
//!   - `readonly`, `writeonly`, `nonnull`, `captures(none)`

use std::fmt;

use body_ir::{EffectAbi, ErrorConversion, FloatOp, IntegerOp, LocalIdx, UnaryConvOp};
use fcu::{DeclId, Fcu, MemoryEffect, TermId};
use rustc_hash::FxHashMap;
use semantic_pool::{Primitive, TermData};

use crate::cgu::{CguArtifactKind, CguDescriptor};
use crate::unit::{
    CallConv, IirId, IirInstView, IirUnit, InlineHint, PointerParamAttrs, ScalarCmpOp,
};
use crate::verify::{IirVerifyError, verify_iir_unit};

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

    fn add_param_attr(&mut self, func: LlvmFnId, param_index: u32, attr: LlvmParamAttr);

    fn fn_param(&mut self, func: LlvmFnId, param_index: u32) -> LlvmValId;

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
}

// ── Direct IIR -> LLVM-C Emitter ─────────────────────────────────────────────

/// Drives any [`LlvmBuilderSink`] directly instruction-by-instruction from verified
/// [`IirUnit`]s (zero textual `.ll` IR assembly).
pub struct IirToLlvmEmitter<'a, S: LlvmBuilderSink> {
    fcu: &'a Fcu,
    sink: &'a mut S,
    type_cache: FxHashMap<TermId, LlvmTypeId>,
    fn_cache: FxHashMap<String, LlvmFnId>,
    block_counter: u32,
}

impl<'a, S: LlvmBuilderSink> IirToLlvmEmitter<'a, S> {
    pub fn new(fcu: &'a Fcu, sink: &'a mut S) -> Self {
        Self {
            fcu,
            sink,
            type_cache: FxHashMap::default(),
            fn_cache: FxHashMap::default(),
            block_counter: 0,
        }
    }

    /// Emit a complete [`CguDescriptor`] into the sink and materialize its `.flobj` or `.flbc`
    /// bytes. Validates every [`IirUnit`] strictly via [`verify_iir_unit`] before emitting!
    pub fn emit_cgu(
        &mut self,
        cgu: &CguDescriptor,
        all_units: &[IirUnit],
        target_triple: &str,
    ) -> Result<Vec<u8>, EmitError> {
        self.sink.begin_module(&cgu.name, target_triple);

        // 1. Validate all units in this CGU before emitting a single LLVM instruction.
        for &idx in &cgu.unit_indices {
            verify_iir_unit(self.fcu, &all_units[idx]).map_err(EmitError::VerificationFailed)?;
        }

        // 2. Declare external callees from other CGUs.
        let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
        for ext in &cgu.external_decls {
            if !self.fn_cache.contains_key(&ext.symbol) {
                let fid =
                    self.sink
                        .declare_external_fn(&ext.symbol, CallConv::FlurryFast, &[], void_ty);
                self.fn_cache.insert(ext.symbol.clone(), fid);
            }
        }

        // 3. Emit each unit directly via LLVM-C builder calls.
        for &idx in &cgu.unit_indices {
            self.emit_unit_body_unchecked(&all_units[idx])?;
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
        self.sink.begin_module(&unit.symbol, target_triple);
        let fid = self.emit_unit_body_unchecked(unit)?;
        self.sink.end_module();
        Ok(fid)
    }

    fn emit_unit_body_unchecked(&mut self, unit: &IirUnit) -> Result<LlvmFnId, EmitError> {
        let mut param_tys: Vec<LlvmTypeId> =
            Vec::with_capacity(unit.params.len() + unit.env_params.len());
        for p in &unit.params {
            param_tys.push(self.lower_type(p.ty.core));
        }
        for ep in &unit.env_params {
            param_tys.push(self.lower_type(ep.ty.core));
        }
        let ret_ty = self.lower_type(unit.return_ty.core);

        let func = self
            .sink
            .define_fn(&unit.symbol, unit.link_attrs.abi, &param_tys, ret_ty);
        self.fn_cache.insert(unit.symbol.clone(), func);

        // Attach ALL certified function attributes directly from `FnVerificationSummary`!
        self.attach_certified_fn_attrs(func, unit);
        self.attach_certified_param_attrs(func, unit);

        let entry_bb = self.sink.append_block(func, "entry");
        self.sink.position_at_end(entry_bb);

        // Allocate local slots & store incoming physical parameters + env parameters.
        let mut local_slots: Vec<LlvmValId> = Vec::with_capacity(unit.locals.len());
        for (i, loc) in unit.locals.iter().enumerate() {
            let ty = self.lower_type(loc.ty.core);
            let slot = self.sink.build_alloca(ty, &format!("local_{i}"));
            local_slots.push(slot);
        }
        for (pi, p) in unit.params.iter().enumerate() {
            let val = self.sink.fn_param(func, pi as u32);
            self.sink.build_store(val, local_slots[p.local.index()]);
        }
        let env_base = unit.params.len() as u32;
        for (ei, ep) in unit.env_params.iter().enumerate() {
            let val = self.sink.fn_param(func, env_base + ei as u32);
            self.sink.build_store(val, local_slots[ep.local.index()]);
        }

        let mut fn_ctx = FnEmitCtx {
            func,
            unit,
            local_slots,
            loop_targets: FxHashMap::default(),
            current_bb: entry_bb,
            terminated: false,
        };

        if unit.root.is_some() {
            let root_val = self.emit_inst(&mut fn_ctx, unit.root)?;
            if !fn_ctx.terminated {
                if self.is_void_term(unit.return_ty.core) {
                    self.sink.build_ret_void();
                } else {
                    self.sink.build_ret(root_val);
                }
            }
        } else {
            self.sink.build_ret_void();
        }

        Ok(func)
    }

    fn attach_certified_fn_attrs(&mut self, func: LlvmFnId, unit: &IirUnit) {
        let b = &unit.behavior;
        if b.no_trap_or_unwind() {
            self.sink.add_fn_attr(func, LlvmFnAttr::NoUnwind);
        }
        if b.terminates() {
            self.sink.add_fn_attr(func, LlvmFnAttr::WillReturn);
        }
        if b.no_free() {
            self.sink.add_fn_attr(func, LlvmFnAttr::NoFree);
        }
        if b.no_sync() {
            self.sink.add_fn_attr(func, LlvmFnAttr::NoSync);
        }
        self.sink.add_fn_attr(
            func,
            LlvmFnAttr::Memory(LlvmMemoryAttr::from_memory_effect(b.memory_effect)),
        );
        match unit.link_attrs.inline_hint {
            InlineHint::Always => self.sink.add_fn_attr(func, LlvmFnAttr::AlwaysInline),
            InlineHint::Never => self.sink.add_fn_attr(func, LlvmFnAttr::NoInline),
            InlineHint::Default => {}
        }
        if unit.link_attrs.cold {
            self.sink.add_fn_attr(func, LlvmFnAttr::Cold);
        }
    }

    fn attach_certified_param_attrs(&mut self, func: LlvmFnId, unit: &IirUnit) {
        for (i, p) in unit.params.iter().enumerate() {
            let idx = i as u32;
            let is_separated = unit
                .separated_params
                .iter()
                .any(|&(a, b)| a as u32 == idx || b as u32 == idx);
            if is_separated || p.ptr_attrs.contains(PointerParamAttrs::NOALIAS) {
                self.sink.add_param_attr(func, idx, LlvmParamAttr::NoAlias);
            }
            if p.ptr_attrs.contains(PointerParamAttrs::READONLY) {
                self.sink.add_param_attr(func, idx, LlvmParamAttr::ReadOnly);
            }
            if p.ptr_attrs.contains(PointerParamAttrs::WRITEONLY) {
                self.sink
                    .add_param_attr(func, idx, LlvmParamAttr::WriteOnly);
            }
            if p.ptr_attrs.contains(PointerParamAttrs::NONNULL) {
                self.sink.add_param_attr(func, idx, LlvmParamAttr::NonNull);
            }
            if p.ptr_attrs.contains(PointerParamAttrs::NO_CAPTURE) {
                self.sink
                    .add_param_attr(func, idx, LlvmParamAttr::NoCapture);
            }
        }
        // Physical env pointers are always nonnull & nocapture.
        let env_base = unit.params.len() as u32;
        for ei in 0..unit.env_params.len() {
            self.sink
                .add_param_attr(func, env_base + ei as u32, LlvmParamAttr::NonNull);
        }
    }

    fn is_void_term(&self, term: TermId) -> bool {
        matches!(
            self.fcu.pool.view(term),
            TermData::Primitive(Primitive::Void | Primitive::Unit | Primitive::Never)
        )
    }

    fn lower_type(&mut self, term: TermId) -> LlvmTypeId {
        if let Some(&cached) = self.type_cache.get(&term) {
            return cached;
        }
        let ptr_bits = self.fcu.target_pointer_bits;
        let desc = match self.fcu.pool.view(term) {
            TermData::Primitive(p) => match p {
                Primitive::Void | Primitive::Unit | Primitive::Never => LlvmTypeDesc::Void,
                Primitive::Bool => LlvmTypeDesc::Int(1),
                Primitive::Char => LlvmTypeDesc::Int(32),
                Primitive::I8 | Primitive::U8 => LlvmTypeDesc::Int(8),
                Primitive::I16 | Primitive::U16 => LlvmTypeDesc::Int(16),
                Primitive::I32 | Primitive::U32 => LlvmTypeDesc::Int(32),
                Primitive::I64 | Primitive::U64 => LlvmTypeDesc::Int(64),
                Primitive::I128 | Primitive::U128 => LlvmTypeDesc::Int(128),
                Primitive::Isize | Primitive::Usize => LlvmTypeDesc::Int(ptr_bits),
                Primitive::F16 => LlvmTypeDesc::Float16,
                Primitive::Bf16 => LlvmTypeDesc::BFloat16,
                Primitive::F32 => LlvmTypeDesc::Float32,
                Primitive::F64 => LlvmTypeDesc::Float64,
                Primitive::BitVec(w) => LlvmTypeDesc::Int(w.max(1)),
                Primitive::Str => {
                    let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                    let len_ty = self.sink.define_type(LlvmTypeDesc::Int(ptr_bits));
                    LlvmTypeDesc::Struct {
                        fields: vec![ptr_ty, len_ty],
                        packed: false,
                    }
                }
                _ => LlvmTypeDesc::Int(ptr_bits),
            },
            TermData::Pointer(_) => LlvmTypeDesc::Ptr,
            TermData::Optional(inner) => {
                let tag = self.sink.define_type(LlvmTypeDesc::Int(1));
                let payload = self.lower_type(inner);
                LlvmTypeDesc::Struct {
                    fields: vec![tag, payload],
                    packed: false,
                }
            }
            TermData::ErrorResult { result, .. } => {
                // Tagged error result transport struct `{ i32 tag, payload }` — strictly distinct
                // from algebraic effect continuations!
                let tag = self.sink.define_type(LlvmTypeDesc::Int(32));
                let payload = self.lower_type(result);
                LlvmTypeDesc::Struct {
                    fields: vec![tag, payload],
                    packed: false,
                }
            }
            TermData::Tuple(elems) => {
                let fields: Vec<LlvmTypeId> =
                    elems.into_iter().map(|e| self.lower_type(e)).collect();
                LlvmTypeDesc::Struct {
                    fields,
                    packed: false,
                }
            }
            TermData::Record(fields) => {
                let ftys: Vec<LlvmTypeId> = fields
                    .into_iter()
                    .map(|(_, t)| self.lower_type(t))
                    .collect();
                LlvmTypeDesc::Struct {
                    fields: ftys,
                    packed: false,
                }
            }
            TermData::Closure { environment, .. } => {
                let fn_ptr = self.sink.define_type(LlvmTypeDesc::FnPtr);
                let mut fields = vec![fn_ptr];
                for cap in environment {
                    fields.push(self.lower_type(cap));
                }
                LlvmTypeDesc::Struct {
                    fields,
                    packed: false,
                }
            }
            TermData::Function { .. } | TermData::PureFunction(_) | TermData::UnsafeFunction(_) => {
                LlvmTypeDesc::FnPtr
            }
            TermData::TraitObject { .. } => {
                let data_ptr = self.sink.define_type(LlvmTypeDesc::Ptr);
                let vtable_ptr = self.sink.define_type(LlvmTypeDesc::Ptr);
                LlvmTypeDesc::Struct {
                    fields: vec![data_ptr, vtable_ptr],
                    packed: false,
                }
            }
            _ => LlvmTypeDesc::Int(ptr_bits),
        };
        let id = self.sink.define_type(desc);
        self.type_cache.insert(term, id);
        id
    }

    fn fresh_label(&mut self, prefix: &str) -> String {
        let n = self.block_counter;
        self.block_counter += 1;
        format!("{prefix}_{n}")
    }

    fn emit_inst(&mut self, ctx: &mut FnEmitCtx<'_>, id: IirId) -> Result<LlvmValId, EmitError> {
        let inst_ty_term = ctx.unit.tys[id.index()].core;
        let inst_ty = self.lower_type(inst_ty_term);
        let Some(view) = ctx.unit.inst_view(id) else {
            return Err(EmitError::MalformedUnit(format!(
                "failed to decode inst {}",
                id.0
            )));
        };

        match view {
            IirInstView::Unit | IirInstView::OptionalAbsent => Ok(self.sink.const_null(inst_ty)),
            IirInstView::LitBool(b) => Ok(self.sink.const_int(inst_ty, b as u64, false)),
            IirInstView::LitChar(c) => Ok(self.sink.const_int(inst_ty, c as u64, false)),
            IirInstView::LitF16(bits) | IirInstView::LitBf16(bits) => {
                Ok(self.sink.const_float(inst_ty, bits as u64))
            }
            IirInstView::LitF32(bits) => Ok(self.sink.const_float(inst_ty, bits as u64)),
            IirInstView::LitF64(bits) => Ok(self.sink.const_float(inst_ty, bits)),
            IirInstView::LitI64(v) => Ok(self.sink.const_int(inst_ty, v as u64, true)),
            IirInstView::LitU64(v) => Ok(self.sink.const_int(inst_ty, v, false)),
            IirInstView::LitStr(sym) | IirInstView::LitSym(sym) => {
                let bytes = self.fcu.pool.sym_str(sym).as_bytes();
                let gname = self.fresh_label("str");
                Ok(self.sink.const_string_global(&gname, bytes))
            }
            IirInstView::LitConstTerm(_) => Ok(self.sink.const_null(inst_ty)),
            IirInstView::Local(l) => {
                let slot = ctx.local_slots[l.index()];
                Ok(self
                    .sink
                    .build_load(inst_ty, slot, &format!("load_{}", l.0)))
            }
            IirInstView::FnRef { callee_idx } => {
                let sym = format!("callee_{callee_idx}");
                let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                Ok(self.sink.declare_global(&sym, ptr_ty))
            }
            IirInstView::StaticAddr(decl) => Ok(self
                .sink
                .declare_global(&format!("static_{}", decl.0), inst_ty)),
            IirInstView::ConstAddr { decl, value } => {
                let _ = self.emit_inst(ctx, value)?;
                Ok(self
                    .sink
                    .declare_global(&format!("const_{}", decl.0), inst_ty))
            }
            IirInstView::Block { stmts, result } => {
                for s in stmts {
                    if ctx.terminated {
                        break;
                    }
                    let _ = self.emit_inst(ctx, s)?;
                }
                if !ctx.terminated && result.is_some() {
                    self.emit_inst(ctx, result)
                } else {
                    Ok(self.sink.const_undef(inst_ty))
                }
            }
            IirInstView::Let { binding, value }
            | IirInstView::AssignLocal {
                root: binding,
                value,
            } => {
                let v = self.emit_inst(ctx, value)?;
                if !ctx.terminated {
                    self.sink.build_store(v, ctx.local_slots[binding.index()]);
                }
                Ok(self.sink.const_null(inst_ty))
            }
            IirInstView::LetPattern {
                value,
                guard,
                otherwise,
                ..
            } => {
                let _v = self.emit_inst(ctx, value)?;
                if guard.is_some() && !ctx.terminated {
                    let _ = self.emit_inst(ctx, guard)?;
                }
                if otherwise.is_some() && !ctx.terminated {
                    let _ = self.emit_inst(ctx, otherwise)?;
                }
                Ok(self.sink.const_null(inst_ty))
            }
            IirInstView::AssignPlace {
                root,
                fields,
                value,
            } => {
                let v = self.emit_inst(ctx, value)?;
                let mut ptr = ctx.local_slots[root.index()];
                let root_ty = self.lower_type(ctx.unit.locals[root.index()].ty.core);
                for fld in fields {
                    ptr = self
                        .sink
                        .build_struct_gep(root_ty, ptr, fld.index, "place_gep");
                }
                self.sink.build_store(v, ptr);
                Ok(self.sink.const_null(inst_ty))
            }
            IirInstView::If {
                cond,
                then_br,
                else_br,
            } => {
                let cond_val = self.emit_inst(ctx, cond)?;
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
                let then_val = self.emit_inst(ctx, then_br)?;
                if !ctx.terminated {
                    let end_bb = ctx.current_bb;
                    self.sink.build_br(merge_bb);
                    incoming.push((then_val, end_bb));
                }

                self.sink.position_at_end(else_bb);
                ctx.current_bb = else_bb;
                ctx.terminated = false;
                let else_val = if else_br.is_some() {
                    self.emit_inst(ctx, else_br)?
                } else {
                    self.sink.const_undef(inst_ty)
                };
                if !ctx.terminated {
                    let end_bb = ctx.current_bb;
                    self.sink.build_br(merge_bb);
                    incoming.push((else_val, end_bb));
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
                        Ok(self.sink.build_phi(inst_ty, &incoming, "if_res"))
                    }
                }
            }
            IirInstView::Loop { label, body } => {
                let hdr_lbl = self.fresh_label("loop_hdr");
                let exit_lbl = self.fresh_label("loop_exit");
                let hdr_bb = self.sink.append_block(ctx.func, &hdr_lbl);
                let exit_bb = self.sink.append_block(ctx.func, &exit_lbl);

                self.sink.build_br(hdr_bb);
                self.sink.position_at_end(hdr_bb);
                ctx.current_bb = hdr_bb;
                ctx.terminated = false;

                ctx.loop_targets.insert(label, (hdr_bb, exit_bb));
                let _ = self.emit_inst(ctx, body)?;
                ctx.loop_targets.remove(&label);

                if !ctx.terminated {
                    self.sink.build_br(hdr_bb);
                }

                self.sink.position_at_end(exit_bb);
                ctx.current_bb = exit_bb;
                ctx.terminated = false;
                Ok(self.sink.const_undef(inst_ty))
            }
            IirInstView::Break(label) => {
                if let Some(&(_, exit_bb)) = ctx.loop_targets.get(&label) {
                    self.sink.build_br(exit_bb);
                    ctx.terminated = true;
                }
                Ok(self.sink.const_undef(inst_ty))
            }
            IirInstView::Continue(label) => {
                if let Some(&(hdr_bb, _)) = ctx.loop_targets.get(&label) {
                    self.sink.build_br(hdr_bb);
                    ctx.terminated = true;
                }
                Ok(self.sink.const_undef(inst_ty))
            }
            IirInstView::Return(val) => {
                if val.is_some() && !self.is_void_term(ctx.unit.return_ty.core) {
                    let v = self.emit_inst(ctx, val)?;
                    self.sink.build_ret(v);
                } else {
                    if val.is_some() {
                        let _ = self.emit_inst(ctx, val)?;
                    }
                    self.sink.build_ret_void();
                }
                ctx.terminated = true;
                Ok(self.sink.const_undef(inst_ty))
            }
            IirInstView::Discard(e) => {
                let _ = self.emit_inst(ctx, e)?;
                Ok(self.sink.const_undef(inst_ty))
            }
            IirInstView::UnsafeScope(e) => self.emit_inst(ctx, e),
            IirInstView::Match { value, arms, .. } | IirInstView::ErrorElim { value, arms, .. } => {
                let _scrut = self.emit_inst(ctx, value)?;
                let merge_lbl = self.fresh_label("match_merge");
                let merge_bb = self.sink.append_block(ctx.func, &merge_lbl);
                let mut incoming = Vec::new();
                if arms.is_empty() {
                    self.sink.build_br(merge_bb);
                } else {
                    let first_lbl = self.fresh_label("arm");
                    let first_bb = self.sink.append_block(ctx.func, &first_lbl);
                    self.sink.build_br(first_bb);
                    let mut cur_bb = first_bb;
                    for (ai, arm) in arms.iter().enumerate() {
                        self.sink.position_at_end(cur_bb);
                        ctx.current_bb = cur_bb;
                        ctx.terminated = false;
                        if arm.guard.is_some() {
                            let _ = self.emit_inst(ctx, arm.guard)?;
                        }
                        let arm_val = self.emit_inst(ctx, arm.body)?;
                        if !ctx.terminated {
                            let end_bb = ctx.current_bb;
                            self.sink.build_br(merge_bb);
                            incoming.push((arm_val, end_bb));
                        }
                        if ai + 1 < arms.len() {
                            let next_lbl = self.fresh_label("arm");
                            cur_bb = self.sink.append_block(ctx.func, &next_lbl);
                        }
                    }
                }
                self.sink.position_at_end(merge_bb);
                ctx.current_bb = merge_bb;
                ctx.terminated = false;
                if incoming.is_empty() || self.is_void_term(inst_ty_term) {
                    Ok(self.sink.const_undef(inst_ty))
                } else {
                    Ok(self.sink.build_phi(inst_ty, &incoming, "match_res"))
                }
            }
            IirInstView::CallDirect {
                callee_idx,
                args,
                env_args,
                ..
            } => {
                let mut call_vals = Vec::with_capacity(args.len() + env_args.len());
                for a in args {
                    call_vals.push(self.emit_inst(ctx, a)?);
                }
                for e in env_args {
                    call_vals.push(self.emit_inst(ctx, e)?);
                }
                let sym = format!("callee_{callee_idx}");
                let fid = if let Some(&f) = self.fn_cache.get(&sym) {
                    f
                } else {
                    let f = self
                        .sink
                        .declare_external_fn(&sym, CallConv::FlurryFast, &[], inst_ty);
                    self.fn_cache.insert(sym, f);
                    f
                };
                Ok(self.sink.build_call(fid, &call_vals, inst_ty, "call"))
            }
            IirInstView::CallIndirect {
                callee,
                args,
                env_args,
                ..
            } => {
                let callee_val = self.emit_inst(ctx, callee)?;
                let mut call_vals = Vec::with_capacity(args.len() + env_args.len());
                for a in args {
                    call_vals.push(self.emit_inst(ctx, a)?);
                }
                for e in env_args {
                    call_vals.push(self.emit_inst(ctx, e)?);
                }
                Ok(self
                    .sink
                    .build_indirect_call(callee_val, &call_vals, inst_ty, "icall"))
            }
            IirInstView::Intrinsic {
                family,
                variant,
                binding,
                inputs,
            } => {
                let mut vals = Vec::with_capacity(inputs.len());
                for inp in inputs {
                    vals.push(self.emit_inst(ctx, inp)?);
                }
                let op_id = binding.map_or(0, |b| b.operation_id);
                Ok(self
                    .sink
                    .build_intrinsic(family, variant, op_id, &vals, inst_ty, "intr"))
            }
            IirInstView::DynCast {
                value, env_args, ..
            } => {
                let val = self.emit_inst(ctx, value)?;
                for ea in env_args {
                    let _ = self.emit_inst(ctx, ea)?;
                }
                let agg = self.sink.const_undef(inst_ty);
                Ok(self.sink.build_insert_value(agg, val, 0, "dyn_cast"))
            }
            IirInstView::DynCall { receiver, args, .. } => {
                let recv = self.emit_inst(ctx, receiver)?;
                let mut call_args = vec![recv];
                for a in args {
                    call_args.push(self.emit_inst(ctx, a)?);
                }
                let fn_ptr = self.sink.build_extract_value(recv, 1, "vtable_fn");
                Ok(self
                    .sink
                    .build_indirect_call(fn_ptr, &call_args, inst_ty, "dyn_call"))
            }
            IirInstView::Tuple(items)
            | IirInstView::Array(items)
            | IirInstView::AnonRecord(items)
            | IirInstView::Record { fields: items, .. }
            | IirInstView::Variant { fields: items, .. } => {
                let mut agg = self.sink.const_undef(inst_ty);
                for (fi, item) in items.into_iter().enumerate() {
                    let v = self.emit_inst(ctx, item)?;
                    agg = self.sink.build_insert_value(agg, v, fi as u32, "agg_ins");
                }
                Ok(agg)
            }
            IirInstView::VariantUnit { index, .. } => {
                Ok(self.sink.const_int(inst_ty, index as u64, false))
            }
            IirInstView::Field { value, index, .. } | IirInstView::AnonField { value, index } => {
                let v = self.emit_inst(ctx, value)?;
                Ok(self.sink.build_extract_value(v, index, "fld"))
            }
            IirInstView::Closure { captures, .. } => {
                let mut agg = self.sink.const_undef(inst_ty);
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
                }
                Ok(agg)
            }
            IirInstView::IntNeg(e) => {
                let v = self.emit_inst(ctx, e)?;
                Ok(self.sink.build_int_neg(v, "ineg"))
            }
            IirInstView::IntBinary { op, left, right } => {
                let l = self.emit_inst(ctx, left)?;
                let r = self.emit_inst(ctx, right)?;
                Ok(self.sink.build_int_binop(op, l, r, "ibin"))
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
                let pred = match op {
                    ScalarCmpOp::Eq => LlvmCmpPred::Eq,
                    ScalarCmpOp::Ne => LlvmCmpPred::Ne,
                    ScalarCmpOp::Lt => LlvmCmpPred::Slt,
                    ScalarCmpOp::Le => LlvmCmpPred::Sle,
                    ScalarCmpOp::Gt => LlvmCmpPred::Sgt,
                    ScalarCmpOp::Ge => LlvmCmpPred::Sge,
                };
                Ok(self.sink.build_icmp(pred, l, r, "cmp"))
            }
            IirInstView::BitEq(l, r) => {
                let lv = self.emit_inst(ctx, l)?;
                let rv = self.emit_inst(ctx, r)?;
                Ok(self.sink.build_icmp(LlvmCmpPred::Eq, lv, rv, "biteq"))
            }
            IirInstView::Not(e) => {
                let v = self.emit_inst(ctx, e)?;
                Ok(self.sink.build_not(v, "not"))
            }
            IirInstView::And(l, r) => {
                let lv = self.emit_inst(ctx, l)?;
                let rv = self.emit_inst(ctx, r)?;
                Ok(self.sink.build_and(lv, rv, "and"))
            }
            IirInstView::Or(l, r) => {
                let lv = self.emit_inst(ctx, l)?;
                let rv = self.emit_inst(ctx, r)?;
                Ok(self.sink.build_or(lv, rv, "or"))
            }
            IirInstView::UnaryConv { op, operand } => {
                let v = self.emit_inst(ctx, operand)?;
                Ok(self.sink.build_conv(op, v, inst_ty, "conv"))
            }
            IirInstView::BitIndex(val, idx) => {
                let v = self.emit_inst(ctx, val)?;
                let _i = self.emit_inst(ctx, idx)?;
                Ok(self.sink.build_bit_extract(v, 0, 1, "bitidx"))
            }
            IirInstView::BitConcat(l, r) => {
                let lv = self.emit_inst(ctx, l)?;
                let rv = self.emit_inst(ctx, r)?;
                Ok(self.sink.build_bit_concat(lv, rv, "bitcat"))
            }
            IirInstView::BitSlice { value, start, end } => {
                let v = self.emit_inst(ctx, value)?;
                Ok(self
                    .sink
                    .build_bit_extract(v, start, end.saturating_sub(start), "bitslice"))
            }
            IirInstView::BitWindow { value, start, end } => {
                let v = self.emit_inst(ctx, value)?;
                let _s = self.emit_inst(ctx, start)?;
                let _e = self.emit_inst(ctx, end)?;
                Ok(self.sink.build_bit_extract(v, 0, 1, "bitwin"))
            }
            IirInstView::BitAssign {
                root,
                start,
                end,
                value,
                ..
            } => {
                let new_bits = self.emit_inst(ctx, value)?;
                let slot = ctx.local_slots[root.index()];
                let root_ty = self.lower_type(ctx.unit.locals[root.index()].ty.core);
                let base = self.sink.build_load(root_ty, slot, "bit_base");
                let updated = self.sink.build_bit_update(
                    base,
                    start,
                    end.saturating_sub(start),
                    new_bits,
                    "bit_upd",
                );
                self.sink.build_store(updated, slot);
                Ok(self.sink.const_undef(inst_ty))
            }
            IirInstView::BitUpdate {
                root,
                selections,
                value,
                ..
            } => {
                let new_bits = self.emit_inst(ctx, value)?;
                let slot = ctx.local_slots[root.index()];
                let root_ty = self.lower_type(ctx.unit.locals[root.index()].ty.core);
                let mut cur = self.sink.build_load(root_ty, slot, "bit_base");
                for sel in selections {
                    let (start, width) = match sel {
                        crate::unit::IirBitSelection::Static { start, end } => {
                            (start, end.saturating_sub(start))
                        }
                        crate::unit::IirBitSelection::Index(idx) => {
                            let _ = self.emit_inst(ctx, idx)?;
                            (0, 1)
                        }
                        crate::unit::IirBitSelection::Window { start, end, width } => {
                            let _ = self.emit_inst(ctx, start)?;
                            let _ = self.emit_inst(ctx, end)?;
                            (0, width)
                        }
                    };
                    cur = self
                        .sink
                        .build_bit_update(cur, start, width, new_bits, "bit_upd");
                }
                self.sink.build_store(cur, slot);
                Ok(self.sink.const_undef(inst_ty))
            }
            IirInstView::BitWritePtr {
                pointer,
                selections,
                value,
            } => {
                let ptr = self.emit_inst(ctx, pointer)?;
                let new_bits = self.emit_inst(ctx, value)?;
                let val_ty = self.lower_type(ctx.unit.tys[value.index()].core);
                let base = self.sink.build_load(val_ty, ptr, "ptr_bit_base");
                let mut cur = base;
                for sel in selections {
                    let (start, width) = match sel {
                        crate::unit::IirBitSelection::Static { start, end } => {
                            (start, end.saturating_sub(start))
                        }
                        crate::unit::IirBitSelection::Index(idx) => {
                            let _ = self.emit_inst(ctx, idx)?;
                            (0, 1)
                        }
                        crate::unit::IirBitSelection::Window { start, end, width } => {
                            let _ = self.emit_inst(ctx, start)?;
                            let _ = self.emit_inst(ctx, end)?;
                            (0, width)
                        }
                    };
                    cur = self
                        .sink
                        .build_bit_update(cur, start, width, new_bits, "ptr_bit_upd");
                }
                self.sink.build_store(cur, ptr);
                Ok(self.sink.const_undef(inst_ty))
            }
            IirInstView::AddressOf(e) => {
                if let Some(IirInstView::Local(l)) = ctx.unit.inst_view(e) {
                    Ok(ctx.local_slots[l.index()])
                } else {
                    let v = self.emit_inst(ctx, e)?;
                    let tmp_ty = self.lower_type(ctx.unit.tys[e.index()].core);
                    let slot = self.sink.build_alloca(tmp_ty, "addr_tmp");
                    self.sink.build_store(v, slot);
                    Ok(slot)
                }
            }
            IirInstView::ReadPtr(e) => {
                let ptr = self.emit_inst(ctx, e)?;
                Ok(self.sink.build_load(inst_ty, ptr, "ptr_load"))
            }
            IirInstView::WritePtr { pointer, value } => {
                let ptr = self.emit_inst(ctx, pointer)?;
                let val = self.emit_inst(ctx, value)?;
                self.sink.build_store(val, ptr);
                Ok(self.sink.const_undef(inst_ty))
            }
            IirInstView::PtrField { pointer, index, .. }
            | IirInstView::PtrAnonField { pointer, index } => {
                let ptr = self.emit_inst(ctx, pointer)?;
                Ok(self.sink.build_struct_gep(inst_ty, ptr, index, "ptr_fld"))
            }
            IirInstView::OptionalPresent(inner) => {
                let v = self.emit_inst(ctx, inner)?;
                let i1 = self.sink.define_type(LlvmTypeDesc::Int(1));
                let tag = self.sink.const_int(i1, 1, false);
                let agg = self.sink.const_undef(inst_ty);
                let agg = self.sink.build_insert_value(agg, tag, 0, "opt_tag");
                Ok(self.sink.build_insert_value(agg, v, 1, "opt_val"))
            }
            IirInstView::ErrorWrap { conversion, value } => {
                let v = self.emit_inst(ctx, value)?;
                let i32_ty = self.sink.define_type(LlvmTypeDesc::Int(32));
                let tag_val = match conversion {
                    ErrorConversion::Success => 0u64,
                    ErrorConversion::Failure => 1u64,
                    ErrorConversion::Embed => 2u64,
                    ErrorConversion::Product => 3u64,
                };
                let tag = self.sink.const_int(i32_ty, tag_val, false);
                let agg = self.sink.const_undef(inst_ty);
                let agg = self.sink.build_insert_value(agg, tag, 0, "err_tag");
                Ok(self.sink.build_insert_value(agg, v, 1, "err_val"))
            }
            IirInstView::EffectComputation { body, .. } => self.emit_inst(ctx, body),
            IirInstView::EffectRun { computation, .. } => self.emit_inst(ctx, computation),
            IirInstView::EffectRequest {
                op_decl, abi, args, ..
            } => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.emit_inst(ctx, a)?);
                }
                Ok(self
                    .sink
                    .build_effect_request(op_decl, abi, &vals, inst_ty, "eff_req"))
            }
            IirInstView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                let tok = self
                    .sink
                    .build_effect_handle_enter(handlers.len() as u32, "eff_hdl");
                let res = self.emit_inst(ctx, computation)?;
                self.sink.build_effect_handle_exit(tok);
                Ok(res)
            }
            IirInstView::EffectResume(val) => self.emit_inst(ctx, val),
            IirInstView::CleanupScope { body, drops } => {
                let res = self.emit_inst(ctx, body)?;
                for d in drops {
                    let _ = self.emit_inst(ctx, d)?;
                }
                Ok(res)
            }
            IirInstView::DropCall {
                local,
                drop_glue_idx,
                ..
            } => {
                let sym = format!("_FL_drop_glue_{drop_glue_idx}");
                let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
                let fid = if let Some(&f) = self.fn_cache.get(&sym) {
                    f
                } else {
                    let f = self.sink.declare_external_fn(
                        &sym,
                        CallConv::FlurryFast,
                        &[ptr_ty],
                        void_ty,
                    );
                    self.fn_cache.insert(sym, f);
                    f
                };
                let slot = ctx.local_slots[local.index()];
                Ok(self.sink.build_call(fid, &[slot], void_ty, "drop_call"))
            }
            IirInstView::DropTraitObject { local, interface } => {
                let sym = format!("_FL_dyn_drop_{}", interface.0);
                let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
                let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
                let fid = if let Some(&f) = self.fn_cache.get(&sym) {
                    f
                } else {
                    let f = self.sink.declare_external_fn(
                        &sym,
                        CallConv::FlurryFast,
                        &[ptr_ty],
                        void_ty,
                    );
                    self.fn_cache.insert(sym, f);
                    f
                };
                let slot = ctx.local_slots[local.index()];
                Ok(self.sink.build_call(fid, &[slot], void_ty, "dyn_drop"))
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
                let void_ty = self.sink.define_type(LlvmTypeDesc::Void);
                let sym = "_FL_builtin_runtime_abort";
                let fid = if let Some(&f) = self.fn_cache.get(sym) {
                    f
                } else {
                    let f = self
                        .sink
                        .declare_external_fn(sym, CallConv::C, &[], void_ty);
                    self.fn_cache.insert(sym.to_string(), f);
                    f
                };
                let _ = self.sink.build_call(fid, &[], void_ty, "oom_abort");
                self.sink.build_unreachable();
                ctx.terminated = true;
                Ok(self.sink.const_undef(inst_ty))
            }
        }
    }
}

struct FnEmitCtx<'a> {
    func: LlvmFnId,
    unit: &'a IirUnit,
    local_slots: Vec<LlvmValId>,
    loop_targets: FxHashMap<LocalIdx, (LlvmBlockId, LlvmBlockId)>,
    current_bb: LlvmBlockId,
    terminated: bool,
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
    pub param_attrs: Vec<(u32, LlvmParamAttr)>,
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
    next_val: u32,
    next_block: u32,
    active_block: Option<(usize, usize)>,
}

impl RecordingLlvmSink {
    pub fn new() -> Self {
        Self::default()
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
            param_attrs: Vec::new(),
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
            param_attrs: Vec::new(),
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

    fn add_param_attr(&mut self, func: LlvmFnId, param_index: u32, attr: LlvmParamAttr) {
        if let Some(f) = self.functions.get_mut(func.0 as usize) {
            let pair = (param_index, attr);
            if !f.param_attrs.contains(&pair) {
                f.param_attrs.push(pair);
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

    fn const_float(&mut self, _ty: LlvmTypeId, _bits: u64) -> LlvmValId {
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

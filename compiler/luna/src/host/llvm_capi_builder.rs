//! Direct in-process LLVM-C `IRBuilder` implementation of [`fcu_iir::LlvmBuilderSink`].
//!
//! Dynamically loads `libLLVM` via POSIX `dlopen`/`dlsym` (matching [`super::tools`]'s
//! `llvm_capi` discovery model) and drives `LLVMModuleCreateWithNameInContext`,
//! `LLVMCreateBuilderInContext`, `LLVMAddFunction`, `LLVMAppendBasicBlockInContext`,
//! `LLVMBuild*`, `LLVMAddAttributeAtIndex`, `LLVMRunPasses`,
//! `LLVMWriteBitcodeToMemoryBuffer`, and `LLVMTargetMachineEmitToMemoryBuffer`
//! directly from [`fcu_iir::IirUnit`] — with ZERO textual `.ll` IR generation and
//! ZERO `LLVMParseIRInContext` re-parsing.
//!
//! Thread-safety: every [`LlvmCapiBuilderSink`] owns an independent per-CGU
//! `LLVMContextRef`, `LLVMModuleRef`, `LLVMBuilderRef`, and `LLVMTargetMachineRef`,
//! allowing parallel CGU codegen across worker threads with zero lock contention
//! whenever `LLVMIsMultithreaded() != 0`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use body_ir::{EffectAbi, FloatOp, IntegerOp, UnaryConvOp};
use fcu::{DeclAttrBits, DeclFlags, DeclId, Fcu, TermId};
use fcu_iir::{
    CallConv, CguArtifactKind, CguDescriptor, IirUnit, LlvmBlockId, LlvmBuilderSink, LlvmCmpPred,
    LlvmFnAttr, LlvmFnId, LlvmMemoryAttr, LlvmParamAttr, LlvmTypeDesc, LlvmTypeId, LlvmValId,
    LtoMode, MonoKey, OptimizationLevel as FcuOptLevel, mangle_physical_symbol,
};
use semantic_pool::{Primitive, TermData};

use super::tools::{ArtifactKind, TargetLayout, Toolchain, validate_artifact_bytes};

// ── Target & Builder Options ─────────────────────────────────────────────────

/// Configuration controlling per-CGU direct LLVM-C lowering, optimization, and emission.
#[derive(Clone, Debug)]
pub struct LlvmBuilderOptions {
    pub opt_level: FcuOptLevel,
    pub lto_mode: LtoMode,
    pub target: TargetLayout,
    pub cpu: Option<String>,
    pub attrs: Option<String>,
    pub verify_module: bool,
}

impl LlvmBuilderOptions {
    pub fn new(target: TargetLayout, opt_level: FcuOptLevel, lto_mode: LtoMode) -> Self {
        Self {
            opt_level,
            lto_mode,
            target,
            cpu: None,
            attrs: None,
            verify_module: true,
        }
    }

    pub fn with_cpu_and_attrs(mut self, cpu: Option<String>, attrs: Option<String>) -> Self {
        self.cpu = cpu;
        self.attrs = attrs;
        self
    }
}

// ── Cross-CGU Symbol & Signature Resolver ────────────────────────────────────

/// Self-contained recursive LLVM type description used by [`CguSymbolResolver`] so
/// cross-CGU and intra-CGU calls always declare and invoke exact physical signatures.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ResolvedLlvmType {
    Void,
    Int(u32),
    Float16,
    BFloat16,
    Float32,
    Float64,
    Ptr,
    FnPtr,
    Struct {
        fields: Vec<ResolvedLlvmType>,
        packed: bool,
    },
    Array {
        elem: Box<ResolvedLlvmType>,
        len: u64,
    },
}

impl ResolvedLlvmType {
    /// Lower a concrete `SemanticPool` `TermId` using the exact same rules as
    /// `fcu_iir::IirToLlvmEmitter::lower_type`.
    pub fn from_term(fcu: &Fcu, term: TermId) -> Self {
        let ptr_bits = fcu.target_pointer_bits;
        match fcu.pool.view(term) {
            TermData::Primitive(p) => match p {
                Primitive::Void | Primitive::Unit | Primitive::Never => Self::Void,
                Primitive::Bool => Self::Int(1),
                Primitive::Char => Self::Int(32),
                Primitive::I8 | Primitive::U8 => Self::Int(8),
                Primitive::I16 | Primitive::U16 => Self::Int(16),
                Primitive::I32 | Primitive::U32 => Self::Int(32),
                Primitive::I64 | Primitive::U64 => Self::Int(64),
                Primitive::I128 | Primitive::U128 => Self::Int(128),
                Primitive::Isize | Primitive::Usize => Self::Int(ptr_bits),
                Primitive::F16 => Self::Float16,
                Primitive::Bf16 => Self::BFloat16,
                Primitive::F32 => Self::Float32,
                Primitive::F64 => Self::Float64,
                Primitive::BitVec(w) => Self::Int(w.max(1)),
                Primitive::Str => Self::Struct {
                    fields: vec![Self::Ptr, Self::Int(ptr_bits)],
                    packed: false,
                },
                _ => Self::Int(ptr_bits),
            },
            TermData::Pointer(_) => Self::Ptr,
            TermData::Optional(inner) => Self::Struct {
                fields: vec![Self::Int(1), Self::from_term(fcu, inner)],
                packed: false,
            },
            TermData::ErrorResult { result, .. } => Self::Struct {
                fields: vec![Self::Int(32), Self::from_term(fcu, result)],
                packed: false,
            },
            TermData::Tuple(elems) => Self::Struct {
                fields: elems.into_iter().map(|e| Self::from_term(fcu, e)).collect(),
                packed: false,
            },
            TermData::Record(fields) => Self::Struct {
                fields: fields
                    .into_iter()
                    .map(|(_, t)| Self::from_term(fcu, t))
                    .collect(),
                packed: false,
            },
            TermData::Closure { environment, .. } => {
                let mut fields = Vec::with_capacity(1 + environment.len());
                fields.push(Self::FnPtr);
                for cap in environment {
                    fields.push(Self::from_term(fcu, cap));
                }
                Self::Struct {
                    fields,
                    packed: false,
                }
            }
            TermData::Function { .. } | TermData::PureFunction(_) | TermData::UnsafeFunction(_) => {
                Self::FnPtr
            }
            TermData::TraitObject { .. } => Self::Struct {
                fields: vec![Self::Ptr, Self::Ptr],
                packed: false,
            },
            _ => Self::Int(ptr_bits),
        }
    }
}

/// Resolved target symbol and physical ABI signature for a direct callee.
#[derive(Clone, Debug)]
pub struct ResolvedCalleeSpec {
    pub symbol: String,
    pub abi: CallConv,
    /// Explicit parameter types when known from a compiled [`IirUnit`] or signature;
    /// `None` for external C/FFI declarations whose parameter types are inferred at the callsite.
    pub param_tys: Option<Vec<ResolvedLlvmType>>,
    pub ret_ty: Option<ResolvedLlvmType>,
}

/// Maps per-caller `callee_idx` slots and cross-CGU `external_decls` to their exact
/// physical mangled symbols, calling conventions, and LLVM signatures.
#[derive(Clone, Debug, Default)]
pub struct CguSymbolResolver {
    /// `caller_symbol -> Vec<ResolvedCalleeSpec>` indexed by `callee_idx`.
    caller_callees: HashMap<String, Vec<ResolvedCalleeSpec>>,
    /// `symbol -> ResolvedCalleeSpec` for all known units & external declarations.
    by_symbol: HashMap<String, ResolvedCalleeSpec>,
}

impl CguSymbolResolver {
    /// Construct a resolver for `cgu` from `fcu` and the complete `all_units` slice.
    pub fn build(fcu: &Fcu, cgu: &CguDescriptor, all_units: &[IirUnit]) -> Self {
        let mut mono_to_unit: HashMap<(DeclId, Vec<u64>, fcu_iir::RuntimeEnvShapeId), usize> =
            HashMap::with_capacity(all_units.len());
        let mut by_symbol: HashMap<String, ResolvedCalleeSpec> =
            HashMap::with_capacity(all_units.len());

        for (idx, u) in all_units.iter().enumerate() {
            let key = mono_lookup_key(fcu, u.key);
            mono_to_unit.entry(key).or_insert(idx);

            let mut param_tys = Vec::with_capacity(u.params.len() + u.env_params.len());
            for p in &u.params {
                param_tys.push(ResolvedLlvmType::from_term(fcu, p.ty.core));
            }
            for ep in &u.env_params {
                param_tys.push(ResolvedLlvmType::from_term(fcu, ep.ty.core));
            }
            let ret_ty = ResolvedLlvmType::from_term(fcu, u.return_ty.core);
            by_symbol
                .entry(u.symbol.clone())
                .or_insert_with(|| ResolvedCalleeSpec {
                    symbol: u.symbol.clone(),
                    abi: u.link_attrs.abi,
                    param_tys: Some(param_tys),
                    ret_ty: Some(ret_ty),
                });
        }

        let mut caller_callees: HashMap<String, Vec<ResolvedCalleeSpec>> =
            HashMap::with_capacity(cgu.unit_indices.len());

        for &u_idx in &cgu.unit_indices {
            let u = &all_units[u_idx];
            let mut resolved = Vec::with_capacity(u.callees.len());
            for &callee_key in &u.callees {
                let lookup = mono_lookup_key(fcu, callee_key);
                if let Some(&target_idx) = mono_to_unit.get(&lookup) {
                    let target = &all_units[target_idx];
                    if let Some(spec) = by_symbol.get(&target.symbol) {
                        resolved.push(spec.clone());
                        continue;
                    }
                }
                // External declaration outside `all_units` (e.g. libc `puts`/`write` or
                // runtime symbol): resolve name and calling convention from `fcu.decls`.
                let spec = resolve_external_decl_spec(fcu, callee_key);
                by_symbol
                    .entry(spec.symbol.clone())
                    .or_insert_with(|| spec.clone());
                resolved.push(spec);
            }
            caller_callees.insert(u.symbol.clone(), resolved);
        }

        Self {
            caller_callees,
            by_symbol,
        }
    }

    fn resolve_caller_callee(
        &self,
        caller_symbol: &str,
        callee_idx: u32,
    ) -> Option<&ResolvedCalleeSpec> {
        self.caller_callees
            .get(caller_symbol)?
            .get(callee_idx as usize)
    }

    fn resolve_symbol(&self, symbol: &str) -> Option<&ResolvedCalleeSpec> {
        self.by_symbol.get(symbol)
    }
}

fn mono_lookup_key(fcu: &Fcu, key: MonoKey) -> (DeclId, Vec<u64>, fcu_iir::RuntimeEnvShapeId) {
    let args: Vec<u64> = fcu
        .pool
        .term_slice(key.type_args)
        .iter()
        .map(|&t| fcu.pool.stable_hash(t))
        .collect();
    (key.decl, args, key.env_shape)
}

fn resolve_external_decl_spec(fcu: &Fcu, key: MonoKey) -> ResolvedCalleeSpec {
    let flags = fcu
        .decls
        .meta(key.decl)
        .map(|m| m.flags)
        .unwrap_or_else(DeclFlags::empty);
    let attrs = fcu
        .decls
        .sigs
        .get(key.decl.0)
        .map(|s| s.attrs)
        .unwrap_or_else(DeclAttrBits::empty);

    let is_c = flags.contains(DeclFlags::C_ABI)
        || attrs.contains(DeclAttrBits::EXPORT_C)
        || attrs.contains(DeclAttrBits::NO_MANGLE);

    let symbol = if is_c {
        fcu.decls
            .meta(key.decl)
            .map(|m| fcu.pool.sym_str(m.name).to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                fcu.cold_meta
                    .decl_path(key.decl)
                    .map(|p| p.rsplit('.').next().unwrap_or(&p).to_string())
            })
            .unwrap_or_else(|| format!("ext_decl_{}", key.decl.0))
    } else {
        let pkey = fcu_iir::PhysicalCodegenKey {
            decl: key.decl,
            erased_abi_args: key.type_args,
            env_abi_kind: fcu_iir::EnvAbiKind::Empty,
            error_abi_hash: 0,
            drop_and_dispatch_hash: 0,
        };
        mangle_physical_symbol(fcu, &pkey)
    };

    // If the declaration has a concrete `TermData::Function` signature in `fcu.decls.sigs`,
    // extract its parameter and return types; otherwise infer at the callsite.
    let (param_tys, ret_ty) = fcu
        .decls
        .sigs
        .get(key.decl.0)
        .map(|sig| match fcu.pool.view(sig.sig) {
            TermData::Function { params, result } => {
                let ptys = params
                    .into_iter()
                    .map(|p| ResolvedLlvmType::from_term(fcu, p.ty))
                    .collect();
                (Some(ptys), Some(ResolvedLlvmType::from_term(fcu, result)))
            }
            _ => (None, None),
        })
        .unwrap_or((None, None));

    ResolvedCalleeSpec {
        symbol,
        abi: if is_c {
            CallConv::C
        } else {
            CallConv::FlurryFast
        },
        param_tys,
        ret_ty,
    }
}

// ── Unix `dlopen` / `dlsym` Direct LLVM-C Implementation ─────────────────────

#[cfg(unix)]
mod imp {
    use super::*;
    use std::ffi::{CStr, CString, c_char, c_double, c_int, c_uint, c_ulonglong, c_void};
    use std::process::Command;
    use std::ptr::{null, null_mut};
    use std::sync::{Mutex, OnceLock, RwLock};

    #[cfg(target_os = "macos")]
    const RTLD_NOW_LOCAL: c_int = 0x2 | 0x4;

    #[cfg(not(target_os = "macos"))]
    const RTLD_NOW_LOCAL: c_int = 0x2;

    #[cfg_attr(target_os = "linux", link(name = "dl"))]
    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;

        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;

        fn dlclose(handle: *mut c_void) -> c_int;
    }

    // ── Opaque LLVM-C Handle Types ───────────────────────────────────────────

    #[repr(C)]
    struct LLVMOpaqueContext {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueModule {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueBuilder {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueType {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueValue {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueBasicBlock {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueAttributeRef {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueMemoryBuffer {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueTargetMachine {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueTarget {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueTargetData {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaquePassBuilderOptions {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueError {
        _private: [u8; 0],
    }

    type LLVMBool = c_int;

    type LLVMAttributeIndex = c_uint;

    type LLVMContextRef = *mut LLVMOpaqueContext;

    type LLVMModuleRef = *mut LLVMOpaqueModule;

    type LLVMBuilderRef = *mut LLVMOpaqueBuilder;

    type LLVMTypeRef = *mut LLVMOpaqueType;

    type LLVMValueRef = *mut LLVMOpaqueValue;

    type LLVMBasicBlockRef = *mut LLVMOpaqueBasicBlock;

    type LLVMAttributeRef = *mut LLVMOpaqueAttributeRef;

    type LLVMMemoryBufferRef = *mut LLVMOpaqueMemoryBuffer;

    type LLVMTargetMachineRef = *mut LLVMOpaqueTargetMachine;

    type LLVMTargetRef = *mut LLVMOpaqueTarget;

    type LLVMTargetDataRef = *mut LLVMOpaqueTargetData;

    type LLVMPassBuilderOptionsRef = *mut LLVMOpaquePassBuilderOptions;

    type LLVMErrorRef = *mut LLVMOpaqueError;

    // ── Exact LLVM 21 C-API Constants ────────────────────────────────────────

    const LLVM_CODEGEN_LEVEL_NONE: c_int = 0;

    const LLVM_CODEGEN_LEVEL_LESS: c_int = 1;

    const LLVM_CODEGEN_LEVEL_DEFAULT: c_int = 2;

    const LLVM_CODEGEN_LEVEL_AGGRESSIVE: c_int = 3;

    const LLVM_RELOC_DEFAULT: c_int = 0;

    const LLVM_RELOC_PIC: c_int = 2;

    const LLVM_CODE_MODEL_DEFAULT: c_int = 0;

    const LLVM_OBJECT_FILE: c_int = 1;

    const LLVM_VERIFIER_RETURN_STATUS: c_int = 2;

    const LLVM_C_CALL_CONV: c_uint = 0;

    const LLVM_FAST_CALL_CONV: c_uint = 8;

    const LLVM_EXTERNAL_LINKAGE: c_int = 0;

    const LLVM_PRIVATE_LINKAGE: c_int = 9;

    const LLVM_ATTRIBUTE_FUNCTION_INDEX: LLVMAttributeIndex = u32::MAX;

    // LLVMTypeKind
    const LLVM_VOID_TYPE_KIND: c_int = 0;

    const LLVM_HALF_TYPE_KIND: c_int = 1;

    const LLVM_FLOAT_TYPE_KIND: c_int = 2;

    const LLVM_DOUBLE_TYPE_KIND: c_int = 3;

    const LLVM_INTEGER_TYPE_KIND: c_int = 8;

    const LLVM_STRUCT_TYPE_KIND: c_int = 10;

    const LLVM_POINTER_TYPE_KIND: c_int = 12;

    const LLVM_BFLOAT_TYPE_KIND: c_int = 18;

    // LLVMIntPredicate
    const LLVM_INT_EQ: c_int = 32;

    const LLVM_INT_NE: c_int = 33;

    const LLVM_INT_UGT: c_int = 34;

    const LLVM_INT_UGE: c_int = 35;

    const LLVM_INT_ULT: c_int = 36;

    const LLVM_INT_ULE: c_int = 37;

    const LLVM_INT_SGT: c_int = 38;

    const LLVM_INT_SGE: c_int = 39;

    const LLVM_INT_SLT: c_int = 40;

    const LLVM_INT_SLE: c_int = 41;

    // LLVMRealPredicate
    const LLVM_REAL_OEQ: c_int = 1;

    const LLVM_REAL_OGT: c_int = 2;

    const LLVM_REAL_OGE: c_int = 3;

    const LLVM_REAL_OLT: c_int = 4;

    const LLVM_REAL_OLE: c_int = 5;

    const LLVM_REAL_ONE: c_int = 6;

    // ── Resolved LLVM-C Symbol Table ─────────────────────────────────────────

    struct BuilderSymbols {
        // Context / Module / Builder
        context_create: unsafe extern "C" fn() -> LLVMContextRef,
        context_dispose: unsafe extern "C" fn(LLVMContextRef),
        is_multithreaded: unsafe extern "C" fn() -> LLVMBool,
        dispose_message: unsafe extern "C" fn(*mut c_char),

        module_create_with_name_in_context:
            unsafe extern "C" fn(*const c_char, LLVMContextRef) -> LLVMModuleRef,
        dispose_module: unsafe extern "C" fn(LLVMModuleRef),
        verify_module: unsafe extern "C" fn(LLVMModuleRef, c_int, *mut *mut c_char) -> LLVMBool,
        print_module_to_string: unsafe extern "C" fn(LLVMModuleRef) -> *mut c_char,
        set_target: unsafe extern "C" fn(LLVMModuleRef, *const c_char),
        set_data_layout: unsafe extern "C" fn(LLVMModuleRef, *const c_char),

        create_builder_in_context: unsafe extern "C" fn(LLVMContextRef) -> LLVMBuilderRef,
        dispose_builder: unsafe extern "C" fn(LLVMBuilderRef),
        position_builder_at_end: unsafe extern "C" fn(LLVMBuilderRef, LLVMBasicBlockRef),
        get_insert_block: unsafe extern "C" fn(LLVMBuilderRef) -> LLVMBasicBlockRef,
        get_basic_block_terminator: unsafe extern "C" fn(LLVMBasicBlockRef) -> LLVMValueRef,

        // Types
        void_type_in_context: unsafe extern "C" fn(LLVMContextRef) -> LLVMTypeRef,
        int_type_in_context: unsafe extern "C" fn(LLVMContextRef, c_uint) -> LLVMTypeRef,
        half_type_in_context: unsafe extern "C" fn(LLVMContextRef) -> LLVMTypeRef,
        bfloat_type_in_context: Option<unsafe extern "C" fn(LLVMContextRef) -> LLVMTypeRef>,
        float_type_in_context: unsafe extern "C" fn(LLVMContextRef) -> LLVMTypeRef,
        double_type_in_context: unsafe extern "C" fn(LLVMContextRef) -> LLVMTypeRef,
        pointer_type_in_context: unsafe extern "C" fn(LLVMContextRef, c_uint) -> LLVMTypeRef,
        struct_type_in_context:
            unsafe extern "C" fn(LLVMContextRef, *mut LLVMTypeRef, c_uint, LLVMBool) -> LLVMTypeRef,
        array_type2: Option<unsafe extern "C" fn(LLVMTypeRef, u64) -> LLVMTypeRef>,
        array_type: unsafe extern "C" fn(LLVMTypeRef, c_uint) -> LLVMTypeRef,
        function_type:
            unsafe extern "C" fn(LLVMTypeRef, *mut LLVMTypeRef, c_uint, LLVMBool) -> LLVMTypeRef,
        type_of: unsafe extern "C" fn(LLVMValueRef) -> LLVMTypeRef,
        get_type_kind: unsafe extern "C" fn(LLVMTypeRef) -> c_int,
        get_int_type_width: unsafe extern "C" fn(LLVMTypeRef) -> c_uint,

        // Functions, Params, Blocks, Attributes
        add_function:
            unsafe extern "C" fn(LLVMModuleRef, *const c_char, LLVMTypeRef) -> LLVMValueRef,
        get_named_function: unsafe extern "C" fn(LLVMModuleRef, *const c_char) -> LLVMValueRef,
        set_function_call_conv: unsafe extern "C" fn(LLVMValueRef, c_uint),
        set_instruction_call_conv: unsafe extern "C" fn(LLVMValueRef, c_uint),
        global_get_value_type: unsafe extern "C" fn(LLVMValueRef) -> LLVMTypeRef,
        get_param: unsafe extern "C" fn(LLVMValueRef, c_uint) -> LLVMValueRef,
        count_params: unsafe extern "C" fn(LLVMValueRef) -> c_uint,
        append_basic_block_in_context:
            unsafe extern "C" fn(LLVMContextRef, LLVMValueRef, *const c_char) -> LLVMBasicBlockRef,

        get_enum_attribute_kind_for_name: unsafe extern "C" fn(*const c_char, usize) -> c_uint,
        create_enum_attribute:
            unsafe extern "C" fn(LLVMContextRef, c_uint, u64) -> LLVMAttributeRef,
        add_attribute_at_index:
            unsafe extern "C" fn(LLVMValueRef, LLVMAttributeIndex, LLVMAttributeRef),

        // Constants & Globals
        const_int: unsafe extern "C" fn(LLVMTypeRef, c_ulonglong, LLVMBool) -> LLVMValueRef,
        const_real: unsafe extern "C" fn(LLVMTypeRef, c_double) -> LLVMValueRef,
        const_bit_cast: unsafe extern "C" fn(LLVMValueRef, LLVMTypeRef) -> LLVMValueRef,
        const_null: unsafe extern "C" fn(LLVMTypeRef) -> LLVMValueRef,
        get_undef: unsafe extern "C" fn(LLVMTypeRef) -> LLVMValueRef,
        const_string_in_context2: Option<
            unsafe extern "C" fn(LLVMContextRef, *const c_char, usize, LLVMBool) -> LLVMValueRef,
        >,
        const_string_in_context:
            unsafe extern "C" fn(LLVMContextRef, *const c_char, c_uint, LLVMBool) -> LLVMValueRef,
        add_global: unsafe extern "C" fn(LLVMModuleRef, LLVMTypeRef, *const c_char) -> LLVMValueRef,
        get_named_global: unsafe extern "C" fn(LLVMModuleRef, *const c_char) -> LLVMValueRef,
        set_initializer: unsafe extern "C" fn(LLVMValueRef, LLVMValueRef),
        set_global_constant: unsafe extern "C" fn(LLVMValueRef, LLVMBool),
        set_linkage: unsafe extern "C" fn(LLVMValueRef, c_int),
        set_unnamed_addr: unsafe extern "C" fn(LLVMValueRef, LLVMBool),

        // Memory & Aggregates
        build_alloca:
            unsafe extern "C" fn(LLVMBuilderRef, LLVMTypeRef, *const c_char) -> LLVMValueRef,
        build_load2: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMTypeRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_store:
            unsafe extern "C" fn(LLVMBuilderRef, LLVMValueRef, LLVMValueRef) -> LLVMValueRef,
        build_struct_gep2: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMTypeRef,
            LLVMValueRef,
            c_uint,
            *const c_char,
        ) -> LLVMValueRef,
        build_insert_value: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            c_uint,
            *const c_char,
        ) -> LLVMValueRef,
        build_extract_value: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            c_uint,
            *const c_char,
        ) -> LLVMValueRef,

        // Arithmetic, Logic, Comparisons, Bitwise
        build_neg:
            unsafe extern "C" fn(LLVMBuilderRef, LLVMValueRef, *const c_char) -> LLVMValueRef,
        build_add: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_sub: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_mul: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_sdiv: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_srem: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_fneg:
            unsafe extern "C" fn(LLVMBuilderRef, LLVMValueRef, *const c_char) -> LLVMValueRef,
        build_fadd: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_fsub: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_fmul: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_fdiv: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_frem: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_icmp: unsafe extern "C" fn(
            LLVMBuilderRef,
            c_int,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_fcmp: unsafe extern "C" fn(
            LLVMBuilderRef,
            c_int,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_not:
            unsafe extern "C" fn(LLVMBuilderRef, LLVMValueRef, *const c_char) -> LLVMValueRef,
        build_and: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_or: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_shl: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_lshr: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,

        // Casts
        build_trunc: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMTypeRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_zext: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMTypeRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_sext: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMTypeRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_fp_to_si: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMTypeRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_si_to_fp: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMTypeRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_fp_trunc: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMTypeRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_fp_ext: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMTypeRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_ptr_to_int: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMTypeRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_int_to_ptr: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMTypeRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_bit_cast: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMTypeRef,
            *const c_char,
        ) -> LLVMValueRef,

        // Control Flow, Calls & Intrinsics
        build_br: unsafe extern "C" fn(LLVMBuilderRef, LLVMBasicBlockRef) -> LLVMValueRef,
        build_cond_br: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMBasicBlockRef,
            LLVMBasicBlockRef,
        ) -> LLVMValueRef,
        build_phi: unsafe extern "C" fn(LLVMBuilderRef, LLVMTypeRef, *const c_char) -> LLVMValueRef,
        add_incoming:
            unsafe extern "C" fn(LLVMValueRef, *mut LLVMValueRef, *mut LLVMBasicBlockRef, c_uint),
        build_ret: unsafe extern "C" fn(LLVMBuilderRef, LLVMValueRef) -> LLVMValueRef,
        build_ret_void: unsafe extern "C" fn(LLVMBuilderRef) -> LLVMValueRef,
        build_unreachable: unsafe extern "C" fn(LLVMBuilderRef) -> LLVMValueRef,
        build_call2: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMTypeRef,
            LLVMValueRef,
            *mut LLVMValueRef,
            c_uint,
            *const c_char,
        ) -> LLVMValueRef,
        lookup_intrinsic_id: unsafe extern "C" fn(*const c_char, usize) -> c_uint,
        get_intrinsic_declaration:
            unsafe extern "C" fn(LLVMModuleRef, c_uint, *mut LLVMTypeRef, usize) -> LLVMValueRef,

        // Target Machine, Passes & Emission
        get_default_target_triple: unsafe extern "C" fn() -> *mut c_char,
        get_host_cpu_name: Option<unsafe extern "C" fn() -> *mut c_char>,
        get_host_cpu_features: Option<unsafe extern "C" fn() -> *mut c_char>,
        normalize_target_triple: unsafe extern "C" fn(*const c_char) -> *mut c_char,
        get_target_from_triple:
            unsafe extern "C" fn(*const c_char, *mut LLVMTargetRef, *mut *mut c_char) -> LLVMBool,
        create_target_machine: unsafe extern "C" fn(
            LLVMTargetRef,
            *const c_char,
            *const c_char,
            *const c_char,
            c_int,
            c_int,
            c_int,
        ) -> LLVMTargetMachineRef,
        dispose_target_machine: unsafe extern "C" fn(LLVMTargetMachineRef),
        set_target_machine_fast_isel: unsafe extern "C" fn(LLVMTargetMachineRef, LLVMBool),
        create_target_data_layout: unsafe extern "C" fn(LLVMTargetMachineRef) -> LLVMTargetDataRef,
        dispose_target_data: unsafe extern "C" fn(LLVMTargetDataRef),
        copy_string_rep_of_target_data: unsafe extern "C" fn(LLVMTargetDataRef) -> *mut c_char,
        pointer_size: unsafe extern "C" fn(LLVMTargetDataRef) -> c_uint,
        target_machine_emit_to_memory_buffer: unsafe extern "C" fn(
            LLVMTargetMachineRef,
            LLVMModuleRef,
            c_int,
            *mut *mut c_char,
            *mut LLVMMemoryBufferRef,
        ) -> LLVMBool,

        write_bitcode_to_memory_buffer: unsafe extern "C" fn(LLVMModuleRef) -> LLVMMemoryBufferRef,
        get_buffer_start: unsafe extern "C" fn(LLVMMemoryBufferRef) -> *const c_char,
        get_buffer_size: unsafe extern "C" fn(LLVMMemoryBufferRef) -> usize,
        dispose_memory_buffer: unsafe extern "C" fn(LLVMMemoryBufferRef),

        create_pass_builder_options: unsafe extern "C" fn() -> LLVMPassBuilderOptionsRef,
        pass_builder_options_set_verify_each:
            unsafe extern "C" fn(LLVMPassBuilderOptionsRef, LLVMBool),
        dispose_pass_builder_options: unsafe extern "C" fn(LLVMPassBuilderOptionsRef),
        run_passes: unsafe extern "C" fn(
            LLVMModuleRef,
            *const c_char,
            LLVMTargetMachineRef,
            LLVMPassBuilderOptionsRef,
        ) -> LLVMErrorRef,
        get_error_message: unsafe extern "C" fn(LLVMErrorRef) -> *mut c_char,
        dispose_error_message: unsafe extern "C" fn(*mut c_char),
    }

    /// Permanently loaded in-process `libLLVM` C-API engine for direct IRBuilder codegen.
    pub struct LlvmBuilderEngine {
        lib_path: PathBuf,
        major_version: u16,
        sym: BuilderSymbols,
        single_thread_lock: Option<Mutex<()>>,
        layout_cache: RwLock<HashMap<String, TargetLayout>>,
    }

    // SAFETY: All function pointers reside in a permanently loaded `libLLVM` shared
    // object initialized once before publication. Each CGU creates its own isolated
    // `LLVMContextRef`/`LLVMModuleRef`/`LLVMBuilderRef`/`LLVMTargetMachineRef`, and
    // `single_thread_lock` serializes calls if `LLVMIsMultithreaded() == 0`.
    unsafe impl Send for LlvmBuilderEngine {}

    unsafe impl Sync for LlvmBuilderEngine {}

    unsafe fn resolve_symbol<T>(handle: *mut c_void, name: &CStr) -> Option<T> {
        let ptr = unsafe { dlsym(handle, name.as_ptr()) };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: POSIX guarantees function pointers fit in `void*` for `dlsym`.
        Some(unsafe { std::mem::transmute_copy(&ptr) })
    }

    const KNOWN_TARGETS: &[&str] = &[
        "AArch64",
        "AMDGPU",
        "ARC",
        "ARM",
        "AVR",
        "BPF",
        "CSKY",
        "DirectX",
        "Hexagon",
        "Lanai",
        "LoongArch",
        "M68k",
        "Mips",
        "MSP430",
        "NVPTX",
        "PowerPC",
        "RISCV",
        "Sparc",
        "SPIRV",
        "SystemZ",
        "VE",
        "WebAssembly",
        "X86",
        "XCore",
        "Xtensa",
    ];

    fn initialize_all_targets(handle: *mut c_void) -> bool {
        let mut initialized_any = false;
        for target in KNOWN_TARGETS {
            for suffix in [
                "TargetInfo",
                "Target",
                "TargetMC",
                "AsmPrinter",
                "AsmParser",
            ] {
                let sym_name = format!("LLVMInitialize{target}{suffix}");
                let Ok(c_name) = CString::new(sym_name) else {
                    continue;
                };
                if let Some(init_fn) =
                    unsafe { resolve_symbol::<unsafe extern "C" fn()>(handle, &c_name) }
                {
                    unsafe { init_fn() };
                    if suffix == "TargetInfo" {
                        initialized_any = true;
                    }
                }
            }
        }
        initialized_any
    }

    fn infer_major_version(lib_path: &Path, explicit_major: Option<&str>) -> u16 {
        if let Some(m) = explicit_major
            && let Ok(v) = m.parse::<u16>()
        {
            return v;
        }
        if let Some(name) = lib_path.file_name().and_then(|n| n.to_str()) {
            for part in name.split(['-', '.']) {
                if let Ok(v) = part.parse::<u16>()
                    && (15..=99).contains(&v)
                {
                    return v;
                }
            }
        }
        21
    }

    fn load_library(
        canonical_lib_path: &Path,
        major_hint: Option<&str>,
    ) -> Option<&'static LlvmBuilderEngine> {
        static LOAD_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        static LIB_CACHE: OnceLock<RwLock<HashMap<PathBuf, Option<&'static LlvmBuilderEngine>>>> =
            OnceLock::new();

        let cache = LIB_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
        if let Ok(guard) = cache.read()
            && let Some(&entry) = guard.get(canonical_lib_path)
        {
            return entry;
        }

        let _load_guard = LOAD_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Ok(guard) = cache.read()
            && let Some(&entry) = guard.get(canonical_lib_path)
        {
            return entry;
        }

        let loaded = load_library_uncached(canonical_lib_path, major_hint);
        if let Ok(mut guard) = cache.write() {
            guard.insert(canonical_lib_path.to_path_buf(), loaded);
        }
        loaded
    }

    fn load_library_uncached(
        canonical_lib_path: &Path,
        major_hint: Option<&str>,
    ) -> Option<&'static LlvmBuilderEngine> {
        use std::os::unix::ffi::OsStrExt;
        let c_path = CString::new(canonical_lib_path.as_os_str().as_bytes()).ok()?;
        let handle = unsafe { dlopen(c_path.as_ptr(), RTLD_NOW_LOCAL) };
        if handle.is_null() {
            return None;
        }

        macro_rules! sym {
            ($name:literal) => {
                match unsafe { resolve_symbol(handle, $name) } {
                    Some(f) => f,
                    None => {
                        unsafe { dlclose(handle) };
                        return None;
                    }
                }
            };
        }

        let sym = BuilderSymbols {
            context_create: sym!(c"LLVMContextCreate"),
            context_dispose: sym!(c"LLVMContextDispose"),
            is_multithreaded: sym!(c"LLVMIsMultithreaded"),
            dispose_message: sym!(c"LLVMDisposeMessage"),

            module_create_with_name_in_context: sym!(c"LLVMModuleCreateWithNameInContext"),
            dispose_module: sym!(c"LLVMDisposeModule"),
            verify_module: sym!(c"LLVMVerifyModule"),
            print_module_to_string: sym!(c"LLVMPrintModuleToString"),
            set_target: sym!(c"LLVMSetTarget"),
            set_data_layout: sym!(c"LLVMSetDataLayout"),

            create_builder_in_context: sym!(c"LLVMCreateBuilderInContext"),
            dispose_builder: sym!(c"LLVMDisposeBuilder"),
            position_builder_at_end: sym!(c"LLVMPositionBuilderAtEnd"),
            get_insert_block: sym!(c"LLVMGetInsertBlock"),
            get_basic_block_terminator: sym!(c"LLVMGetBasicBlockTerminator"),

            void_type_in_context: sym!(c"LLVMVoidTypeInContext"),
            int_type_in_context: sym!(c"LLVMIntTypeInContext"),
            half_type_in_context: sym!(c"LLVMHalfTypeInContext"),
            bfloat_type_in_context: unsafe { resolve_symbol(handle, c"LLVMBFloatTypeInContext") },
            float_type_in_context: sym!(c"LLVMFloatTypeInContext"),
            double_type_in_context: sym!(c"LLVMDoubleTypeInContext"),
            pointer_type_in_context: sym!(c"LLVMPointerTypeInContext"),
            struct_type_in_context: sym!(c"LLVMStructTypeInContext"),
            array_type2: unsafe { resolve_symbol(handle, c"LLVMArrayType2") },
            array_type: sym!(c"LLVMArrayType"),
            function_type: sym!(c"LLVMFunctionType"),
            type_of: sym!(c"LLVMTypeOf"),
            get_type_kind: sym!(c"LLVMGetTypeKind"),
            get_int_type_width: sym!(c"LLVMGetIntTypeWidth"),

            add_function: sym!(c"LLVMAddFunction"),
            get_named_function: sym!(c"LLVMGetNamedFunction"),
            set_function_call_conv: sym!(c"LLVMSetFunctionCallConv"),
            set_instruction_call_conv: sym!(c"LLVMSetInstructionCallConv"),
            global_get_value_type: sym!(c"LLVMGlobalGetValueType"),
            get_param: sym!(c"LLVMGetParam"),
            count_params: sym!(c"LLVMCountParams"),
            append_basic_block_in_context: sym!(c"LLVMAppendBasicBlockInContext"),

            get_enum_attribute_kind_for_name: sym!(c"LLVMGetEnumAttributeKindForName"),
            create_enum_attribute: sym!(c"LLVMCreateEnumAttribute"),
            add_attribute_at_index: sym!(c"LLVMAddAttributeAtIndex"),

            const_int: sym!(c"LLVMConstInt"),
            const_real: sym!(c"LLVMConstReal"),
            const_bit_cast: sym!(c"LLVMConstBitCast"),
            const_null: sym!(c"LLVMConstNull"),
            get_undef: sym!(c"LLVMGetUndef"),
            const_string_in_context2: unsafe {
                resolve_symbol(handle, c"LLVMConstStringInContext2")
            },
            const_string_in_context: sym!(c"LLVMConstStringInContext"),
            add_global: sym!(c"LLVMAddGlobal"),
            get_named_global: sym!(c"LLVMGetNamedGlobal"),
            set_initializer: sym!(c"LLVMSetInitializer"),
            set_global_constant: sym!(c"LLVMSetGlobalConstant"),
            set_linkage: sym!(c"LLVMSetLinkage"),
            set_unnamed_addr: sym!(c"LLVMSetUnnamedAddr"),

            build_alloca: sym!(c"LLVMBuildAlloca"),
            build_load2: sym!(c"LLVMBuildLoad2"),
            build_store: sym!(c"LLVMBuildStore"),
            build_struct_gep2: sym!(c"LLVMBuildStructGEP2"),
            build_insert_value: sym!(c"LLVMBuildInsertValue"),
            build_extract_value: sym!(c"LLVMBuildExtractValue"),

            build_neg: sym!(c"LLVMBuildNeg"),
            build_add: sym!(c"LLVMBuildAdd"),
            build_sub: sym!(c"LLVMBuildSub"),
            build_mul: sym!(c"LLVMBuildMul"),
            build_sdiv: sym!(c"LLVMBuildSDiv"),
            build_srem: sym!(c"LLVMBuildSRem"),
            build_fneg: sym!(c"LLVMBuildFNeg"),
            build_fadd: sym!(c"LLVMBuildFAdd"),
            build_fsub: sym!(c"LLVMBuildFSub"),
            build_fmul: sym!(c"LLVMBuildFMul"),
            build_fdiv: sym!(c"LLVMBuildFDiv"),
            build_frem: sym!(c"LLVMBuildFRem"),
            build_icmp: sym!(c"LLVMBuildICmp"),
            build_fcmp: sym!(c"LLVMBuildFCmp"),
            build_not: sym!(c"LLVMBuildNot"),
            build_and: sym!(c"LLVMBuildAnd"),
            build_or: sym!(c"LLVMBuildOr"),
            build_shl: sym!(c"LLVMBuildShl"),
            build_lshr: sym!(c"LLVMBuildLShr"),

            build_trunc: sym!(c"LLVMBuildTrunc"),
            build_zext: sym!(c"LLVMBuildZExt"),
            build_sext: sym!(c"LLVMBuildSExt"),
            build_fp_to_si: sym!(c"LLVMBuildFPToSI"),
            build_si_to_fp: sym!(c"LLVMBuildSIToFP"),
            build_fp_trunc: sym!(c"LLVMBuildFPTrunc"),
            build_fp_ext: sym!(c"LLVMBuildFPExt"),
            build_ptr_to_int: sym!(c"LLVMBuildPtrToInt"),
            build_int_to_ptr: sym!(c"LLVMBuildIntToPtr"),
            build_bit_cast: sym!(c"LLVMBuildBitCast"),

            build_br: sym!(c"LLVMBuildBr"),
            build_cond_br: sym!(c"LLVMBuildCondBr"),
            build_phi: sym!(c"LLVMBuildPhi"),
            add_incoming: sym!(c"LLVMAddIncoming"),
            build_ret: sym!(c"LLVMBuildRet"),
            build_ret_void: sym!(c"LLVMBuildRetVoid"),
            build_unreachable: sym!(c"LLVMBuildUnreachable"),
            build_call2: sym!(c"LLVMBuildCall2"),
            lookup_intrinsic_id: sym!(c"LLVMLookupIntrinsicID"),
            get_intrinsic_declaration: sym!(c"LLVMGetIntrinsicDeclaration"),

            get_default_target_triple: sym!(c"LLVMGetDefaultTargetTriple"),
            get_host_cpu_name: unsafe { resolve_symbol(handle, c"LLVMGetHostCPUName") },
            get_host_cpu_features: unsafe { resolve_symbol(handle, c"LLVMGetHostCPUFeatures") },
            normalize_target_triple: sym!(c"LLVMNormalizeTargetTriple"),
            get_target_from_triple: sym!(c"LLVMGetTargetFromTriple"),
            create_target_machine: sym!(c"LLVMCreateTargetMachine"),
            dispose_target_machine: sym!(c"LLVMDisposeTargetMachine"),
            set_target_machine_fast_isel: sym!(c"LLVMSetTargetMachineFastISel"),
            create_target_data_layout: sym!(c"LLVMCreateTargetDataLayout"),
            dispose_target_data: sym!(c"LLVMDisposeTargetData"),
            copy_string_rep_of_target_data: sym!(c"LLVMCopyStringRepOfTargetData"),
            pointer_size: sym!(c"LLVMPointerSize"),
            target_machine_emit_to_memory_buffer: sym!(c"LLVMTargetMachineEmitToMemoryBuffer"),

            write_bitcode_to_memory_buffer: sym!(c"LLVMWriteBitcodeToMemoryBuffer"),
            get_buffer_start: sym!(c"LLVMGetBufferStart"),
            get_buffer_size: sym!(c"LLVMGetBufferSize"),
            dispose_memory_buffer: sym!(c"LLVMDisposeMemoryBuffer"),

            create_pass_builder_options: sym!(c"LLVMCreatePassBuilderOptions"),
            pass_builder_options_set_verify_each: sym!(c"LLVMPassBuilderOptionsSetVerifyEach"),
            dispose_pass_builder_options: sym!(c"LLVMDisposePassBuilderOptions"),
            run_passes: sym!(c"LLVMRunPasses"),
            get_error_message: sym!(c"LLVMGetErrorMessage"),
            dispose_error_message: sym!(c"LLVMDisposeErrorMessage"),
        };

        if !initialize_all_targets(handle) {
            return None;
        }

        // Disable FastISel at -O0 globally (matching `llvm_capi.rs` and `llc -fast-isel=0`).
        if let Some(parse_cli_opts) = unsafe {
            resolve_symbol::<unsafe extern "C" fn(c_int, *const *const c_char, *const c_char)>(
                handle,
                c"LLVMParseCommandLineOptions",
            )
        } {
            let argv = [c"luna".as_ptr(), c"-fast-isel=0".as_ptr()];
            unsafe { parse_cli_opts(argv.len() as c_int, argv.as_ptr(), null()) };
        }

        let multithreaded = unsafe { (sym.is_multithreaded)() } != 0;
        let major_version = infer_major_version(canonical_lib_path, major_hint);
        let engine = Box::leak(Box::new(LlvmBuilderEngine {
            lib_path: canonical_lib_path.to_path_buf(),
            major_version,
            sym,
            single_thread_lock: if multithreaded {
                None
            } else {
                Some(Mutex::new(()))
            },
            layout_cache: RwLock::new(HashMap::new()),
        }));
        Some(engine)
    }

    fn find_libllvm_candidates(libdir: &Path, major_version: Option<&str>) -> Vec<PathBuf> {
        let mut candidates = Vec::new();
        #[cfg(target_os = "macos")]
        {
            if let Some(major) = major_version {
                candidates.push(libdir.join(format!("libLLVM-{major}.dylib")));
                candidates.push(libdir.join(format!("libLLVM.{major}.dylib")));
            }
            candidates.push(libdir.join("libLLVM.dylib"));
            if let Ok(entries) = std::fs::read_dir(libdir) {
                let mut extra: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .map(|name| {
                                name.ends_with(".dylib")
                                    && (name.starts_with("libLLVM-")
                                        || name.starts_with("libLLVM."))
                            })
                            .unwrap_or(false)
                    })
                    .collect();
                extra.sort();
                candidates.extend(extra);
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            if let Some(major) = major_version {
                candidates.push(libdir.join(format!("libLLVM-{major}.so")));
                candidates.push(libdir.join(format!("libLLVM.so.{major}")));
                if let Ok(entries) = std::fs::read_dir(libdir) {
                    let prefix_dot = format!("libLLVM.so.{major}.");
                    let prefix_dash = format!("libLLVM-{major}.");
                    let mut matched: Vec<PathBuf> = entries
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            p.file_name()
                                .and_then(|n| n.to_str())
                                .map(|name| {
                                    name.starts_with(&prefix_dot)
                                        || (name.starts_with(&prefix_dash) && name.ends_with(".so"))
                                })
                                .unwrap_or(false)
                        })
                        .collect();
                    matched.sort();
                    candidates.extend(matched);
                }
            }
            candidates.push(libdir.join("libLLVM.so"));
            if let Ok(entries) = std::fs::read_dir(libdir) {
                let mut extra: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .map(|name| {
                                (name.starts_with("libLLVM-") && name.ends_with(".so"))
                                    || name.starts_with("libLLVM.so.")
                            })
                            .unwrap_or(false)
                    })
                    .collect();
                extra.sort();
                candidates.extend(extra);
            }
        }
        candidates
    }

    fn query_llvm_config_libdir_and_major(llvm_config: &Path) -> Option<(PathBuf, Option<String>)> {
        let out = Command::new(llvm_config)
            .args(["--libdir", "--version"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = std::str::from_utf8(&out.stdout).ok()?;
        let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
        let raw_lib = lines.next()?;
        let raw_ver = lines.next();
        let canonical_lib = std::fs::canonicalize(raw_lib).ok()?;
        if !canonical_lib.is_dir() {
            return None;
        }
        let major = raw_ver.and_then(|v| {
            let first = v.split('.').next()?;
            (!first.is_empty() && first.bytes().all(|b| b.is_ascii_digit()))
                .then(|| first.to_owned())
        });
        Some((canonical_lib, major))
    }

    impl LlvmBuilderEngine {
        /// Load `libLLVM` from an explicit library directory.
        pub fn load_from_libdir(
            libdir: &Path,
            major_version: Option<&str>,
        ) -> Option<&'static Self> {
            let canonical_libdir = std::fs::canonicalize(libdir).ok()?;
            if !canonical_libdir.is_dir() {
                return None;
            }
            let mut seen = Vec::new();
            for candidate in find_libllvm_candidates(&canonical_libdir, major_version) {
                let Ok(canonical_lib) = std::fs::canonicalize(&candidate) else {
                    continue;
                };
                if !canonical_lib.is_file() || seen.contains(&canonical_lib) {
                    continue;
                }
                seen.push(canonical_lib.clone());
                if let Some(engine) = load_library(&canonical_lib, major_version) {
                    return Some(engine);
                }
            }
            None
        }

        /// Discover and load `libLLVM` matching `toolchain.llvm_config` (falling back to
        /// common system LLVM 21/20/19 library paths if `llvm-config` is unavailable).
        pub fn load_for_toolchain(toolchain: &Toolchain) -> Result<&'static Self, String> {
            if let Some((libdir, major)) =
                query_llvm_config_libdir_and_major(&toolchain.llvm_config)
                && let Some(engine) = Self::load_from_libdir(&libdir, major.as_deref())
            {
                return Ok(engine);
            }
            // Fallback probe for standard Linux/macOS LLVM installations.
            for (dir, major) in [
                ("/usr/lib/llvm21/lib", Some("21")),
                ("/usr/lib/llvm-21/lib", Some("21")),
                ("/usr/lib/llvm20/lib", Some("20")),
                ("/usr/lib/llvm-20/lib", Some("20")),
                ("/usr/lib/llvm19/lib", Some("19")),
                ("/usr/lib/llvm-19/lib", Some("19")),
                ("/usr/lib", None),
                ("/usr/lib64", None),
                ("/opt/homebrew/opt/llvm/lib", None),
            ] {
                if let Some(engine) = Self::load_from_libdir(Path::new(dir), major) {
                    return Ok(engine);
                }
            }
            Err(format!(
                "failed to load libLLVM for direct LLVM-C IRBuilder (llvm_config={})",
                toolchain.llvm_config.display()
            ))
        }

        /// Discover and load `libLLVM` using [`Toolchain::default()`].
        pub fn discover_default() -> Result<&'static Self, String> {
            Self::load_for_toolchain(&Toolchain::default())
        }

        pub fn library_path(&self) -> &Path {
            &self.lib_path
        }

        pub fn llvm_major_version(&self) -> u16 {
            self.major_version
        }

        pub fn is_multithreaded(&self) -> bool {
            self.single_thread_lock.is_none()
        }

        fn take_message(&self, ptr: *mut c_char) -> String {
            if ptr.is_null() {
                return String::new();
            }
            let text = unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned();
            unsafe { (self.sym.dispose_message)(ptr) };
            text
        }

        fn take_error(&self, err: LLVMErrorRef) -> String {
            if err.is_null() {
                return String::new();
            }
            let msg_ptr = unsafe { (self.sym.get_error_message)(err) };
            if msg_ptr.is_null() {
                return "unknown LLVM error".into();
            }
            let text = unsafe { CStr::from_ptr(msg_ptr) }
                .to_string_lossy()
                .into_owned();
            unsafe { (self.sym.dispose_error_message)(msg_ptr) };
            text
        }

        pub fn default_target_triple(&self) -> Result<String, String> {
            let _lock = self
                .single_thread_lock
                .as_ref()
                .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
            let ptr = unsafe { (self.sym.get_default_target_triple)() };
            if ptr.is_null() {
                return Err("LLVMGetDefaultTargetTriple returned null".into());
            }
            let triple = self.take_message(ptr).trim().to_owned();
            if triple.is_empty() {
                return Err("LLVM default target triple is empty".into());
            }
            Ok(triple)
        }

        pub fn host_cpu_name(&self) -> Option<String> {
            let func = self.sym.get_host_cpu_name?;
            let _lock = self
                .single_thread_lock
                .as_ref()
                .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
            let ptr = unsafe { func() };
            if ptr.is_null() {
                return None;
            }
            let cpu = self.take_message(ptr).trim().to_owned();
            (!cpu.is_empty() && cpu != "generic").then_some(cpu)
        }

        pub fn host_cpu_features(&self) -> Option<String> {
            let func = self.sym.get_host_cpu_features?;
            let _lock = self
                .single_thread_lock
                .as_ref()
                .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
            let ptr = unsafe { func() };
            if ptr.is_null() {
                return None;
            }
            let features = self.take_message(ptr).trim().to_owned();
            (!features.is_empty()).then_some(features)
        }

        fn create_target_machine_raw(
            &self,
            triple: &str,
            cpu: Option<&str>,
            attrs: Option<&str>,
            opt_level: c_int,
            reloc: c_int,
        ) -> Result<LLVMTargetMachineRef, String> {
            let c_triple =
                CString::new(triple).map_err(|_| "LLVM target triple contains NUL byte")?;
            let c_cpu =
                CString::new(cpu.unwrap_or("")).map_err(|_| "LLVM target CPU contains NUL byte")?;
            let c_attrs = CString::new(attrs.unwrap_or(""))
                .map_err(|_| "LLVM target attrs contain NUL byte")?;

            let mut target: LLVMTargetRef = null_mut();
            let mut err_msg: *mut c_char = null_mut();
            let failed = unsafe {
                (self.sym.get_target_from_triple)(c_triple.as_ptr(), &mut target, &mut err_msg)
            };
            if failed != 0 || target.is_null() {
                let msg = self.take_message(err_msg);
                return Err(format!("LLVM target lookup failed for {triple:?}: {msg}"));
            }
            if !err_msg.is_null() {
                unsafe { (self.sym.dispose_message)(err_msg) };
            }

            let tm = unsafe {
                (self.sym.create_target_machine)(
                    target,
                    c_triple.as_ptr(),
                    c_cpu.as_ptr(),
                    c_attrs.as_ptr(),
                    opt_level,
                    reloc,
                    LLVM_CODE_MODEL_DEFAULT,
                )
            };
            if tm.is_null() {
                return Err(format!(
                    "LLVMCreateTargetMachine failed for triple {triple:?}"
                ));
            }
            Ok(tm)
        }

        pub fn probe_layout(&self, triple: &str) -> Result<TargetLayout, String> {
            if let Ok(guard) = self.layout_cache.read()
                && let Some(cached) = guard.get(triple)
            {
                return Ok(cached.clone());
            }

            let _lock = self
                .single_thread_lock
                .as_ref()
                .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));

            let c_triple =
                CString::new(triple).map_err(|_| "LLVM target triple contains NUL byte")?;
            let norm_ptr = unsafe { (self.sym.normalize_target_triple)(c_triple.as_ptr()) };
            let normalized = if norm_ptr.is_null() {
                triple.to_owned()
            } else {
                self.take_message(norm_ptr)
            };
            if normalized.is_empty() {
                return Err("LLVM target triple missing".into());
            }

            let tm = self.create_target_machine_raw(
                &normalized,
                None,
                None,
                LLVM_CODEGEN_LEVEL_NONE,
                LLVM_RELOC_DEFAULT,
            )?;
            let td = unsafe { (self.sym.create_target_data_layout)(tm) };
            if td.is_null() {
                unsafe { (self.sym.dispose_target_machine)(tm) };
                return Err("LLVMCreateTargetDataLayout returned null".into());
            }

            let pointer_bytes = unsafe { (self.sym.pointer_size)(td) };
            let pointer_bits = pointer_bytes.saturating_mul(8);
            let dl_ptr = unsafe { (self.sym.copy_string_rep_of_target_data)(td) };
            let data_layout = self.take_message(dl_ptr);
            unsafe {
                (self.sym.dispose_target_data)(td);
                (self.sym.dispose_target_machine)(tm);
            }

            if pointer_bits == 0 || pointer_bits % 8 != 0 {
                return Err("LLVM did not resolve target pointer width".into());
            }
            if data_layout.is_empty() {
                return Err("LLVM target data layout missing".into());
            }

            let layout = TargetLayout {
                triple: normalized,
                data_layout,
                pointer_bits,
            };
            if let Ok(mut guard) = self.layout_cache.write() {
                guard.insert(triple.to_owned(), layout.clone());
            }
            Ok(layout)
        }
    }

    // ── Per-CGU Direct LLVM-C Builder Sink ───────────────────────────────────

    #[derive(Clone)]
    struct ConcreteFnInfo {
        value: LLVMValueRef,
        fn_ty: LLVMTypeRef,
        ret_is_void: bool,
        call_conv: c_uint,
    }

    #[derive(Clone)]
    enum FnEntry {
        Concrete(ConcreteFnInfo),
        /// Deferred placeholder emitted by `IirToLlvmEmitter` for `"callee_<N>"`, resolved
        /// per-caller via `CguSymbolResolver` at each `build_call` site.
        PlaceholderCallee {
            callee_idx: u32,
            fallback_ret_ty: LlvmTypeId,
        },
    }

    struct ActiveModule {
        // Drop order is load-bearing: `builder` -> `module` -> `target_machine` -> `context`!
        builder: LLVMBuilderRef,
        module: LLVMModuleRef,
        target_machine: LLVMTargetMachineRef,
        context: LLVMContextRef,
        engine: &'static LlvmBuilderEngine,
    }

    impl Drop for ActiveModule {
        fn drop(&mut self) {
            unsafe {
                if !self.builder.is_null() {
                    (self.engine.sym.dispose_builder)(self.builder);
                }
                if !self.module.is_null() {
                    (self.engine.sym.dispose_module)(self.module);
                }
                if !self.target_machine.is_null() {
                    (self.engine.sym.dispose_target_machine)(self.target_machine);
                }
                if !self.context.is_null() {
                    (self.engine.sym.context_dispose)(self.context);
                }
            }
        }
    }

    /// Direct in-process LLVM-C implementation of [`fcu_iir::LlvmBuilderSink`].
    ///
    /// Owns an isolated per-CGU `LLVMContextRef`, `LLVMModuleRef`, `LLVMBuilderRef`,
    /// and `LLVMTargetMachineRef`, eliminating all textual `.ll` IR formatting and
    /// `LLVMParseIRInContext` re-parsing.
    pub struct LlvmCapiBuilderSink {
        engine: &'static LlvmBuilderEngine,
        options: LlvmBuilderOptions,
        resolver: Option<CguSymbolResolver>,
        active: Option<ActiveModule>,
        error: Option<String>,

        // Dense ID tables mapped from `fcu_iir`'s opaque handle IDs
        type_descs: Vec<LlvmTypeDesc>,
        type_cache: HashMap<LlvmTypeDesc, LlvmTypeId>,
        /// Raw LLVM type (`Void` -> `void`).
        llvm_types: Vec<LLVMTypeRef>,
        /// Value-position LLVM type (`Void` -> `{}` empty struct so allocas/fields stay legal).
        llvm_value_types: Vec<LLVMTypeRef>,
        empty_struct_ty: LLVMTypeRef,

        functions: Vec<FnEntry>,
        resolved_fn_cache: HashMap<String, ConcreteFnInfo>,
        blocks: Vec<LLVMBasicBlockRef>,
        values: Vec<LLVMValueRef>,

        /// Tracks the active function being constructed so `PlaceholderCallee` resolves cleanly.
        current_fn_symbol: Option<String>,
        current_fn_ret_ty: Option<LLVMTypeRef>,
        current_fn_ret_is_void: bool,

        /// Byte length of every constant string global created via `const_string_global`,
        /// enabling automatic `{ ptr, i64 }` packing when stored/returned into a Flurry `str`.
        string_global_lens: HashMap<LLVMValueRef, u64>,
        /// Track element type for allocas so `build_store` can coerce string globals cleanly.
        alloca_elem_types: HashMap<LLVMValueRef, LLVMTypeRef>,
    }

    impl LlvmCapiBuilderSink {
        /// Create a standalone direct LLVM-C builder sink.
        pub fn new(engine: &'static LlvmBuilderEngine, options: LlvmBuilderOptions) -> Self {
            Self {
                engine,
                options,
                resolver: None,
                active: None,
                error: None,
                type_descs: Vec::new(),
                type_cache: HashMap::new(),
                llvm_types: Vec::new(),
                llvm_value_types: Vec::new(),
                empty_struct_ty: null_mut(),
                functions: Vec::new(),
                resolved_fn_cache: HashMap::new(),
                blocks: Vec::new(),
                values: Vec::new(),
                current_fn_symbol: None,
                current_fn_ret_ty: None,
                current_fn_ret_is_void: false,
                string_global_lens: HashMap::new(),
                alloca_elem_types: HashMap::new(),
            }
        }

        /// Create a CGU-aware direct LLVM-C builder sink that resolves cross-CGU and
        /// intra-CGU `IirUnit::callees` to exact mangled symbols, calling conventions,
        /// and typed LLVM function declarations.
        pub fn for_cgu(
            engine: &'static LlvmBuilderEngine,
            options: LlvmBuilderOptions,
            fcu: &Fcu,
            cgu: &CguDescriptor,
            all_units: &[IirUnit],
        ) -> Self {
            let mut sink = Self::new(engine, options);
            sink.resolver = Some(CguSymbolResolver::build(fcu, cgu, all_units));
            sink
        }

        /// Attach LLVM `dereferenceable(bytes)` attribute to a pointer parameter.
        pub fn add_param_dereferenceable(&mut self, func: LlvmFnId, param_index: u32, bytes: u64) {
            if bytes == 0 || self.error.is_some() {
                return;
            }
            let Some(fn_val) = self.concrete_fn_value(func) else {
                return;
            };
            let Some(active) = &self.active else { return };
            let sym = &self.engine.sym;
            unsafe {
                if param_index >= (sym.count_params)(fn_val) {
                    return;
                }
                let param = (sym.get_param)(fn_val, param_index);
                if (sym.get_type_kind)((sym.type_of)(param)) != LLVM_POINTER_TYPE_KIND {
                    return;
                }
                let kind = (sym.get_enum_attribute_kind_for_name)(
                    c"dereferenceable".as_ptr(),
                    "dereferenceable".len(),
                );
                if kind != 0 {
                    let attr = (sym.create_enum_attribute)(active.context, kind, bytes);
                    (sym.add_attribute_at_index)(fn_val, param_index + 1, attr);
                }
            }
        }

        /// Render the in-memory `LLVMModuleRef` to text strictly for diagnostic / unit-test
        /// inspection (never used in the codegen or optimization pipeline).
        pub fn print_module_ir_for_inspection(&self) -> Result<String, String> {
            if let Some(ref err) = self.error {
                return Err(err.clone());
            }
            let active = self
                .active
                .as_ref()
                .ok_or_else(|| "LLVM module has not been initialized".to_string())?;
            let raw = unsafe { (self.engine.sym.print_module_to_string)(active.module) };
            if raw.is_null() {
                return Err("LLVMPrintModuleToString returned null".into());
            }
            Ok(self.engine.take_message(raw))
        }

        fn record_error(&mut self, msg: impl Into<String>) {
            if self.error.is_none() {
                self.error = Some(msg.into());
            }
        }

        fn to_cstring(s: &str) -> CString {
            CString::new(s).unwrap_or_else(|_| {
                let cleaned: Vec<u8> = s.bytes().map(|b| if b == 0 { b'_' } else { b }).collect();
                CString::new(cleaned).expect("cleaned CString")
            })
        }

        fn call_conv_code(abi: CallConv) -> c_uint {
            match abi {
                CallConv::C => LLVM_C_CALL_CONV,
                CallConv::FlurryFast => LLVM_FAST_CALL_CONV,
            }
        }

        fn push_val(&mut self, val: LLVMValueRef) -> LlvmValId {
            let id = LlvmValId(self.values.len() as u32);
            self.values.push(val);
            id
        }

        fn get_val(&self, id: LlvmValId) -> LLVMValueRef {
            self.values
                .get(id.0 as usize)
                .copied()
                .unwrap_or(null_mut())
        }

        fn get_block(&self, id: LlvmBlockId) -> LLVMBasicBlockRef {
            self.blocks
                .get(id.0 as usize)
                .copied()
                .unwrap_or(null_mut())
        }

        fn get_raw_type(&self, id: LlvmTypeId) -> LLVMTypeRef {
            self.llvm_types
                .get(id.0 as usize)
                .copied()
                .unwrap_or(self.empty_struct_ty)
        }

        fn get_value_type(&self, id: LlvmTypeId) -> LLVMTypeRef {
            self.llvm_value_types
                .get(id.0 as usize)
                .copied()
                .unwrap_or(self.empty_struct_ty)
        }

        fn is_void_type(&self, id: LlvmTypeId) -> bool {
            matches!(self.type_descs.get(id.0 as usize), Some(LlvmTypeDesc::Void))
        }

        fn concrete_fn_value(&self, func: LlvmFnId) -> Option<LLVMValueRef> {
            match self.functions.get(func.0 as usize)? {
                FnEntry::Concrete(info) => Some(info.value),
                FnEntry::PlaceholderCallee { .. } => None,
            }
        }

        fn intern_resolved_type(&mut self, ty: &ResolvedLlvmType) -> LlvmTypeId {
            let desc = match ty {
                ResolvedLlvmType::Void => LlvmTypeDesc::Void,
                ResolvedLlvmType::Int(bits) => LlvmTypeDesc::Int(*bits),
                ResolvedLlvmType::Float16 => LlvmTypeDesc::Float16,
                ResolvedLlvmType::BFloat16 => LlvmTypeDesc::BFloat16,
                ResolvedLlvmType::Float32 => LlvmTypeDesc::Float32,
                ResolvedLlvmType::Float64 => LlvmTypeDesc::Float64,
                ResolvedLlvmType::Ptr => LlvmTypeDesc::Ptr,
                ResolvedLlvmType::FnPtr => LlvmTypeDesc::FnPtr,
                ResolvedLlvmType::Struct { fields, packed } => {
                    let fids = fields
                        .iter()
                        .map(|f| self.intern_resolved_type(f))
                        .collect();
                    LlvmTypeDesc::Struct {
                        fields: fids,
                        packed: *packed,
                    }
                }
                ResolvedLlvmType::Array { elem, len } => {
                    let eid = self.intern_resolved_type(elem);
                    LlvmTypeDesc::Array {
                        elem: eid,
                        len: *len,
                    }
                }
            };
            self.define_type(desc)
        }

        fn get_or_declare_concrete_fn(
            &mut self,
            symbol: &str,
            abi: CallConv,
            param_llvm_tys: &[LLVMTypeRef],
            ret_llvm_ty: LLVMTypeRef,
            ret_is_void: bool,
        ) -> Option<ConcreteFnInfo> {
            if let Some(existing) = self.resolved_fn_cache.get(symbol) {
                return Some(existing.clone());
            }
            let active = self.active.as_ref()?;
            let sym = &self.engine.sym;
            let c_sym = Self::to_cstring(symbol);
            let mut params = param_llvm_tys.to_vec();
            let fn_ty = unsafe {
                (sym.function_type)(
                    ret_llvm_ty,
                    if params.is_empty() {
                        null_mut()
                    } else {
                        params.as_mut_ptr()
                    },
                    params.len() as c_uint,
                    0,
                )
            };
            let existing = unsafe { (sym.get_named_function)(active.module, c_sym.as_ptr()) };
            let fn_val = if !existing.is_null() {
                existing
            } else {
                unsafe { (sym.add_function)(active.module, c_sym.as_ptr(), fn_ty) }
            };
            let cc = Self::call_conv_code(abi);
            unsafe {
                (sym.set_function_call_conv)(fn_val, cc);
                (sym.set_linkage)(fn_val, LLVM_EXTERNAL_LINKAGE);
            }
            let actual_fn_ty = unsafe { (sym.global_get_value_type)(fn_val) };
            let info = ConcreteFnInfo {
                value: fn_val,
                fn_ty: if actual_fn_ty.is_null() {
                    fn_ty
                } else {
                    actual_fn_ty
                },
                ret_is_void,
                call_conv: cc,
            };
            self.resolved_fn_cache
                .insert(symbol.to_string(), info.clone());
            Some(info)
        }

        fn parse_callee_placeholder(symbol: &str) -> Option<u32> {
            symbol.strip_prefix("callee_")?.parse::<u32>().ok()
        }

        fn coerce_value_to_type(
            &self,
            val: LLVMValueRef,
            expected_ty: LLVMTypeRef,
        ) -> LLVMValueRef {
            let Some(active) = &self.active else {
                return val;
            };
            if val.is_null() || expected_ty.is_null() {
                return val;
            }
            let sym = &self.engine.sym;
            let actual_ty = unsafe { (sym.type_of)(val) };
            if actual_ty == expected_ty {
                return val;
            }
            // Coerce constant string global `ptr` -> Flurry `str` (`{ ptr, i64 }`).
            if let Some(&byte_len) = self.string_global_lens.get(&val)
                && unsafe { (sym.get_type_kind)(actual_ty) } == LLVM_POINTER_TYPE_KIND
                && unsafe { (sym.get_type_kind)(expected_ty) } == LLVM_STRUCT_TYPE_KIND
            {
                let ptr_bits = self.options.target.pointer_bits.max(32);
                let len_ty = unsafe { (sym.int_type_in_context)(active.context, ptr_bits) };
                let len_val = unsafe { (sym.const_int)(len_ty, byte_len, 0) };
                let undef = unsafe { (sym.get_undef)(expected_ty) };
                let s1 = unsafe {
                    (sym.build_insert_value)(active.builder, undef, val, 0, c"str_ptr".as_ptr())
                };
                return unsafe {
                    (sym.build_insert_value)(active.builder, s1, len_val, 1, c"str_len".as_ptr())
                };
            }
            val
        }

        fn verify_active_module(&self, stage: &str) -> Result<(), String> {
            let active = self
                .active
                .as_ref()
                .ok_or_else(|| "LLVM module not initialized".to_string())?;
            let mut verify_msg: *mut c_char = null_mut();
            let failed = unsafe {
                (self.engine.sym.verify_module)(
                    active.module,
                    LLVM_VERIFIER_RETURN_STATUS,
                    &mut verify_msg,
                )
            };
            if failed != 0 {
                let msg = self.engine.take_message(verify_msg);
                return Err(format!("LLVM module verification failed ({stage}): {msg}"));
            }
            if !verify_msg.is_null() {
                unsafe { (self.engine.sym.dispose_message)(verify_msg) };
            }
            Ok(())
        }

        fn run_optimization_passes(&self, kind: CguArtifactKind) -> Result<(), String> {
            let active = self
                .active
                .as_ref()
                .ok_or_else(|| "LLVM module not initialized".to_string())?;
            let sym = &self.engine.sym;
            let opts = unsafe { (sym.create_pass_builder_options)() };
            if opts.is_null() {
                return Err("LLVMCreatePassBuilderOptions returned null".into());
            }
            unsafe { (sym.pass_builder_options_set_verify_each)(opts, 0) };

            let pipeline: &CStr = match (kind, self.options.lto_mode, self.options.opt_level) {
                (CguArtifactKind::Flbc, LtoMode::ThinLto, FcuOptLevel::O2) => {
                    c"thinlto-pre-link<O2>"
                }
                (CguArtifactKind::Flbc, LtoMode::ThinLto, FcuOptLevel::O3) => {
                    c"thinlto-pre-link<O3>"
                }
                (CguArtifactKind::Flbc, LtoMode::ThinLto, FcuOptLevel::O1) => {
                    c"thinlto-pre-link<O1>"
                }
                (_, _, FcuOptLevel::O0) => c"default<O0>",
                (_, _, FcuOptLevel::O1) => c"default<O1>",
                (_, _, FcuOptLevel::O2) => c"default<O2>",
                (_, _, FcuOptLevel::O3) => c"default<O3>",
            };

            let pass_err = unsafe {
                (sym.run_passes)(
                    active.module,
                    pipeline.as_ptr(),
                    active.target_machine,
                    opts,
                )
            };
            unsafe { (sym.dispose_pass_builder_options)(opts) };
            if !pass_err.is_null() {
                let msg = self.engine.take_error(pass_err);
                return Err(format!(
                    "LLVMRunPasses({:?}) failed: {msg}",
                    pipeline.to_string_lossy()
                ));
            }
            Ok(())
        }
    }

    impl LlvmBuilderSink for LlvmCapiBuilderSink {
        fn begin_module(&mut self, name: &str, target_triple: &str) {
            let _lock = self
                .engine
                .single_thread_lock
                .as_ref()
                .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
            let sym = &self.engine.sym;

            let effective_triple = if !self.options.target.triple.is_empty() {
                self.options.target.triple.clone()
            } else {
                target_triple.to_string()
            };
            let data_layout = if !self.options.target.data_layout.is_empty() {
                self.options.target.data_layout.clone()
            } else {
                match self.engine.probe_layout(&effective_triple) {
                    Ok(layout) => layout.data_layout,
                    Err(e) => {
                        self.record_error(e);
                        return;
                    }
                }
            };

            let context = unsafe { (sym.context_create)() };
            if context.is_null() {
                self.record_error("LLVMContextCreate returned null");
                return;
            }
            let c_name = Self::to_cstring(name);
            let module =
                unsafe { (sym.module_create_with_name_in_context)(c_name.as_ptr(), context) };
            if module.is_null() {
                unsafe { (sym.context_dispose)(context) };
                self.record_error("LLVMModuleCreateWithNameInContext returned null");
                return;
            }
            let builder = unsafe { (sym.create_builder_in_context)(context) };
            if builder.is_null() {
                unsafe {
                    (sym.dispose_module)(module);
                    (sym.context_dispose)(context);
                }
                self.record_error("LLVMCreateBuilderInContext returned null");
                return;
            }

            let codegen_opt = match self.options.opt_level {
                FcuOptLevel::O0 => LLVM_CODEGEN_LEVEL_NONE,
                FcuOptLevel::O1 => LLVM_CODEGEN_LEVEL_LESS,
                FcuOptLevel::O2 => LLVM_CODEGEN_LEVEL_DEFAULT,
                FcuOptLevel::O3 => LLVM_CODEGEN_LEVEL_AGGRESSIVE,
            };
            let target_machine = match self.engine.create_target_machine_raw(
                &effective_triple,
                self.options.cpu.as_deref(),
                self.options.attrs.as_deref(),
                codegen_opt,
                LLVM_RELOC_PIC,
            ) {
                Ok(tm) => tm,
                Err(e) => {
                    unsafe {
                        (sym.dispose_builder)(builder);
                        (sym.dispose_module)(module);
                        (sym.context_dispose)(context);
                    }
                    self.record_error(e);
                    return;
                }
            };
            if self.options.opt_level == FcuOptLevel::O0 {
                unsafe { (sym.set_target_machine_fast_isel)(target_machine, 0) };
            }

            let c_triple = Self::to_cstring(&effective_triple);
            let c_dl = Self::to_cstring(&data_layout);
            unsafe {
                (sym.set_target)(module, c_triple.as_ptr());
                (sym.set_data_layout)(module, c_dl.as_ptr());
            }

            self.empty_struct_ty =
                unsafe { (sym.struct_type_in_context)(context, null_mut(), 0, 0) };
            self.active = Some(ActiveModule {
                builder,
                module,
                target_machine,
                context,
                engine: self.engine,
            });
            self.type_descs.clear();
            self.type_cache.clear();
            self.llvm_types.clear();
            self.llvm_value_types.clear();
            self.functions.clear();
            self.resolved_fn_cache.clear();
            self.blocks.clear();
            self.values.clear();
            self.current_fn_symbol = None;
            self.current_fn_ret_ty = None;
            self.current_fn_ret_is_void = false;
            self.string_global_lens.clear();
            self.alloca_elem_types.clear();
        }

        fn end_module(&mut self) {
            if self.error.is_some() || !self.options.verify_module {
                return;
            }
            if let Err(err) = self.verify_active_module("pre-opt") {
                self.record_error(err);
            }
        }

        fn define_type(&mut self, desc: LlvmTypeDesc) -> LlvmTypeId {
            if let Some(&id) = self.type_cache.get(&desc) {
                return id;
            }
            let Some(active) = &self.active else {
                let id = LlvmTypeId(self.type_descs.len() as u32);
                self.type_descs.push(desc.clone());
                self.type_cache.insert(desc, id);
                self.llvm_types.push(null_mut());
                self.llvm_value_types.push(null_mut());
                return id;
            };
            let ctx = active.context;
            let sym = &self.engine.sym;

            let (raw_ty, val_ty) = match &desc {
                LlvmTypeDesc::Void => {
                    let v = unsafe { (sym.void_type_in_context)(ctx) };
                    (v, self.empty_struct_ty)
                }
                LlvmTypeDesc::Int(bits) => {
                    let t = unsafe { (sym.int_type_in_context)(ctx, (*bits).max(1)) };
                    (t, t)
                }
                LlvmTypeDesc::Float16 => {
                    let t = unsafe { (sym.half_type_in_context)(ctx) };
                    (t, t)
                }
                LlvmTypeDesc::BFloat16 => {
                    let t = if let Some(bf) = sym.bfloat_type_in_context {
                        unsafe { bf(ctx) }
                    } else {
                        unsafe { (sym.half_type_in_context)(ctx) }
                    };
                    (t, t)
                }
                LlvmTypeDesc::Float32 => {
                    let t = unsafe { (sym.float_type_in_context)(ctx) };
                    (t, t)
                }
                LlvmTypeDesc::Float64 => {
                    let t = unsafe { (sym.double_type_in_context)(ctx) };
                    (t, t)
                }
                LlvmTypeDesc::Ptr | LlvmTypeDesc::FnPtr => {
                    let t = unsafe { (sym.pointer_type_in_context)(ctx, 0) };
                    (t, t)
                }
                LlvmTypeDesc::Struct { fields, packed } => {
                    let mut field_tys: Vec<LLVMTypeRef> =
                        fields.iter().map(|&f| self.get_value_type(f)).collect();
                    let t = unsafe {
                        (sym.struct_type_in_context)(
                            ctx,
                            if field_tys.is_empty() {
                                null_mut()
                            } else {
                                field_tys.as_mut_ptr()
                            },
                            field_tys.len() as c_uint,
                            if *packed { 1 } else { 0 },
                        )
                    };
                    (t, t)
                }
                LlvmTypeDesc::Array { elem, len } => {
                    let elem_ty = self.get_value_type(*elem);
                    let t = if let Some(arr2) = sym.array_type2 {
                        unsafe { arr2(elem_ty, *len) }
                    } else {
                        unsafe { (sym.array_type)(elem_ty, (*len).min(u32::MAX as u64) as c_uint) }
                    };
                    (t, t)
                }
            };

            let id = LlvmTypeId(self.type_descs.len() as u32);
            self.type_descs.push(desc.clone());
            self.type_cache.insert(desc, id);
            self.llvm_types.push(raw_ty);
            self.llvm_value_types.push(val_ty);
            id
        }

        fn declare_external_fn(
            &mut self,
            symbol: &str,
            abi: CallConv,
            param_tys: &[LlvmTypeId],
            ret_ty: LlvmTypeId,
        ) -> LlvmFnId {
            // If `IirToLlvmEmitter` emits a placeholder `"callee_<N>"` and we have a
            // `CguSymbolResolver`, defer resolution to `build_call` (per active caller unit)
            // so zero bogus `@callee_N` declarations ever enter the LLVM module!
            if self.resolver.is_some()
                && let Some(callee_idx) = Self::parse_callee_placeholder(symbol)
            {
                let id = LlvmFnId(self.functions.len() as u32);
                self.functions.push(FnEntry::PlaceholderCallee {
                    callee_idx,
                    fallback_ret_ty: ret_ty,
                });
                return id;
            }

            // If `symbol` is known in `CguSymbolResolver` with an exact signature, prefer
            // the resolved signature (fixes `IirToLlvmEmitter::emit_cgu`'s empty `external_decls`
            // pre-declarations).
            let resolved_spec = self
                .resolver
                .as_ref()
                .and_then(|r| r.resolve_symbol(symbol))
                .cloned();

            let (eff_abi, eff_params, eff_ret_ty, eff_ret_is_void) =
                if let Some(spec) = resolved_spec {
                    if let (Some(ptys), Some(rty)) = (spec.param_tys, spec.ret_ty) {
                        let param_ids: Vec<LlvmTypeId> =
                            ptys.iter().map(|t| self.intern_resolved_type(t)).collect();
                        let ret_id = self.intern_resolved_type(&rty);
                        let p_llvm: Vec<LLVMTypeRef> =
                            param_ids.iter().map(|&p| self.get_value_type(p)).collect();
                        (
                            spec.abi,
                            p_llvm,
                            self.get_raw_type(ret_id),
                            self.is_void_type(ret_id),
                        )
                    } else {
                        let p_llvm: Vec<LLVMTypeRef> =
                            param_tys.iter().map(|&p| self.get_value_type(p)).collect();
                        (
                            spec.abi,
                            p_llvm,
                            self.get_raw_type(ret_ty),
                            self.is_void_type(ret_ty),
                        )
                    }
                } else {
                    let p_llvm: Vec<LLVMTypeRef> =
                        param_tys.iter().map(|&p| self.get_value_type(p)).collect();
                    (
                        abi,
                        p_llvm,
                        self.get_raw_type(ret_ty),
                        self.is_void_type(ret_ty),
                    )
                };

            let info = self
                .get_or_declare_concrete_fn(
                    symbol,
                    eff_abi,
                    &eff_params,
                    eff_ret_ty,
                    eff_ret_is_void,
                )
                .unwrap_or(ConcreteFnInfo {
                    value: null_mut(),
                    fn_ty: null_mut(),
                    ret_is_void: eff_ret_is_void,
                    call_conv: Self::call_conv_code(eff_abi),
                });

            let id = LlvmFnId(self.functions.len() as u32);
            self.functions.push(FnEntry::Concrete(info));
            id
        }

        fn define_fn(
            &mut self,
            symbol: &str,
            abi: CallConv,
            param_tys: &[LlvmTypeId],
            ret_ty: LlvmTypeId,
        ) -> LlvmFnId {
            self.current_fn_symbol = Some(symbol.to_string());
            let ret_llvm = self.get_raw_type(ret_ty);
            let ret_is_void = self.is_void_type(ret_ty);
            self.current_fn_ret_ty = Some(ret_llvm);
            self.current_fn_ret_is_void = ret_is_void;

            let eff_abi = if symbol == "main" { CallConv::C } else { abi };
            let param_llvm: Vec<LLVMTypeRef> =
                param_tys.iter().map(|&p| self.get_value_type(p)).collect();
            let info = self
                .get_or_declare_concrete_fn(symbol, eff_abi, &param_llvm, ret_llvm, ret_is_void)
                .unwrap_or(ConcreteFnInfo {
                    value: null_mut(),
                    fn_ty: null_mut(),
                    ret_is_void,
                    call_conv: Self::call_conv_code(eff_abi),
                });

            let id = LlvmFnId(self.functions.len() as u32);
            self.functions.push(FnEntry::Concrete(info));
            id
        }

        fn add_fn_attr(&mut self, func: LlvmFnId, attr: LlvmFnAttr) {
            if self.error.is_some() {
                return;
            }
            let Some(fn_val) = self.concrete_fn_value(func) else {
                return;
            };
            let Some(active) = &self.active else { return };
            let sym = &self.engine.sym;

            let (name, val): (&str, u64) = match attr {
                LlvmFnAttr::NoUnwind => ("nounwind", 0),
                LlvmFnAttr::WillReturn => ("willreturn", 0),
                LlvmFnAttr::NoFree => ("nofree", 0),
                LlvmFnAttr::NoSync => ("nosync", 0),
                LlvmFnAttr::AlwaysInline => ("alwaysinline", 0),
                LlvmFnAttr::NoInline => ("noinline", 0),
                LlvmFnAttr::Cold => ("cold", 0),
                LlvmFnAttr::Memory(mem) => match mem {
                    LlvmMemoryAttr::None => ("memory", 0x00),
                    LlvmMemoryAttr::ArgMemRead => ("memory", 0x01),
                    LlvmMemoryAttr::ArgMemReadWrite => ("memory", 0x03),
                    // LLVM 21 `IRMemLocation` has 4 2-bit slots (ArgMem, InaccessibleMem,
                    // ErrnoMem, Other); `Ref = 1` in every slot encodes `memory(read)` = 0x55.
                    LlvmMemoryAttr::ReadOnly => ("memory", 0x55),
                    // Unrestricted readwrite is LLVM's default; omit to stay version-agnostic.
                    LlvmMemoryAttr::ReadWrite => return,
                },
            };

            let c_name = Self::to_cstring(name);
            unsafe {
                let kind = (sym.get_enum_attribute_kind_for_name)(c_name.as_ptr(), name.len());
                if kind != 0 {
                    let attr_ref = (sym.create_enum_attribute)(active.context, kind, val);
                    (sym.add_attribute_at_index)(fn_val, LLVM_ATTRIBUTE_FUNCTION_INDEX, attr_ref);
                }
            }
        }

        fn add_param_attr(&mut self, func: LlvmFnId, param_index: u32, attr: LlvmParamAttr) {
            if self.error.is_some() {
                return;
            }
            let Some(fn_val) = self.concrete_fn_value(func) else {
                return;
            };
            let Some(active) = &self.active else { return };
            let sym = &self.engine.sym;

            unsafe {
                if param_index >= (sym.count_params)(fn_val) {
                    return;
                }
                let param = (sym.get_param)(fn_val, param_index);
                // All 5 certified parameter attributes (`noalias`, `readonly`, `writeonly`,
                // `nonnull`, `captures(none)`/`nocapture`) apply only to pointer parameters.
                if (sym.get_type_kind)((sym.type_of)(param)) != LLVM_POINTER_TYPE_KIND {
                    return;
                }
                let kind = match attr {
                    LlvmParamAttr::NoAlias => {
                        (sym.get_enum_attribute_kind_for_name)(c"noalias".as_ptr(), "noalias".len())
                    }
                    LlvmParamAttr::ReadOnly => (sym.get_enum_attribute_kind_for_name)(
                        c"readonly".as_ptr(),
                        "readonly".len(),
                    ),
                    LlvmParamAttr::WriteOnly => (sym.get_enum_attribute_kind_for_name)(
                        c"writeonly".as_ptr(),
                        "writeonly".len(),
                    ),
                    LlvmParamAttr::NonNull => {
                        (sym.get_enum_attribute_kind_for_name)(c"nonnull".as_ptr(), "nonnull".len())
                    }
                    LlvmParamAttr::NoCapture => {
                        // LLVM 21 replaced `nocapture` with `captures(none)` (val = 0).
                        let captures_kind = (sym.get_enum_attribute_kind_for_name)(
                            c"captures".as_ptr(),
                            "captures".len(),
                        );
                        if captures_kind != 0 {
                            captures_kind
                        } else {
                            (sym.get_enum_attribute_kind_for_name)(
                                c"nocapture".as_ptr(),
                                "nocapture".len(),
                            )
                        }
                    }
                };
                if kind != 0 {
                    let attr_ref = (sym.create_enum_attribute)(active.context, kind, 0);
                    (sym.add_attribute_at_index)(fn_val, param_index + 1, attr_ref);
                }
            }
        }

        fn fn_param(&mut self, func: LlvmFnId, param_index: u32) -> LlvmValId {
            let val = self
                .concrete_fn_value(func)
                .map(|fn_val| unsafe { (self.engine.sym.get_param)(fn_val, param_index) })
                .unwrap_or(null_mut());
            self.push_val(val)
        }

        fn append_block(&mut self, func: LlvmFnId, label: &str) -> LlvmBlockId {
            let bb = match (self.active.as_ref(), self.concrete_fn_value(func)) {
                (Some(active), Some(fn_val)) => {
                    let c_lbl = Self::to_cstring(label);
                    unsafe {
                        (self.engine.sym.append_basic_block_in_context)(
                            active.context,
                            fn_val,
                            c_lbl.as_ptr(),
                        )
                    }
                }
                _ => null_mut(),
            };
            let id = LlvmBlockId(self.blocks.len() as u32);
            self.blocks.push(bb);
            id
        }

        fn position_at_end(&mut self, block: LlvmBlockId) {
            let bb = self.get_block(block);
            if let Some(active) = &self.active
                && !bb.is_null()
            {
                unsafe { (self.engine.sym.position_builder_at_end)(active.builder, bb) };
            }
        }

        fn const_int(&mut self, ty: LlvmTypeId, value: u64, signed: bool) -> LlvmValId {
            let llvm_ty = self.get_value_type(ty);
            let sym = &self.engine.sym;
            let val = if llvm_ty.is_null() {
                null_mut()
            } else if unsafe { (sym.get_type_kind)(llvm_ty) } == LLVM_INTEGER_TYPE_KIND {
                unsafe {
                    (sym.const_int)(llvm_ty, value as c_ulonglong, if signed { 1 } else { 0 })
                }
            } else {
                unsafe { (sym.const_null)(llvm_ty) }
            };
            self.push_val(val)
        }

        fn const_float(&mut self, ty: LlvmTypeId, bits: u64) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let llvm_ty = self.get_value_type(ty);
            let kind = unsafe { (sym.get_type_kind)(llvm_ty) };
            let val = match kind {
                LLVM_HALF_TYPE_KIND | LLVM_BFLOAT_TYPE_KIND => unsafe {
                    let i16_ty = (sym.int_type_in_context)(active.context, 16);
                    let raw = (sym.const_int)(i16_ty, (bits & 0xFFFF) as c_ulonglong, 0);
                    (sym.const_bit_cast)(raw, llvm_ty)
                },
                LLVM_FLOAT_TYPE_KIND => unsafe {
                    let i32_ty = (sym.int_type_in_context)(active.context, 32);
                    let raw = (sym.const_int)(i32_ty, (bits & 0xFFFF_FFFF) as c_ulonglong, 0);
                    (sym.const_bit_cast)(raw, llvm_ty)
                },
                LLVM_DOUBLE_TYPE_KIND => unsafe {
                    let i64_ty = (sym.int_type_in_context)(active.context, 64);
                    let raw = (sym.const_int)(i64_ty, bits as c_ulonglong, 0);
                    (sym.const_bit_cast)(raw, llvm_ty)
                },
                _ => unsafe { (sym.const_real)(llvm_ty, f64::from_bits(bits)) },
            };
            self.push_val(val)
        }

        fn const_null(&mut self, ty: LlvmTypeId) -> LlvmValId {
            let llvm_ty = self.get_value_type(ty);
            let val = if llvm_ty.is_null() {
                null_mut()
            } else {
                unsafe { (self.engine.sym.const_null)(llvm_ty) }
            };
            self.push_val(val)
        }

        fn const_undef(&mut self, ty: LlvmTypeId) -> LlvmValId {
            let llvm_ty = self.get_value_type(ty);
            let val = if llvm_ty.is_null() {
                null_mut()
            } else {
                unsafe { (self.engine.sym.get_undef)(llvm_ty) }
            };
            self.push_val(val)
        }

        fn const_string_global(&mut self, name: &str, bytes: &[u8]) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let c_name = Self::to_cstring(name);
            let str_const = if let Some(cs2) = sym.const_string_in_context2 {
                unsafe {
                    cs2(
                        active.context,
                        bytes.as_ptr().cast::<c_char>(),
                        bytes.len(),
                        0, // null-terminate so C functions (`puts`/`printf`) work directly
                    )
                }
            } else {
                unsafe {
                    (sym.const_string_in_context)(
                        active.context,
                        bytes.as_ptr().cast::<c_char>(),
                        bytes.len() as c_uint,
                        0,
                    )
                }
            };
            let arr_ty = unsafe { (sym.type_of)(str_const) };
            let global = unsafe { (sym.add_global)(active.module, arr_ty, c_name.as_ptr()) };
            unsafe {
                (sym.set_initializer)(global, str_const);
                (sym.set_global_constant)(global, 1);
                (sym.set_linkage)(global, LLVM_PRIVATE_LINKAGE);
                (sym.set_unnamed_addr)(global, 1);
            }
            self.string_global_lens.insert(global, bytes.len() as u64);
            self.push_val(global)
        }

        fn declare_global(&mut self, name: &str, ty: LlvmTypeId) -> LlvmValId {
            // If `IirToLlvmEmitter` emitted `FnRef { callee_idx }` as `declare_global("callee_<N>")`,
            // resolve it straight to the real callee function pointer!
            if let Some(callee_idx) = Self::parse_callee_placeholder(name)
                && let Some(caller_sym) = self.current_fn_symbol.clone()
                && let Some(spec) = self
                    .resolver
                    .as_ref()
                    .and_then(|r| r.resolve_caller_callee(&caller_sym, callee_idx))
                    .cloned()
            {
                let (p_llvm, r_llvm, r_void) = match (&spec.param_tys, &spec.ret_ty) {
                    (Some(ptys), Some(rty)) => {
                        let pids: Vec<LlvmTypeId> =
                            ptys.iter().map(|t| self.intern_resolved_type(t)).collect();
                        let rid = self.intern_resolved_type(rty);
                        (
                            pids.iter().map(|&p| self.get_value_type(p)).collect(),
                            self.get_raw_type(rid),
                            self.is_void_type(rid),
                        )
                    }
                    _ => {
                        let void_id = self.define_type(LlvmTypeDesc::Void);
                        (Vec::new(), self.get_raw_type(void_id), true)
                    }
                };
                if let Some(info) =
                    self.get_or_declare_concrete_fn(&spec.symbol, spec.abi, &p_llvm, r_llvm, r_void)
                {
                    return self.push_val(info.value);
                }
            }

            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let c_name = Self::to_cstring(name);
            let existing = unsafe { (sym.get_named_global)(active.module, c_name.as_ptr()) };
            let g = if !existing.is_null() {
                existing
            } else {
                let llvm_ty = self.get_value_type(ty);
                unsafe { (sym.add_global)(active.module, llvm_ty, c_name.as_ptr()) }
            };
            self.push_val(g)
        }

        fn build_alloca(&mut self, ty: LlvmTypeId, name: &str) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let elem_ty = self.get_value_type(ty);
            let c_name = Self::to_cstring(name);
            let slot =
                unsafe { (self.engine.sym.build_alloca)(active.builder, elem_ty, c_name.as_ptr()) };
            self.alloca_elem_types.insert(slot, elem_ty);
            self.push_val(slot)
        }

        fn build_load(&mut self, ty: LlvmTypeId, ptr: LlvmValId, name: &str) -> LlvmValId {
            if self.is_void_type(ty) {
                return self.const_null(ty);
            }
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let llvm_ty = self.get_value_type(ty);
            let ptr_val = self.get_val(ptr);
            let c_name = Self::to_cstring(name);
            let loaded = unsafe {
                (self.engine.sym.build_load2)(active.builder, llvm_ty, ptr_val, c_name.as_ptr())
            };
            self.push_val(loaded)
        }

        fn build_store(&mut self, val: LlvmValId, ptr: LlvmValId) {
            let Some(active) = &self.active else { return };
            let raw_val = self.get_val(val);
            let ptr_val = self.get_val(ptr);
            if raw_val.is_null() || ptr_val.is_null() {
                return;
            }
            let sym = &self.engine.sym;
            if unsafe { (sym.get_type_kind)((sym.type_of)(raw_val)) } == LLVM_VOID_TYPE_KIND {
                return;
            }
            let coerced = if let Some(&slot_ty) = self.alloca_elem_types.get(&ptr_val) {
                self.coerce_value_to_type(raw_val, slot_ty)
            } else {
                raw_val
            };
            unsafe { (sym.build_store)(active.builder, coerced, ptr_val) };
        }

        fn build_struct_gep(
            &mut self,
            struct_ty: LlvmTypeId,
            ptr: LlvmValId,
            field_idx: u32,
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let st_ty = self.get_value_type(struct_ty);
            let ptr_val = self.get_val(ptr);
            let c_name = Self::to_cstring(name);
            let gep = unsafe {
                (self.engine.sym.build_struct_gep2)(
                    active.builder,
                    st_ty,
                    ptr_val,
                    field_idx,
                    c_name.as_ptr(),
                )
            };
            self.push_val(gep)
        }

        fn build_int_neg(&mut self, val: LlvmValId, name: &str) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let v = self.get_val(val);
            let c_name = Self::to_cstring(name);
            let res = unsafe { (self.engine.sym.build_neg)(active.builder, v, c_name.as_ptr()) };
            self.push_val(res)
        }

        fn build_int_binop(
            &mut self,
            op: IntegerOp,
            lhs: LlvmValId,
            rhs: LlvmValId,
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let l = self.get_val(lhs);
            let r = self.get_val(rhs);
            let c_name = Self::to_cstring(name);
            let res = unsafe {
                match op {
                    IntegerOp::Add => (sym.build_add)(active.builder, l, r, c_name.as_ptr()),
                    IntegerOp::Subtract => (sym.build_sub)(active.builder, l, r, c_name.as_ptr()),
                    IntegerOp::Multiply => (sym.build_mul)(active.builder, l, r, c_name.as_ptr()),
                    IntegerOp::DivideTrunc => {
                        (sym.build_sdiv)(active.builder, l, r, c_name.as_ptr())
                    }
                    IntegerOp::RemainderTrunc => {
                        (sym.build_srem)(active.builder, l, r, c_name.as_ptr())
                    }
                    IntegerOp::Equal => {
                        (sym.build_icmp)(active.builder, LLVM_INT_EQ, l, r, c_name.as_ptr())
                    }
                    IntegerOp::NotEqual => {
                        (sym.build_icmp)(active.builder, LLVM_INT_NE, l, r, c_name.as_ptr())
                    }
                    IntegerOp::Less => {
                        (sym.build_icmp)(active.builder, LLVM_INT_SLT, l, r, c_name.as_ptr())
                    }
                    IntegerOp::LessEqual => {
                        (sym.build_icmp)(active.builder, LLVM_INT_SLE, l, r, c_name.as_ptr())
                    }
                    IntegerOp::Greater => {
                        (sym.build_icmp)(active.builder, LLVM_INT_SGT, l, r, c_name.as_ptr())
                    }
                    IntegerOp::GreaterEqual => {
                        (sym.build_icmp)(active.builder, LLVM_INT_SGE, l, r, c_name.as_ptr())
                    }
                }
            };
            self.push_val(res)
        }

        fn build_float_neg(&mut self, val: LlvmValId, name: &str) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let v = self.get_val(val);
            let c_name = Self::to_cstring(name);
            let res = unsafe { (self.engine.sym.build_fneg)(active.builder, v, c_name.as_ptr()) };
            self.push_val(res)
        }

        fn build_float_binop(
            &mut self,
            op: FloatOp,
            lhs: LlvmValId,
            rhs: LlvmValId,
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let l = self.get_val(lhs);
            let r = self.get_val(rhs);
            let c_name = Self::to_cstring(name);
            let res = unsafe {
                match op {
                    FloatOp::Add => (sym.build_fadd)(active.builder, l, r, c_name.as_ptr()),
                    FloatOp::Subtract => (sym.build_fsub)(active.builder, l, r, c_name.as_ptr()),
                    FloatOp::Multiply => (sym.build_fmul)(active.builder, l, r, c_name.as_ptr()),
                    FloatOp::Divide => (sym.build_fdiv)(active.builder, l, r, c_name.as_ptr()),
                    FloatOp::Remainder => (sym.build_frem)(active.builder, l, r, c_name.as_ptr()),
                }
            };
            self.push_val(res)
        }

        fn build_icmp(
            &mut self,
            pred: LlvmCmpPred,
            lhs: LlvmValId,
            rhs: LlvmValId,
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let l = self.get_val(lhs);
            let r = self.get_val(rhs);
            let c_name = Self::to_cstring(name);
            let lhs_kind = unsafe { (sym.get_type_kind)((sym.type_of)(l)) };
            let is_float = matches!(
                lhs_kind,
                LLVM_HALF_TYPE_KIND
                    | LLVM_BFLOAT_TYPE_KIND
                    | LLVM_FLOAT_TYPE_KIND
                    | LLVM_DOUBLE_TYPE_KIND
            );
            let res = if is_float {
                let fp_pred = match pred {
                    LlvmCmpPred::Eq | LlvmCmpPred::Oeq => LLVM_REAL_OEQ,
                    LlvmCmpPred::Ne | LlvmCmpPred::One => LLVM_REAL_ONE,
                    LlvmCmpPred::Slt | LlvmCmpPred::Ult | LlvmCmpPred::Olt => LLVM_REAL_OLT,
                    LlvmCmpPred::Sle | LlvmCmpPred::Ule | LlvmCmpPred::Ole => LLVM_REAL_OLE,
                    LlvmCmpPred::Sgt | LlvmCmpPred::Ugt | LlvmCmpPred::Ogt => LLVM_REAL_OGT,
                    LlvmCmpPred::Sge | LlvmCmpPred::Uge | LlvmCmpPred::Oge => LLVM_REAL_OGE,
                };
                unsafe { (sym.build_fcmp)(active.builder, fp_pred, l, r, c_name.as_ptr()) }
            } else {
                let int_pred = match pred {
                    LlvmCmpPred::Eq | LlvmCmpPred::Oeq => LLVM_INT_EQ,
                    LlvmCmpPred::Ne | LlvmCmpPred::One => LLVM_INT_NE,
                    LlvmCmpPred::Slt | LlvmCmpPred::Olt => LLVM_INT_SLT,
                    LlvmCmpPred::Sle | LlvmCmpPred::Ole => LLVM_INT_SLE,
                    LlvmCmpPred::Sgt | LlvmCmpPred::Ogt => LLVM_INT_SGT,
                    LlvmCmpPred::Sge | LlvmCmpPred::Oge => LLVM_INT_SGE,
                    LlvmCmpPred::Ult => LLVM_INT_ULT,
                    LlvmCmpPred::Ule => LLVM_INT_ULE,
                    LlvmCmpPred::Ugt => LLVM_INT_UGT,
                    LlvmCmpPred::Uge => LLVM_INT_UGE,
                };
                unsafe { (sym.build_icmp)(active.builder, int_pred, l, r, c_name.as_ptr()) }
            };
            self.push_val(res)
        }

        fn build_not(&mut self, val: LlvmValId, name: &str) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let v = self.get_val(val);
            let c_name = Self::to_cstring(name);
            let res = unsafe { (self.engine.sym.build_not)(active.builder, v, c_name.as_ptr()) };
            self.push_val(res)
        }

        fn build_and(&mut self, lhs: LlvmValId, rhs: LlvmValId, name: &str) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let l = self.get_val(lhs);
            let r = self.get_val(rhs);
            let c_name = Self::to_cstring(name);
            let res = unsafe { (self.engine.sym.build_and)(active.builder, l, r, c_name.as_ptr()) };
            self.push_val(res)
        }

        fn build_or(&mut self, lhs: LlvmValId, rhs: LlvmValId, name: &str) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let l = self.get_val(lhs);
            let r = self.get_val(rhs);
            let c_name = Self::to_cstring(name);
            let res = unsafe { (self.engine.sym.build_or)(active.builder, l, r, c_name.as_ptr()) };
            self.push_val(res)
        }

        fn build_conv(
            &mut self,
            op: UnaryConvOp,
            val: LlvmValId,
            dst_ty: LlvmTypeId,
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let v = self.get_val(val);
            let dst = self.get_value_type(dst_ty);
            let src = unsafe { (sym.type_of)(v) };
            if src == dst {
                return self.push_val(v);
            }
            let c_name = Self::to_cstring(name);
            let src_kind = unsafe { (sym.get_type_kind)(src) };
            let dst_kind = unsafe { (sym.get_type_kind)(dst) };

            let float_bits = |k: c_int| -> u32 {
                match k {
                    LLVM_HALF_TYPE_KIND | LLVM_BFLOAT_TYPE_KIND => 16,
                    LLVM_FLOAT_TYPE_KIND => 32,
                    LLVM_DOUBLE_TYPE_KIND => 64,
                    _ => 0,
                }
            };
            let src_fb = float_bits(src_kind);
            let dst_fb = float_bits(dst_kind);

            let res = unsafe {
                match (src_kind, dst_kind) {
                    (LLVM_INTEGER_TYPE_KIND, LLVM_INTEGER_TYPE_KIND) => {
                        let sw = (sym.get_int_type_width)(src);
                        let dw = (sym.get_int_type_width)(dst);
                        if sw > dw {
                            (sym.build_trunc)(active.builder, v, dst, c_name.as_ptr())
                        } else if sw < dw {
                            match op {
                                UnaryConvOp::BitConvert | UnaryConvOp::TakeBits => {
                                    (sym.build_zext)(active.builder, v, dst, c_name.as_ptr())
                                }
                                _ => (sym.build_sext)(active.builder, v, dst, c_name.as_ptr()),
                            }
                        } else {
                            v
                        }
                    }
                    _ if src_fb > 0 && dst_fb > 0 => {
                        if src_fb > dst_fb {
                            (sym.build_fp_trunc)(active.builder, v, dst, c_name.as_ptr())
                        } else if src_fb < dst_fb {
                            (sym.build_fp_ext)(active.builder, v, dst, c_name.as_ptr())
                        } else {
                            (sym.build_bit_cast)(active.builder, v, dst, c_name.as_ptr())
                        }
                    }
                    (LLVM_INTEGER_TYPE_KIND, _) if dst_fb > 0 => {
                        if op == UnaryConvOp::BitConvert && (sym.get_int_type_width)(src) == dst_fb
                        {
                            (sym.build_bit_cast)(active.builder, v, dst, c_name.as_ptr())
                        } else {
                            (sym.build_si_to_fp)(active.builder, v, dst, c_name.as_ptr())
                        }
                    }
                    (_, LLVM_INTEGER_TYPE_KIND) if src_fb > 0 => {
                        if op == UnaryConvOp::BitConvert && (sym.get_int_type_width)(dst) == src_fb
                        {
                            (sym.build_bit_cast)(active.builder, v, dst, c_name.as_ptr())
                        } else {
                            (sym.build_fp_to_si)(active.builder, v, dst, c_name.as_ptr())
                        }
                    }
                    (LLVM_POINTER_TYPE_KIND, LLVM_INTEGER_TYPE_KIND) => {
                        (sym.build_ptr_to_int)(active.builder, v, dst, c_name.as_ptr())
                    }
                    (LLVM_INTEGER_TYPE_KIND, LLVM_POINTER_TYPE_KIND) => {
                        (sym.build_int_to_ptr)(active.builder, v, dst, c_name.as_ptr())
                    }
                    (LLVM_POINTER_TYPE_KIND, LLVM_POINTER_TYPE_KIND) => v,
                    _ => (sym.build_bit_cast)(active.builder, v, dst, c_name.as_ptr()),
                }
            };
            self.push_val(res)
        }

        fn build_bit_extract(
            &mut self,
            val: LlvmValId,
            start: u32,
            width: u32,
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let v = self.get_val(val);
            let src_ty = unsafe { (sym.type_of)(v) };
            let src_w = unsafe { (sym.get_int_type_width)(src_ty) };
            let dst_w = width.max(1);
            let c_name = Self::to_cstring(name);
            let shifted = if start > 0 {
                let shift_amt = unsafe { (sym.const_int)(src_ty, start as c_ulonglong, 0) };
                unsafe { (sym.build_lshr)(active.builder, v, shift_amt, c"bshr".as_ptr()) }
            } else {
                v
            };
            let dst_ty = unsafe { (sym.int_type_in_context)(active.context, dst_w) };
            let res = if dst_w < src_w {
                unsafe { (sym.build_trunc)(active.builder, shifted, dst_ty, c_name.as_ptr()) }
            } else if dst_w > src_w {
                unsafe { (sym.build_zext)(active.builder, shifted, dst_ty, c_name.as_ptr()) }
            } else {
                shifted
            };
            self.push_val(res)
        }

        fn build_bit_concat(&mut self, lhs: LlvmValId, rhs: LlvmValId, name: &str) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let l = self.get_val(lhs);
            let r = self.get_val(rhs);
            let wl = unsafe { (sym.get_int_type_width)((sym.type_of)(l)) };
            let wr = unsafe { (sym.get_int_type_width)((sym.type_of)(r)) };
            let total = (wl + wr).max(1);
            let total_ty = unsafe { (sym.int_type_in_context)(active.context, total) };
            let c_name = Self::to_cstring(name);
            let res = unsafe {
                let zl = (sym.build_zext)(active.builder, l, total_ty, c"cat_l".as_ptr());
                let shift = (sym.const_int)(total_ty, wr as c_ulonglong, 0);
                let hi = (sym.build_shl)(active.builder, zl, shift, c"cat_hi".as_ptr());
                let zr = (sym.build_zext)(active.builder, r, total_ty, c"cat_r".as_ptr());
                (sym.build_or)(active.builder, hi, zr, c_name.as_ptr())
            };
            self.push_val(res)
        }

        fn build_bit_update(
            &mut self,
            base: LlvmValId,
            start: u32,
            width: u32,
            new_bits: LlvmValId,
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let b = self.get_val(base);
            let nb = self.get_val(new_bits);
            let base_ty = unsafe { (sym.type_of)(b) };
            let base_w = unsafe { (sym.get_int_type_width)(base_ty) };
            let nb_w = unsafe { (sym.get_int_type_width)((sym.type_of)(nb)) };
            let w = width.max(1).min(base_w);
            let c_name = Self::to_cstring(name);

            let res = unsafe {
                let nb_adj = if nb_w < base_w {
                    (sym.build_zext)(active.builder, nb, base_ty, c"bu_zext".as_ptr())
                } else if nb_w > base_w {
                    (sym.build_trunc)(active.builder, nb, base_ty, c"bu_trunc".as_ptr())
                } else {
                    nb
                };
                let mask_raw: u64 = if w >= 64 { u64::MAX } else { (1u64 << w) - 1 };
                let mask_lo = (sym.const_int)(base_ty, mask_raw as c_ulonglong, 0);
                let shift = (sym.const_int)(base_ty, start as c_ulonglong, 0);
                let field_mask =
                    (sym.build_shl)(active.builder, mask_lo, shift, c"bu_fmask".as_ptr());
                let clear_mask = (sym.build_not)(active.builder, field_mask, c"bu_cmask".as_ptr());
                let cleared = (sym.build_and)(active.builder, b, clear_mask, c"bu_clr".as_ptr());
                let masked_new =
                    (sym.build_and)(active.builder, nb_adj, mask_lo, c"bu_mnew".as_ptr());
                let shifted_new =
                    (sym.build_shl)(active.builder, masked_new, shift, c"bu_snew".as_ptr());
                (sym.build_or)(active.builder, cleared, shifted_new, c_name.as_ptr())
            };
            self.push_val(res)
        }

        fn build_insert_value(
            &mut self,
            agg: LlvmValId,
            val: LlvmValId,
            idx: u32,
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let a = self.get_val(agg);
            let v = self.get_val(val);
            let c_name = Self::to_cstring(name);
            let res = unsafe {
                (self.engine.sym.build_insert_value)(active.builder, a, v, idx, c_name.as_ptr())
            };
            self.push_val(res)
        }

        fn build_extract_value(&mut self, agg: LlvmValId, idx: u32, name: &str) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let a = self.get_val(agg);
            let c_name = Self::to_cstring(name);
            let res = unsafe {
                (self.engine.sym.build_extract_value)(active.builder, a, idx, c_name.as_ptr())
            };
            self.push_val(res)
        }

        fn build_br(&mut self, target: LlvmBlockId) {
            let Some(active) = &self.active else { return };
            let bb = self.get_block(target);
            if !bb.is_null() {
                unsafe { (self.engine.sym.build_br)(active.builder, bb) };
            }
        }

        fn build_cond_br(&mut self, cond: LlvmValId, then_bb: LlvmBlockId, else_bb: LlvmBlockId) {
            let Some(active) = &self.active else { return };
            let c = self.get_val(cond);
            let tb = self.get_block(then_bb);
            let eb = self.get_block(else_bb);
            if !c.is_null() && !tb.is_null() && !eb.is_null() {
                unsafe { (self.engine.sym.build_cond_br)(active.builder, c, tb, eb) };
            }
        }

        fn build_phi(
            &mut self,
            ty: LlvmTypeId,
            incoming: &[(LlvmValId, LlvmBlockId)],
            name: &str,
        ) -> LlvmValId {
            if self.is_void_type(ty) || incoming.is_empty() {
                return self.const_undef(ty);
            }
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let llvm_ty = self.get_value_type(ty);
            let c_name = Self::to_cstring(name);
            let phi = unsafe { (sym.build_phi)(active.builder, llvm_ty, c_name.as_ptr()) };
            let mut vals: Vec<LLVMValueRef> =
                incoming.iter().map(|&(v, _)| self.get_val(v)).collect();
            let mut bbs: Vec<LLVMBasicBlockRef> =
                incoming.iter().map(|&(_, b)| self.get_block(b)).collect();
            unsafe {
                (sym.add_incoming)(
                    phi,
                    vals.as_mut_ptr(),
                    bbs.as_mut_ptr(),
                    incoming.len() as c_uint,
                );
            }
            self.push_val(phi)
        }

        fn build_ret(&mut self, val: LlvmValId) {
            let Some(active) = &self.active else { return };
            if self.current_fn_ret_is_void {
                unsafe { (self.engine.sym.build_ret_void)(active.builder) };
                return;
            }
            let raw_v = self.get_val(val);
            let v = if let Some(ret_ty) = self.current_fn_ret_ty {
                self.coerce_value_to_type(raw_v, ret_ty)
            } else {
                raw_v
            };
            unsafe { (self.engine.sym.build_ret)(active.builder, v) };
        }

        fn build_ret_void(&mut self) {
            let Some(active) = &self.active else { return };
            unsafe { (self.engine.sym.build_ret_void)(active.builder) };
        }

        fn build_trap(&mut self) {
            let Some(active) = &self.active else { return };
            let sym = &self.engine.sym;
            unsafe {
                let id = (sym.lookup_intrinsic_id)(c"llvm.trap".as_ptr(), "llvm.trap".len());
                if id != 0 {
                    let trap_fn = (sym.get_intrinsic_declaration)(active.module, id, null_mut(), 0);
                    let fn_ty = (sym.global_get_value_type)(trap_fn);
                    (sym.build_call2)(active.builder, fn_ty, trap_fn, null_mut(), 0, c"".as_ptr());
                }
            }
        }

        fn build_unreachable(&mut self) {
            let Some(active) = &self.active else { return };
            let sym = &self.engine.sym;
            unsafe {
                let cur_bb = (sym.get_insert_block)(active.builder);
                if !cur_bb.is_null() && (sym.get_basic_block_terminator)(cur_bb).is_null() {
                    (sym.build_unreachable)(active.builder);
                }
            }
        }

        fn build_call(
            &mut self,
            callee: LlvmFnId,
            args: &[LlvmValId],
            ret_ty: LlvmTypeId,
            name: &str,
        ) -> LlvmValId {
            let mut arg_vals: Vec<LLVMValueRef> = args.iter().map(|&a| self.get_val(a)).collect();
            let entry = self.functions.get(callee.0 as usize).cloned();

            let info_opt: Option<ConcreteFnInfo> = match entry {
                Some(FnEntry::Concrete(info)) => Some(info),
                Some(FnEntry::PlaceholderCallee {
                    callee_idx,
                    fallback_ret_ty,
                }) => {
                    let caller_sym = self.current_fn_symbol.clone().unwrap_or_default();
                    let spec = self
                        .resolver
                        .as_ref()
                        .and_then(|r| r.resolve_caller_callee(&caller_sym, callee_idx))
                        .cloned();
                    if let Some(spec) = spec {
                        let sym = &self.engine.sym;
                        let p_llvm: Vec<LLVMTypeRef> = if let Some(ref ptys) = spec.param_tys {
                            let pids: Vec<LlvmTypeId> =
                                ptys.iter().map(|t| self.intern_resolved_type(t)).collect();
                            pids.iter().map(|&p| self.get_value_type(p)).collect()
                        } else {
                            arg_vals
                                .iter()
                                .map(|&v| unsafe { (sym.type_of)(v) })
                                .collect()
                        };
                        let (r_llvm, r_void) = if let Some(ref rty) = spec.ret_ty {
                            let rid = self.intern_resolved_type(rty);
                            (self.get_raw_type(rid), self.is_void_type(rid))
                        } else {
                            let eff = if self.is_void_type(ret_ty) {
                                fallback_ret_ty
                            } else {
                                ret_ty
                            };
                            (self.get_raw_type(eff), self.is_void_type(eff))
                        };
                        self.get_or_declare_concrete_fn(
                            &spec.symbol,
                            spec.abi,
                            &p_llvm,
                            r_llvm,
                            r_void,
                        )
                    } else {
                        let sym = &self.engine.sym;
                        let p_llvm: Vec<LLVMTypeRef> = arg_vals
                            .iter()
                            .map(|&v| unsafe { (sym.type_of)(v) })
                            .collect();
                        let fallback_name = format!("callee_{callee_idx}");
                        self.get_or_declare_concrete_fn(
                            &fallback_name,
                            CallConv::FlurryFast,
                            &p_llvm,
                            self.get_raw_type(ret_ty),
                            self.is_void_type(ret_ty),
                        )
                    }
                }
                None => None,
            };

            let (Some(active), Some(info)) = (self.active.as_ref(), info_opt) else {
                return self.const_undef(ret_ty);
            };
            let sym = &self.engine.sym;
            let c_name = if info.ret_is_void {
                CString::new("").unwrap()
            } else {
                Self::to_cstring(name)
            };
            let call_inst = unsafe {
                (sym.build_call2)(
                    active.builder,
                    info.fn_ty,
                    info.value,
                    if arg_vals.is_empty() {
                        null_mut()
                    } else {
                        arg_vals.as_mut_ptr()
                    },
                    arg_vals.len() as c_uint,
                    c_name.as_ptr(),
                )
            };
            unsafe { (sym.set_instruction_call_conv)(call_inst, info.call_conv) };
            if info.ret_is_void {
                self.const_null(ret_ty)
            } else {
                self.push_val(call_inst)
            }
        }

        fn build_indirect_call(
            &mut self,
            fn_ptr: LlvmValId,
            args: &[LlvmValId],
            ret_ty: LlvmTypeId,
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let callee_val = self.get_val(fn_ptr);
            let mut arg_vals: Vec<LLVMValueRef> = args.iter().map(|&a| self.get_val(a)).collect();
            let mut arg_tys: Vec<LLVMTypeRef> = arg_vals
                .iter()
                .map(|&v| unsafe { (sym.type_of)(v) })
                .collect();
            let ret_llvm = self.get_raw_type(ret_ty);
            let ret_is_void = self.is_void_type(ret_ty);
            let fn_ty = unsafe {
                (sym.function_type)(
                    ret_llvm,
                    if arg_tys.is_empty() {
                        null_mut()
                    } else {
                        arg_tys.as_mut_ptr()
                    },
                    arg_tys.len() as c_uint,
                    0,
                )
            };
            let c_name = if ret_is_void {
                CString::new("").unwrap()
            } else {
                Self::to_cstring(name)
            };
            let call_inst = unsafe {
                (sym.build_call2)(
                    active.builder,
                    fn_ty,
                    callee_val,
                    if arg_vals.is_empty() {
                        null_mut()
                    } else {
                        arg_vals.as_mut_ptr()
                    },
                    arg_vals.len() as c_uint,
                    c_name.as_ptr(),
                )
            };
            if ret_is_void {
                self.const_null(ret_ty)
            } else {
                self.push_val(call_inst)
            }
        }

        fn build_intrinsic(
            &mut self,
            family: DeclId,
            variant: u32,
            op_id: u32,
            args: &[LlvmValId],
            ret_ty: LlvmTypeId,
            name: &str,
        ) -> LlvmValId {
            let sym_name = format!("_FL_intrinsic_{}_{}_{}", family.0, variant, op_id);
            let mut arg_vals: Vec<LLVMValueRef> = args.iter().map(|&a| self.get_val(a)).collect();
            let p_llvm: Vec<LLVMTypeRef> = arg_vals
                .iter()
                .map(|&v| unsafe { (self.engine.sym.type_of)(v) })
                .collect();
            let r_llvm = self.get_raw_type(ret_ty);
            let r_void = self.is_void_type(ret_ty);
            let Some(info) =
                self.get_or_declare_concrete_fn(&sym_name, CallConv::C, &p_llvm, r_llvm, r_void)
            else {
                return self.const_undef(ret_ty);
            };
            let Some(active) = &self.active else {
                return self.const_undef(ret_ty);
            };
            let c_name = if r_void {
                CString::new("").unwrap()
            } else {
                Self::to_cstring(name)
            };
            let call = unsafe {
                (self.engine.sym.build_call2)(
                    active.builder,
                    info.fn_ty,
                    info.value,
                    if arg_vals.is_empty() {
                        null_mut()
                    } else {
                        arg_vals.as_mut_ptr()
                    },
                    arg_vals.len() as c_uint,
                    c_name.as_ptr(),
                )
            };
            if r_void {
                self.const_null(ret_ty)
            } else {
                self.push_val(call)
            }
        }

        fn build_effect_request(
            &mut self,
            op_decl: DeclId,
            abi: EffectAbi,
            args: &[LlvmValId],
            ret_ty: LlvmTypeId,
            name: &str,
        ) -> LlvmValId {
            let sym_name = format!("_FL_effect_request_{}_{}", op_decl.0, abi as u8);
            let mut arg_vals: Vec<LLVMValueRef> = args.iter().map(|&a| self.get_val(a)).collect();
            let p_llvm: Vec<LLVMTypeRef> = arg_vals
                .iter()
                .map(|&v| unsafe { (self.engine.sym.type_of)(v) })
                .collect();
            let r_llvm = self.get_raw_type(ret_ty);
            let r_void = self.is_void_type(ret_ty);
            let Some(info) =
                self.get_or_declare_concrete_fn(&sym_name, CallConv::C, &p_llvm, r_llvm, r_void)
            else {
                return self.const_undef(ret_ty);
            };
            let Some(active) = &self.active else {
                return self.const_undef(ret_ty);
            };
            let c_name = if r_void {
                CString::new("").unwrap()
            } else {
                Self::to_cstring(name)
            };
            let call = unsafe {
                (self.engine.sym.build_call2)(
                    active.builder,
                    info.fn_ty,
                    info.value,
                    if arg_vals.is_empty() {
                        null_mut()
                    } else {
                        arg_vals.as_mut_ptr()
                    },
                    arg_vals.len() as c_uint,
                    c_name.as_ptr(),
                )
            };
            if r_void {
                self.const_null(ret_ty)
            } else {
                self.push_val(call)
            }
        }

        fn build_effect_handle_enter(&mut self, handler_count: u32, name: &str) -> LlvmValId {
            let i32_id = self.define_type(LlvmTypeDesc::Int(32));
            let ptr_id = self.define_type(LlvmTypeDesc::Ptr);
            let i32_llvm = self.get_value_type(i32_id);
            let ptr_llvm = self.get_value_type(ptr_id);
            let count_val = self.const_int(i32_id, handler_count as u64, false);
            let Some(info) = self.get_or_declare_concrete_fn(
                "_FL_effect_handle_enter",
                CallConv::C,
                &[i32_llvm],
                ptr_llvm,
                false,
            ) else {
                return self.const_null(ptr_id);
            };
            let Some(active) = &self.active else {
                return self.const_null(ptr_id);
            };
            let mut arg = [self.get_val(count_val)];
            let c_name = Self::to_cstring(name);
            let call = unsafe {
                (self.engine.sym.build_call2)(
                    active.builder,
                    info.fn_ty,
                    info.value,
                    arg.as_mut_ptr(),
                    1,
                    c_name.as_ptr(),
                )
            };
            self.push_val(call)
        }

        fn build_effect_handle_exit(&mut self, token: LlvmValId) {
            let ptr_id = self.define_type(LlvmTypeDesc::Ptr);
            let void_id = self.define_type(LlvmTypeDesc::Void);
            let ptr_llvm = self.get_value_type(ptr_id);
            let void_llvm = self.get_raw_type(void_id);
            let Some(info) = self.get_or_declare_concrete_fn(
                "_FL_effect_handle_exit",
                CallConv::C,
                &[ptr_llvm],
                void_llvm,
                true,
            ) else {
                return;
            };
            let Some(active) = &self.active else { return };
            let mut arg = [self.get_val(token)];
            unsafe {
                (self.engine.sym.build_call2)(
                    active.builder,
                    info.fn_ty,
                    info.value,
                    arg.as_mut_ptr(),
                    1,
                    c"".as_ptr(),
                );
            }
        }

        fn emit_artifact(&mut self, kind: CguArtifactKind) -> Result<Vec<u8>, String> {
            if let Some(ref err) = self.error {
                return Err(err.clone());
            }
            let _lock = self
                .engine
                .single_thread_lock
                .as_ref()
                .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));

            if self.options.verify_module {
                self.verify_active_module("pre-opt")?;
            }
            self.run_optimization_passes(kind)?;
            if self.options.verify_module {
                self.verify_active_module("post-opt")?;
            }

            let active = self
                .active
                .as_ref()
                .ok_or_else(|| "LLVM module not initialized".to_string())?;
            let sym = &self.engine.sym;

            match kind {
                CguArtifactKind::Flbc => {
                    let buf = unsafe { (sym.write_bitcode_to_memory_buffer)(active.module) };
                    if buf.is_null() {
                        return Err("LLVMWriteBitcodeToMemoryBuffer returned null".into());
                    }
                    let start = unsafe { (sym.get_buffer_start)(buf) };
                    let len = unsafe { (sym.get_buffer_size)(buf) };
                    let bytes = if len == 0 || start.is_null() {
                        Vec::new()
                    } else {
                        unsafe { std::slice::from_raw_parts(start.cast::<u8>(), len) }.to_vec()
                    };
                    unsafe { (sym.dispose_memory_buffer)(buf) };
                    validate_artifact_bytes(
                        &bytes,
                        "CGU ThinLTO bitcode",
                        ArtifactKind::LlvmBitcode,
                    )?;
                    Ok(bytes)
                }
                CguArtifactKind::Flobj => {
                    let mut err_msg: *mut c_char = null_mut();
                    let mut out_buf: LLVMMemoryBufferRef = null_mut();
                    let failed = unsafe {
                        (sym.target_machine_emit_to_memory_buffer)(
                            active.target_machine,
                            active.module,
                            LLVM_OBJECT_FILE,
                            &mut err_msg,
                            &mut out_buf,
                        )
                    };
                    if failed != 0 || out_buf.is_null() {
                        if !out_buf.is_null() {
                            unsafe { (sym.dispose_memory_buffer)(out_buf) };
                        }
                        let msg = self.engine.take_message(err_msg);
                        return Err(format!("LLVM native object emission failed: {msg}"));
                    }
                    if !err_msg.is_null() {
                        unsafe { (sym.dispose_message)(err_msg) };
                    }
                    let start = unsafe { (sym.get_buffer_start)(out_buf) };
                    let len = unsafe { (sym.get_buffer_size)(out_buf) };
                    let bytes = if len == 0 || start.is_null() {
                        Vec::new()
                    } else {
                        unsafe { std::slice::from_raw_parts(start.cast::<u8>(), len) }.to_vec()
                    };
                    unsafe { (sym.dispose_memory_buffer)(out_buf) };
                    validate_artifact_bytes(
                        &bytes,
                        "CGU native object",
                        ArtifactKind::NativeObject,
                    )?;
                    Ok(bytes)
                }
            }
        }
    }
}

#[cfg(not(unix))]
mod imp {
    use super::*;

    pub struct LlvmBuilderEngine;

    impl LlvmBuilderEngine {
        pub fn load_from_libdir(
            _libdir: &Path,
            _major_version: Option<&str>,
        ) -> Option<&'static Self> {
            None
        }

        pub fn load_for_toolchain(_toolchain: &Toolchain) -> Result<&'static Self, String> {
            Err("direct dlopen LLVM-C IRBuilder is only supported on Unix hosts".into())
        }

        pub fn discover_default() -> Result<&'static Self, String> {
            Err("direct dlopen LLVM-C IRBuilder is only supported on Unix hosts".into())
        }

        pub fn library_path(&self) -> &Path {
            unreachable!()
        }

        pub fn llvm_major_version(&self) -> u16 {
            unreachable!()
        }

        pub fn is_multithreaded(&self) -> bool {
            false
        }

        pub fn default_target_triple(&self) -> Result<String, String> {
            unreachable!()
        }

        pub fn host_cpu_name(&self) -> Option<String> {
            None
        }

        pub fn host_cpu_features(&self) -> Option<String> {
            None
        }

        pub fn probe_layout(&self, _triple: &str) -> Result<TargetLayout, String> {
            unreachable!()
        }
    }

    pub struct LlvmCapiBuilderSink;

    impl LlvmCapiBuilderSink {
        pub fn new(_engine: &'static LlvmBuilderEngine, _options: LlvmBuilderOptions) -> Self {
            Self
        }

        pub fn for_cgu(
            _engine: &'static LlvmBuilderEngine,
            _options: LlvmBuilderOptions,
            _fcu: &Fcu,
            _cgu: &CguDescriptor,
            _all_units: &[IirUnit],
        ) -> Self {
            Self
        }

        pub fn add_param_dereferenceable(
            &mut self,
            _func: LlvmFnId,
            _param_index: u32,
            _bytes: u64,
        ) {
        }

        pub fn print_module_ir_for_inspection(&self) -> Result<String, String> {
            Err("direct dlopen LLVM-C IRBuilder is only supported on Unix hosts".into())
        }
    }

    impl LlvmBuilderSink for LlvmCapiBuilderSink {
        fn begin_module(&mut self, _name: &str, _target_triple: &str) {}

        fn end_module(&mut self) {}

        fn define_type(&mut self, _desc: LlvmTypeDesc) -> LlvmTypeId {
            LlvmTypeId(0)
        }

        fn declare_external_fn(
            &mut self,
            _symbol: &str,
            _abi: CallConv,
            _param_tys: &[LlvmTypeId],
            _ret_ty: LlvmTypeId,
        ) -> LlvmFnId {
            LlvmFnId(0)
        }

        fn define_fn(
            &mut self,
            _symbol: &str,
            _abi: CallConv,
            _param_tys: &[LlvmTypeId],
            _ret_ty: LlvmTypeId,
        ) -> LlvmFnId {
            LlvmFnId(0)
        }

        fn add_fn_attr(&mut self, _func: LlvmFnId, _attr: LlvmFnAttr) {}

        fn add_param_attr(&mut self, _func: LlvmFnId, _param_index: u32, _attr: LlvmParamAttr) {}

        fn fn_param(&mut self, _func: LlvmFnId, _param_index: u32) -> LlvmValId {
            LlvmValId(0)
        }

        fn append_block(&mut self, _func: LlvmFnId, _label: &str) -> LlvmBlockId {
            LlvmBlockId(0)
        }

        fn position_at_end(&mut self, _block: LlvmBlockId) {}

        fn const_int(&mut self, _ty: LlvmTypeId, _value: u64, _signed: bool) -> LlvmValId {
            LlvmValId(0)
        }

        fn const_float(&mut self, _ty: LlvmTypeId, _bits: u64) -> LlvmValId {
            LlvmValId(0)
        }

        fn const_null(&mut self, _ty: LlvmTypeId) -> LlvmValId {
            LlvmValId(0)
        }

        fn const_undef(&mut self, _ty: LlvmTypeId) -> LlvmValId {
            LlvmValId(0)
        }

        fn const_string_global(&mut self, _name: &str, _bytes: &[u8]) -> LlvmValId {
            LlvmValId(0)
        }

        fn declare_global(&mut self, _name: &str, _ty: LlvmTypeId) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_alloca(&mut self, _ty: LlvmTypeId, _name: &str) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_load(&mut self, _ty: LlvmTypeId, _ptr: LlvmValId, _name: &str) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_store(&mut self, _val: LlvmValId, _ptr: LlvmValId) {}

        fn build_struct_gep(
            &mut self,
            _struct_ty: LlvmTypeId,
            _ptr: LlvmValId,
            _field_idx: u32,
            _name: &str,
        ) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_int_neg(&mut self, _val: LlvmValId, _name: &str) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_int_binop(
            &mut self,
            _op: IntegerOp,
            _lhs: LlvmValId,
            _rhs: LlvmValId,
            _name: &str,
        ) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_float_neg(&mut self, _val: LlvmValId, _name: &str) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_float_binop(
            &mut self,
            _op: FloatOp,
            _lhs: LlvmValId,
            _rhs: LlvmValId,
            _name: &str,
        ) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_icmp(
            &mut self,
            _pred: LlvmCmpPred,
            _lhs: LlvmValId,
            _rhs: LlvmValId,
            _name: &str,
        ) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_not(&mut self, _val: LlvmValId, _name: &str) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_and(&mut self, _lhs: LlvmValId, _rhs: LlvmValId, _name: &str) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_or(&mut self, _lhs: LlvmValId, _rhs: LlvmValId, _name: &str) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_conv(
            &mut self,
            _op: UnaryConvOp,
            _val: LlvmValId,
            _dst_ty: LlvmTypeId,
            _name: &str,
        ) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_bit_extract(
            &mut self,
            _val: LlvmValId,
            _start: u32,
            _width: u32,
            _name: &str,
        ) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_bit_concat(&mut self, _lhs: LlvmValId, _rhs: LlvmValId, _name: &str) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_bit_update(
            &mut self,
            _base: LlvmValId,
            _start: u32,
            _width: u32,
            _new_bits: LlvmValId,
            _name: &str,
        ) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_insert_value(
            &mut self,
            _agg: LlvmValId,
            _val: LlvmValId,
            _idx: u32,
            _name: &str,
        ) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_extract_value(&mut self, _agg: LlvmValId, _idx: u32, _name: &str) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_br(&mut self, _target: LlvmBlockId) {}

        fn build_cond_br(
            &mut self,
            _cond: LlvmValId,
            _then_bb: LlvmBlockId,
            _else_bb: LlvmBlockId,
        ) {
        }

        fn build_phi(
            &mut self,
            _ty: LlvmTypeId,
            _incoming: &[(LlvmValId, LlvmBlockId)],
            _name: &str,
        ) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_ret(&mut self, _val: LlvmValId) {}

        fn build_ret_void(&mut self) {}

        fn build_trap(&mut self) {}

        fn build_unreachable(&mut self) {}

        fn build_call(
            &mut self,
            _callee: LlvmFnId,
            _args: &[LlvmValId],
            _ret_ty: LlvmTypeId,
            _name: &str,
        ) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_indirect_call(
            &mut self,
            _fn_ptr: LlvmValId,
            _args: &[LlvmValId],
            _ret_ty: LlvmTypeId,
            _name: &str,
        ) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_intrinsic(
            &mut self,
            _family: DeclId,
            _variant: u32,
            _op_id: u32,
            _args: &[LlvmValId],
            _ret_ty: LlvmTypeId,
            _name: &str,
        ) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_effect_request(
            &mut self,
            _op_decl: DeclId,
            _abi: EffectAbi,
            _args: &[LlvmValId],
            _ret_ty: LlvmTypeId,
            _name: &str,
        ) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_effect_handle_enter(&mut self, _handler_count: u32, _name: &str) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_effect_handle_exit(&mut self, _token: LlvmValId) {}

        fn emit_artifact(&mut self, _kind: CguArtifactKind) -> Result<Vec<u8>, String> {
            Err("direct dlopen LLVM-C IRBuilder is only supported on Unix hosts".into())
        }
    }
}

pub use imp::{LlvmBuilderEngine, LlvmCapiBuilderSink};

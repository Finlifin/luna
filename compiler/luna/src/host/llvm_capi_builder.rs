//! Direct in-process LLVM-C `IRBuilder` implementation of [`fcu_iir::LlvmBuilderSink`].
//!
//! Dynamically loads `libLLVM` via POSIX `dlopen`/`dlsym` on Unix and
//! Win32 `LoadLibraryW`/`GetProcAddress` on Windows (matching [`super::tools`]'s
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

use std::path::{Path, PathBuf};
use std::sync::Arc;

use body_ir::{EffectAbi, FloatOp, IntegerOp, UnaryConvOp};
use fcu::{DeclAttrBits, DeclFlags, DeclId, Fcu, TermId};
use fcu_iir::{
    CallConv, CguArtifactKind, CguDescriptor, FxHashMap, IirUnit, LlvmBlockId, LlvmBuilderSink,
    LlvmCmpPred, LlvmFnAttr, LlvmFnId, LlvmMemoryAttr, LlvmParamAttr, LlvmTypeDesc, LlvmTypeId,
    LlvmTypeParamAttr, LlvmValId, LtoMode, MonoKey, OptimizationLevel as FcuOptLevel,
};
use semantic_pool::TermData;

use super::tools::{ArtifactKind, TargetLayout, Toolchain, validate_artifact_bytes};

use std::sync::atomic::{AtomicU64, Ordering};

// ── LLVM Bitstream ThinLTO Summary & Module Hash Validator ───────────────────

/// Pure-Rust LLVM bitstream scanner verifying that `bytes` is a valid LLVM bitcode
/// stream whose `MODULE_BLOCK` (ID 8) contains BOTH a ThinLTO
/// `GLOBALVAL_SUMMARY_BLOCK` (ID 20) and a `MODULE_CODE_HASH` (code 17, 5×u32 SHA-1).
///
/// Used both immediately after emitting ThinLTO `.flbc` CGUs and when validating
/// cached `.flbc` files on disk so summary-less FullLTO bitcode can never slip through.
pub fn bitcode_has_thinlto_summary_and_hash(bytes: &[u8]) -> bool {
    const MODULE_BLOCK_ID: u64 = 8;
    const GLOBALVAL_SUMMARY_BLOCK_ID: u64 = 20;
    const MODULE_CODE_HASH: u64 = 17;
    const BLOCKINFO_BLOCK_ID: u64 = 0;
    const BLOCKINFO_CODE_SETBID: u64 = 1;

    // Unwrap bitcode wrapper (0x0B17C0DE) if present, then require `BC\xc0\xde`.
    let stream = if bytes.len() >= 20 && bytes[0..4] == [0xDE, 0xC0, 0x17, 0x0B] {
        let offset = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        let size = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
        let Some(end) = offset.checked_add(size) else {
            return false;
        };
        if end > bytes.len() || size < 4 || &bytes[offset..offset + 4] != b"BC\xc0\xde" {
            return false;
        }
        &bytes[offset + 4..end]
    } else if bytes.len() >= 4 && &bytes[0..4] == b"BC\xc0\xde" {
        &bytes[4..]
    } else {
        return false;
    };

    #[derive(Clone, Debug)]
    enum AbbrevOp {
        Literal(u64),
        Fixed(u32),
        Vbr(u32),
        Array(Box<AbbrevOp>),
        Char6,
        Blob,
    }

    struct BitReader<'a> {
        data: &'a [u8],
        bit_pos: usize,
        bit_end: usize,
    }

    impl<'a> BitReader<'a> {
        fn new(data: &'a [u8]) -> Self {
            Self {
                data,
                bit_pos: 0,
                bit_end: data.len().saturating_mul(8),
            }
        }

        fn read_bits(&mut self, width: u32) -> Option<u64> {
            if width == 0 {
                return Some(0);
            }
            if width > 64 {
                return None;
            }
            let width_usize = width as usize;
            if self.bit_pos.checked_add(width_usize)? > self.bit_end {
                return None;
            }
            let mut val: u64 = 0;
            let mut written: u32 = 0;
            while written < width {
                let byte_idx = self.bit_pos >> 3;
                let bit_off = (self.bit_pos & 7) as u32;
                let avail = 8 - bit_off;
                let take = (width - written).min(avail);
                let mask = ((1u16 << take) - 1) as u8;
                let chunk = (self.data[byte_idx] >> bit_off) & mask;
                val |= (chunk as u64) << written;
                self.bit_pos += take as usize;
                written += take;
            }
            Some(val)
        }

        fn read_vbr(&mut self, width: u32) -> Option<u64> {
            if !(2..=32).contains(&width) {
                return None;
            }
            let data_bits = width - 1;
            let cont_bit = 1u64 << data_bits;
            let mask = cont_bit - 1;
            let mut result: u64 = 0;
            let mut shift: u32 = 0;
            for _ in 0..16 {
                let chunk = self.read_bits(width)?;
                if shift < 64 {
                    result |= (chunk & mask).wrapping_shl(shift);
                }
                if (chunk & cont_bit) == 0 {
                    return Some(result);
                }
                shift = shift.saturating_add(data_bits);
            }
            None
        }

        fn align32(&mut self) -> Option<()> {
            let rem = self.bit_pos & 31;
            if rem != 0 {
                let next = self.bit_pos.checked_add(32 - rem)?;
                if next > self.bit_end {
                    return None;
                }
                self.bit_pos = next;
            }
            Some(())
        }

        fn skip_bits(&mut self, bits: usize) -> Option<()> {
            let next = self.bit_pos.checked_add(bits)?;
            if next > self.bit_end {
                return None;
            }
            self.bit_pos = next;
            Some(())
        }

        fn read_abbrev_def(&mut self) -> Option<Vec<AbbrevOp>> {
            let num_ops = self.read_vbr(5)? as usize;
            if num_ops > 1024 {
                return None;
            }
            let mut ops = Vec::with_capacity(num_ops);
            let mut i = 0;
            while i < num_ops {
                let op = self.read_abbrev_op(&mut i, num_ops)?;
                ops.push(op);
            }
            Some(ops)
        }

        fn read_abbrev_op(&mut self, idx: &mut usize, num_ops: usize) -> Option<AbbrevOp> {
            if *idx >= num_ops {
                return None;
            }
            *idx += 1;
            let is_lit = self.read_bits(1)?;
            if is_lit != 0 {
                return Some(AbbrevOp::Literal(self.read_vbr(8)?));
            }
            match self.read_bits(3)? {
                1 => {
                    let w = self.read_vbr(5)? as u32;
                    if w > 64 {
                        return None;
                    }
                    Some(AbbrevOp::Fixed(w))
                }
                2 => {
                    let w = self.read_vbr(5)? as u32;
                    if !(2..=32).contains(&w) {
                        return None;
                    }
                    Some(AbbrevOp::Vbr(w))
                }
                3 => {
                    let elem = self.read_abbrev_op(idx, num_ops)?;
                    Some(AbbrevOp::Array(Box::new(elem)))
                }
                4 => Some(AbbrevOp::Char6),
                5 => Some(AbbrevOp::Blob),
                _ => None,
            }
        }

        fn read_abbrev_op_val(&mut self, op: &AbbrevOp) -> Option<Option<u64>> {
            match op {
                AbbrevOp::Literal(v) => Some(Some(*v)),
                AbbrevOp::Fixed(w) => Some(Some(self.read_bits(*w)?)),
                AbbrevOp::Vbr(w) => Some(Some(self.read_vbr(*w)?)),
                AbbrevOp::Char6 => Some(Some(self.read_bits(6)?)),
                AbbrevOp::Array(elem) => {
                    let len = self.read_vbr(6)? as usize;
                    for _ in 0..len {
                        self.read_abbrev_op_val(elem)?;
                    }
                    Some(None)
                }
                AbbrevOp::Blob => {
                    let len = self.read_vbr(6)? as usize;
                    self.align32()?;
                    self.skip_bits(len.checked_mul(8)?)?;
                    self.align32()?;
                    Some(None)
                }
            }
        }

        /// Skip a record defined by `ops`, returning `(first_code, scalar_operand_count)`.
        fn skip_abbrev_record(&mut self, ops: &[AbbrevOp]) -> Option<(Option<u64>, usize)> {
            let mut first = None;
            let mut count = 0usize;
            for (idx, op) in ops.iter().enumerate() {
                let v = self.read_abbrev_op_val(op)?;
                if idx == 0 {
                    first = v;
                } else {
                    count += 1;
                }
            }
            Some((first, count))
        }
    }

    let mut r = BitReader::new(stream);
    let mut module_blockinfo_abbrevs: Vec<Vec<AbbrevOp>> = Vec::new();
    let top_abbrev_width: u32 = 2;

    while r.bit_pos + (top_abbrev_width as usize) <= r.bit_end {
        let Some(entry) = r.read_bits(top_abbrev_width) else {
            return false;
        };
        match entry {
            0 => {
                // END_BLOCK
                if r.align32().is_none() {
                    return false;
                }
                break;
            }
            1 => {
                // ENTER_SUBBLOCK
                let (Some(block_id), Some(new_width)) = (r.read_vbr(8), r.read_vbr(4)) else {
                    return false;
                };
                if r.align32().is_none() {
                    return false;
                }
                let Some(block_words) = r.read_bits(32) else {
                    return false;
                };
                let Some(block_bits) = (block_words as usize).checked_mul(32) else {
                    return false;
                };
                let Some(sub_end) = r.bit_pos.checked_add(block_bits) else {
                    return false;
                };
                if sub_end > r.bit_end {
                    return false;
                }
                let new_width = new_width as u32;
                if new_width == 0 || new_width > 32 {
                    return false;
                }

                if block_id == BLOCKINFO_BLOCK_ID {
                    let mut cur_bid: Option<u64> = None;
                    while r.bit_pos + (new_width as usize) <= sub_end {
                        let Some(bi_entry) = r.read_bits(new_width) else {
                            return false;
                        };
                        match bi_entry {
                            0 => {
                                let _ = r.align32();
                                break;
                            }
                            2 => {
                                let Some(abbrev) = r.read_abbrev_def() else {
                                    return false;
                                };
                                if cur_bid == Some(MODULE_BLOCK_ID) {
                                    module_blockinfo_abbrevs.push(abbrev);
                                }
                            }
                            3 => {
                                let (Some(code), Some(num_ops)) = (r.read_vbr(6), r.read_vbr(6))
                                else {
                                    return false;
                                };
                                let mut first_op = None;
                                for op_i in 0..num_ops {
                                    let Some(v) = r.read_vbr(6) else {
                                        return false;
                                    };
                                    if op_i == 0 {
                                        first_op = Some(v);
                                    }
                                }
                                if code == BLOCKINFO_CODE_SETBID {
                                    cur_bid = first_op;
                                }
                            }
                            _ => return false,
                        }
                    }
                    r.bit_pos = sub_end;
                } else if block_id == MODULE_BLOCK_ID {
                    let mut has_summary = false;
                    let mut has_hash = false;
                    let mut abbrevs = module_blockinfo_abbrevs.clone();
                    while r.bit_pos + (new_width as usize) <= sub_end {
                        let Some(m_entry) = r.read_bits(new_width) else {
                            return false;
                        };
                        match m_entry {
                            0 => {
                                let _ = r.align32();
                                break;
                            }
                            1 => {
                                let (Some(child_id), Some(_child_w)) =
                                    (r.read_vbr(8), r.read_vbr(4))
                                else {
                                    return false;
                                };
                                if r.align32().is_none() {
                                    return false;
                                }
                                let Some(child_words) = r.read_bits(32) else {
                                    return false;
                                };
                                let Some(child_bits) = (child_words as usize).checked_mul(32)
                                else {
                                    return false;
                                };
                                let Some(child_end) = r.bit_pos.checked_add(child_bits) else {
                                    return false;
                                };
                                if child_end > sub_end {
                                    return false;
                                }
                                if child_id == GLOBALVAL_SUMMARY_BLOCK_ID {
                                    has_summary = true;
                                }
                                r.bit_pos = child_end;
                            }
                            2 => {
                                let Some(abbrev) = r.read_abbrev_def() else {
                                    return false;
                                };
                                abbrevs.push(abbrev);
                            }
                            3 => {
                                let (Some(code), Some(num_ops)) = (r.read_vbr(6), r.read_vbr(6))
                                else {
                                    return false;
                                };
                                if code == MODULE_CODE_HASH && num_ops == 5 {
                                    has_hash = true;
                                }
                                for _ in 0..num_ops {
                                    if r.read_vbr(6).is_none() {
                                        return false;
                                    }
                                }
                            }
                            id => {
                                let Some(abbrev_idx) = (id as usize).checked_sub(4) else {
                                    return false;
                                };
                                let Some(ops) = abbrevs.get(abbrev_idx) else {
                                    return false;
                                };
                                let Some((code, op_count)) = r.skip_abbrev_record(ops) else {
                                    return false;
                                };
                                if code == Some(MODULE_CODE_HASH) && op_count == 5 {
                                    has_hash = true;
                                }
                            }
                        }
                        if has_summary && has_hash {
                            return true;
                        }
                    }
                    r.bit_pos = sub_end;
                } else {
                    r.bit_pos = sub_end;
                }
            }
            2 => {
                if r.read_abbrev_def().is_none() {
                    return false;
                }
            }
            3 => {
                let (Some(_code), Some(num_ops)) = (r.read_vbr(6), r.read_vbr(6)) else {
                    return false;
                };
                for _ in 0..num_ops {
                    if r.read_vbr(6).is_none() {
                        return false;
                    }
                }
            }
            _ => return false,
        }
    }

    false
}

// ── Target & Builder Options ─────────────────────────────────────────────────

/// Configuration controlling per-CGU direct LLVM-C lowering, optimization, and emission.
#[derive(Clone, Debug)]
pub struct LlvmBuilderOptions {
    pub debug: crate::debug_info::DebugOptions,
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
            debug: Default::default(),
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
    Alignment(u32),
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
    Vector {
        elem: Box<ResolvedLlvmType>,
        len: u32,
    },
}

impl ResolvedLlvmType {
    /// Lower a concrete `SemanticPool` `TermId` using the exact shared
    /// [`fcu_iir::lower_term_to_physical_type`] rules so caller & callee ABIs match 100%.
    pub fn from_term(fcu: &Fcu, term: TermId) -> Self {
        Self::from_physical(&fcu_iir::lower_term_to_physical_type(fcu, term))
    }

    pub fn from_physical(phys: &fcu_iir::PhysicalLlvmType) -> Self {
        match phys {
            fcu_iir::PhysicalLlvmType::Void => Self::Void,
            fcu_iir::PhysicalLlvmType::Alignment(bytes) => Self::Alignment(*bytes),
            fcu_iir::PhysicalLlvmType::Int(bits) => Self::Int(*bits),
            fcu_iir::PhysicalLlvmType::Float16 => Self::Float16,
            fcu_iir::PhysicalLlvmType::BFloat16 => Self::BFloat16,
            fcu_iir::PhysicalLlvmType::Float32 => Self::Float32,
            fcu_iir::PhysicalLlvmType::Float64 => Self::Float64,
            fcu_iir::PhysicalLlvmType::Ptr => Self::Ptr,
            fcu_iir::PhysicalLlvmType::FnPtr => Self::FnPtr,
            fcu_iir::PhysicalLlvmType::Struct { fields, packed } => Self::Struct {
                fields: fields.iter().map(Self::from_physical).collect(),
                packed: *packed,
            },
            fcu_iir::PhysicalLlvmType::Array { elem, len } => Self::Array {
                elem: Box::new(Self::from_physical(elem)),
                len: *len,
            },
            fcu_iir::PhysicalLlvmType::Vector { elem, len } => Self::Vector {
                elem: Box::new(Self::from_physical(elem)),
                len: *len,
            },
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
    pub param_type_attrs: Vec<(u32, LlvmTypeParamAttr, ResolvedLlvmType)>,
    pub is_variadic: bool,
    pub is_weak: bool,
    /// Per-function LLVM `"target-features"` string lowered from `^attrs.compilation.target_feature(...)`.
    pub target_features: Option<String>,
}

/// Normalize and merge optional global target features (`self.options.attrs`) with optional
/// per-function `^attrs.compilation.target_feature(...)` strings into canonical LLVM syntax.
///
/// Bare feature names without a leading `+`/`-` are normalized to `+<feature>`, and per-function
/// entries are appended after global features so LLVM's left-to-right parser honors overrides.
pub(crate) fn merge_llvm_target_features(
    global: Option<&str>,
    per_fn: Option<&str>,
) -> Option<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut push_raw = |raw: &str| {
        for part in raw.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with('+') || trimmed.starts_with('-') {
                tokens.push(trimmed.to_owned());
            } else {
                tokens.push(format!("+{trimmed}"));
            }
        }
    };
    if let Some(g) = global {
        push_raw(g);
    }
    if let Some(f) = per_fn {
        push_raw(f);
    }
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(","))
    }
}

fn lower_c_abi_signature(
    fcu: &Fcu,
    call_conv: fcu_iir::CallConv,
    raw_params: &[TermId],
    raw_ret: TermId,
) -> (
    Vec<ResolvedLlvmType>,
    ResolvedLlvmType,
    Vec<(u32, LlvmTypeParamAttr, ResolvedLlvmType)>,
) {
    let mut param_tys = Vec::with_capacity(raw_params.len() + 2);
    let mut param_type_attrs = Vec::new();
    let (ret_class, param_classes) =
        fcu_iir::c_abi::classify_c_abi_signature(fcu, "", call_conv, raw_params, raw_ret);
    let ret_ty = match &ret_class {
        fcu_iir::c_abi::CAbiClass::Indirect { .. } => {
            param_tys.push(ResolvedLlvmType::Ptr);
            param_type_attrs.push((
                0u32,
                LlvmTypeParamAttr::SRet,
                ResolvedLlvmType::from_term(fcu, raw_ret),
            ));
            ResolvedLlvmType::Void
        }
        fcu_iir::c_abi::CAbiClass::Coerced { .. } => {
            let coerced_phys = ret_class.coerced_ret_type().expect("coerced ret");
            ResolvedLlvmType::from_physical(&coerced_phys)
        }
        fcu_iir::c_abi::CAbiClass::Direct => ResolvedLlvmType::from_term(fcu, raw_ret),
    };
    for (&p_term, p_class) in raw_params.iter().zip(param_classes.into_iter()) {
        match p_class {
            fcu_iir::c_abi::CAbiClass::Direct => {
                param_tys.push(ResolvedLlvmType::from_term(fcu, p_term));
            }
            fcu_iir::c_abi::CAbiClass::Indirect { byval, .. } => {
                let pidx = param_tys.len() as u32;
                param_tys.push(ResolvedLlvmType::Ptr);
                if byval {
                    param_type_attrs.push((
                        pidx,
                        LlvmTypeParamAttr::ByVal,
                        ResolvedLlvmType::from_term(fcu, p_term),
                    ));
                }
            }
            fcu_iir::c_abi::CAbiClass::Coerced { parts, .. } => {
                for part in &parts {
                    param_tys.push(ResolvedLlvmType::from_physical(part));
                }
            }
        }
    }
    (param_tys, ret_ty, param_type_attrs)
}

/// Maps per-caller `callee_idx` slots and cross-CGU `external_decls` to their exact
/// Frozen program-wide unit symbol & ABI index shared across parallel CGU workers
/// (`O(U)` built once instead of `O(M * U)` per missed CGU).
#[derive(Clone, Debug, Default)]
pub struct SharedUnitSymbolIndex {
    mono_to_unit: FxHashMap<(DeclId, Vec<u64>, fcu_iir::RuntimeEnvShapeId), usize>,
    by_symbol: FxHashMap<String, ResolvedCalleeSpec>,
    baseline_features: Vec<(String, bool)>,
}

impl SharedUnitSymbolIndex {
    /// Build the frozen read-only symbol index once over `all_units`.
    pub fn build(fcu: &Fcu, all_units: &[IirUnit]) -> Self {
        let mut mono_to_unit: FxHashMap<(DeclId, Vec<u64>, fcu_iir::RuntimeEnvShapeId), usize> =
            FxHashMap::with_capacity_and_hasher(all_units.len(), Default::default());
        let mut by_symbol: FxHashMap<String, ResolvedCalleeSpec> =
            FxHashMap::with_capacity_and_hasher(all_units.len(), Default::default());

        for (idx, u) in all_units.iter().enumerate() {
            let key = mono_lookup_key(fcu, u.key);
            mono_to_unit.entry(key).or_insert(idx);

            let ev_slots = if u.link_attrs.abi == fcu_iir::CallConv::FlurryFast {
                fcu_iir::collect_evidence_slots(fcu, u.effect_row)
            } else {
                Vec::new()
            };
            let ev_param_count: usize = ev_slots.iter().map(|s| s.param_count()).sum();
            let takes_ctx = usize::from(fcu_iir::unit_takes_exec_ctx(fcu, u));
            let (mut param_tys, ret_ty, param_type_attrs) = {
                let raw_params: Vec<TermId> = u.params.iter().map(|p| p.ty.core).collect();
                lower_c_abi_signature(fcu, u.link_attrs.abi, &raw_params, u.return_ty.core)
            };
            for ep in &u.env_params {
                param_tys.push(ResolvedLlvmType::from_term(fcu, ep.ty.core));
            }
            for _ in 0..(ev_param_count + takes_ctx) {
                param_tys.push(ResolvedLlvmType::Ptr);
            }
            by_symbol
                .entry(u.symbol.clone())
                .or_insert_with(|| ResolvedCalleeSpec {
                    symbol: u.symbol.clone(),
                    abi: u.link_attrs.abi,
                    param_tys: Some(param_tys),
                    ret_ty: Some(ret_ty),
                    param_type_attrs,
                    is_variadic: u.link_attrs.is_variadic,
                    is_weak: u.link_attrs.is_weak,
                    target_features: fcu.decls.target_features(u.key.decl),
                });
        }

        Self {
            mono_to_unit,
            by_symbol,
            baseline_features: fcu.target_features.clone(),
        }
    }
}

/// physical mangled symbols, calling conventions, and LLVM signatures.
#[derive(Clone, Debug, Default)]
pub struct CguSymbolResolver {
    /// Frozen program-wide unit symbol index shared across CGU workers.
    shared: Arc<SharedUnitSymbolIndex>,
    /// `caller_symbol -> Vec<ResolvedCalleeSpec>` indexed by `callee_idx`.
    caller_callees: FxHashMap<String, Vec<ResolvedCalleeSpec>>,
    /// External declarations outside `all_units` referenced by this CGU.
    extra_by_symbol: FxHashMap<String, ResolvedCalleeSpec>,
}

impl CguSymbolResolver {
    /// Construct a resolver for `cgu` from `fcu` and the complete `all_units` slice.
    pub fn build(fcu: &Fcu, cgu: &CguDescriptor, all_units: &[IirUnit]) -> Self {
        let shared = Arc::new(SharedUnitSymbolIndex::build(fcu, all_units));
        Self::build_with_shared(fcu, cgu, all_units, shared)
    }

    /// Construct a per-CGU resolver reusing a shared frozen [`SharedUnitSymbolIndex`]
    /// (only iterates units belonging to `cgu`).
    pub fn build_with_shared(
        fcu: &Fcu,
        cgu: &CguDescriptor,
        all_units: &[IirUnit],
        shared: Arc<SharedUnitSymbolIndex>,
    ) -> Self {
        let mut caller_callees: FxHashMap<String, Vec<ResolvedCalleeSpec>> =
            FxHashMap::with_capacity_and_hasher(
                cgu.unit_indices.len() + cgu.inline_imports.len(),
                Default::default(),
            );
        let mut extra_by_symbol: FxHashMap<String, ResolvedCalleeSpec> = FxHashMap::default();

        for &u_idx in cgu.unit_indices.iter().chain(&cgu.inline_imports) {
            let u = &all_units[u_idx];
            let mut resolved = Vec::with_capacity(u.callees.len());
            for &callee_key in &u.callees {
                let lookup = mono_lookup_key(fcu, callee_key);
                if let Some(&target_idx) = shared.mono_to_unit.get(&lookup) {
                    let target = &all_units[target_idx];
                    if let Some(spec) = shared.by_symbol.get(&target.symbol) {
                        resolved.push(spec.clone());
                        continue;
                    }
                }
                // External declaration outside `all_units` (e.g. libc `puts`/`write` or
                // runtime symbol): resolve name and calling convention from `fcu.decls`.
                let spec = resolve_external_decl_spec(fcu, callee_key);
                if !shared.by_symbol.contains_key(&spec.symbol) {
                    extra_by_symbol
                        .entry(spec.symbol.clone())
                        .or_insert_with(|| spec.clone());
                }
                resolved.push(spec);
            }
            caller_callees.insert(u.symbol.clone(), resolved);
        }

        Self {
            shared,
            caller_callees,
            extra_by_symbol,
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
        self.shared
            .by_symbol
            .get(symbol)
            .or_else(|| self.extra_by_symbol.get(symbol))
    }

    fn baseline_features(&self) -> &[(String, bool)] {
        &self.shared.baseline_features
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

    let flags = attrs.function_flags(flags);
    let is_c = flags.contains(DeclFlags::C_ABI)
        || flags.contains(DeclFlags::SYSTEM_ABI)
        || flags.contains(DeclFlags::STDCALL_ABI)
        || flags.contains(DeclFlags::WIN64_ABI)
        || flags.contains(DeclFlags::SYSV64_ABI)
        || attrs.contains(DeclAttrBits::EXPORT_C)
        || attrs.contains(DeclAttrBits::NO_MANGLE);

    let symbol = fcu_iir::symbol::fixed_name(fcu, key).unwrap_or_default();

    let decl_abi = fcu_iir::FunctionLinkAttrs::from_decl(flags, attrs, false).abi;

    // If the declaration has a concrete function signature in `fcu.decls.sigs`
    // (unwrapping `unsafe`/`pure`/`comptime`/NF function qualifiers), extract its
    // runtime parameter and return types; otherwise infer at the callsite.
    let (param_tys, ret_ty, param_type_attrs) = if fcu.pool.term_slice(key.type_args).is_empty() {
        fcu.decls
            .sigs
            .get(key.decl.0)
            .and_then(|sig| {
                let mut cur = sig.sig;
                for _ in 0..4 {
                    match fcu.pool.view(cur) {
                        TermData::Function { params, result } => {
                            let raw_params: Vec<TermId> = params
                                .into_iter()
                                .filter(|p| p.sort == fcu::Sort::Runtime)
                                .map(|p| p.ty)
                                .collect();
                            let (ptys, rty, tattrs) =
                                lower_c_abi_signature(fcu, decl_abi, &raw_params, result);
                            return Some((Some(ptys), Some(rty), tattrs));
                        }
                        TermData::PureFunction(inner)
                        | TermData::UnsafeFunction(inner)
                        | TermData::ComptimeFunction(inner)
                        | TermData::AbiFunction { inner, .. }
                        | TermData::NormalFormFunction { inner, .. } => cur = inner,
                        _ => break,
                    }
                }
                None
            })
            .unwrap_or((None, None, Vec::new()))
    } else {
        (None, None, Vec::new())
    };

    ResolvedCalleeSpec {
        symbol,
        abi: if flags.contains(DeclFlags::STDCALL_ABI) {
            CallConv::Stdcall
        } else if flags.contains(DeclFlags::WIN64_ABI) {
            CallConv::Win64
        } else if flags.contains(DeclFlags::SYSV64_ABI) {
            CallConv::Sysv64
        } else if flags.contains(DeclFlags::SYSTEM_ABI) {
            CallConv::System
        } else if is_c {
            CallConv::C
        } else {
            CallConv::FlurryFast
        },
        param_tys,
        ret_ty,
        param_type_attrs,
        is_variadic: flags.contains(DeclFlags::C_VARIADIC),
        is_weak: flags.contains(DeclFlags::WEAK_LINKAGE),
        target_features: fcu.decls.target_features(key.decl),
    }
}

// ── Cross-Platform Dynamic (`dlopen` / `LoadLibraryW`) Direct LLVM-C Backend ─

#[cfg(any(unix, windows))]
mod imp {
    mod dwarf;
    mod float;

    use comptime_runtime::ieee::IeeeFormat;

    use super::*;
    use std::ffi::{CStr, CString, c_char, c_double, c_int, c_uint, c_ulonglong, c_void};
    use std::process::Command;
    use std::ptr::null_mut;
    use std::sync::{Mutex, OnceLock, RwLock};

    #[cfg(unix)]
    mod dynlib {
        use std::ffi::{CStr, CString, c_char, c_int, c_void};
        use std::os::unix::ffi::OsStrExt;
        use std::path::Path;
        use std::ptr::null_mut;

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

        pub(super) fn open_library(path: &Path) -> *mut c_void {
            let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
                return null_mut();
            };
            unsafe { dlopen(c_path.as_ptr(), RTLD_NOW_LOCAL) }
        }

        pub(super) unsafe fn lookup_symbol(handle: *mut c_void, name: &CStr) -> *mut c_void {
            unsafe { dlsym(handle, name.as_ptr()) }
        }

        pub(super) unsafe fn close_library(handle: *mut c_void) {
            unsafe {
                dlclose(handle);
            }
        }
    }

    #[cfg(windows)]
    mod dynlib {
        use std::ffi::{CStr, c_char, c_int, c_void};
        use std::os::windows::ffi::OsStrExt;
        use std::path::Path;
        use std::ptr::null_mut;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;

            fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const c_char) -> *mut c_void;

            fn FreeLibrary(h_lib_module: *mut c_void) -> c_int;
        }

        pub(super) fn open_library(path: &Path) -> *mut c_void {
            let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
            if wide.contains(&0) {
                return null_mut();
            }
            wide.push(0);
            unsafe { LoadLibraryW(wide.as_ptr()) }
        }

        pub(super) unsafe fn lookup_symbol(handle: *mut c_void, name: &CStr) -> *mut c_void {
            unsafe { GetProcAddress(handle, name.as_ptr()) }
        }

        pub(super) unsafe fn close_library(handle: *mut c_void) {
            unsafe {
                FreeLibrary(handle);
            }
        }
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

    const LLVM_ASSEMBLY_FILE: c_int = 0;

    const LLVM_OBJECT_FILE: c_int = 1;

    const LLVM_VERIFIER_RETURN_STATUS: c_int = 2;

    const LLVM_C_CALL_CONV: c_uint = 0;

    const LLVM_X86_STDCALL_CALL_CONV: c_uint = 64;

    const LLVM_X86_64_SYSV_CALL_CONV: c_uint = 78;

    const LLVM_WIN64_CALL_CONV: c_uint = 79;

    const LLVM_FAST_CALL_CONV: c_uint = 8;

    const LLVM_COLD_CALL_CONV: c_uint = 9;

    const LLVM_EXTERNAL_LINKAGE: c_int = 0;

    const LLVM_AVAILABLE_EXTERNALLY_LINKAGE: c_int = 1;

    const LLVM_WEAK_ODR_LINKAGE: c_int = 6;

    const LLVM_INTERNAL_LINKAGE: c_int = 8;

    const LLVM_PRIVATE_LINKAGE: c_int = 9;

    const LLVM_EXTERNAL_WEAK_LINKAGE: c_int = 12;

    const LLVM_ATTRIBUTE_FUNCTION_INDEX: LLVMAttributeIndex = u32::MAX;

    // LLVMTypeKind
    const LLVM_VOID_TYPE_KIND: c_int = 0;

    const LLVM_HALF_TYPE_KIND: c_int = 1;

    const LLVM_FLOAT_TYPE_KIND: c_int = 2;

    const LLVM_DOUBLE_TYPE_KIND: c_int = 3;

    const LLVM_INTEGER_TYPE_KIND: c_int = 8;

    const LLVM_STRUCT_TYPE_KIND: c_int = 10;

    const LLVM_ARRAY_TYPE_KIND: c_int = 11;

    const LLVM_POINTER_TYPE_KIND: c_int = 12;

    const LLVM_VECTOR_TYPE_KIND: c_int = 13;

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

    const LLVM_REAL_UNO: c_int = 8;

    const LLVM_REAL_UNE: c_int = 14;

    // ── Resolved LLVM-C Symbol Table ─────────────────────────────────────────

    struct BuilderSymbols {
        // Context / Module / Builder
        context_create: unsafe extern "C" fn() -> LLVMContextRef,
        context_dispose: unsafe extern "C" fn(LLVMContextRef),
        is_multithreaded: unsafe extern "C" fn() -> LLVMBool,
        get_version: Option<unsafe extern "C" fn(*mut c_uint, *mut c_uint, *mut c_uint)>,
        dispose_message: unsafe extern "C" fn(*mut c_char),

        module_create_with_name_in_context:
            unsafe extern "C" fn(*const c_char, LLVMContextRef) -> LLVMModuleRef,
        dispose_module: unsafe extern "C" fn(LLVMModuleRef),
        verify_module: unsafe extern "C" fn(LLVMModuleRef, c_int, *mut *mut c_char) -> LLVMBool,
        print_module_to_string: unsafe extern "C" fn(LLVMModuleRef) -> *mut c_char,
        set_target: unsafe extern "C" fn(LLVMModuleRef, *const c_char),
        set_data_layout: unsafe extern "C" fn(LLVMModuleRef, *const c_char),
        append_module_inline_asm: unsafe extern "C" fn(LLVMModuleRef, *const c_char, usize),

        create_builder_in_context: unsafe extern "C" fn(LLVMContextRef) -> LLVMBuilderRef,
        dispose_builder: unsafe extern "C" fn(LLVMBuilderRef),
        position_builder_at_end: unsafe extern "C" fn(LLVMBuilderRef, LLVMBasicBlockRef),
        position_builder_before: unsafe extern "C" fn(LLVMBuilderRef, LLVMValueRef),
        get_insert_block: unsafe extern "C" fn(LLVMBuilderRef) -> LLVMBasicBlockRef,
        get_basic_block_parent: unsafe extern "C" fn(LLVMBasicBlockRef) -> LLVMValueRef,
        get_entry_basic_block: unsafe extern "C" fn(LLVMValueRef) -> LLVMBasicBlockRef,
        get_first_instruction: unsafe extern "C" fn(LLVMBasicBlockRef) -> LLVMValueRef,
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
        count_struct_element_types: unsafe extern "C" fn(LLVMTypeRef) -> c_uint,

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
        create_type_attribute:
            unsafe extern "C" fn(LLVMContextRef, c_uint, LLVMTypeRef) -> LLVMAttributeRef,
        create_string_attribute: unsafe extern "C" fn(
            LLVMContextRef,
            *const c_char,
            c_uint,
            *const c_char,
            c_uint,
        ) -> LLVMAttributeRef,
        add_attribute_at_index:
            unsafe extern "C" fn(LLVMValueRef, LLVMAttributeIndex, LLVMAttributeRef),
        add_call_site_attribute:
            unsafe extern "C" fn(LLVMValueRef, LLVMAttributeIndex, LLVMAttributeRef),

        // Constants & Globals
        const_int: unsafe extern "C" fn(LLVMTypeRef, c_ulonglong, LLVMBool) -> LLVMValueRef,
        const_real: unsafe extern "C" fn(LLVMTypeRef, c_double) -> LLVMValueRef,
        const_bit_cast: unsafe extern "C" fn(LLVMValueRef, LLVMTypeRef) -> LLVMValueRef,
        const_null: unsafe extern "C" fn(LLVMTypeRef) -> LLVMValueRef,
        const_array: unsafe extern "C" fn(LLVMTypeRef, *mut LLVMValueRef, c_uint) -> LLVMValueRef,
        const_struct_in_context: unsafe extern "C" fn(
            LLVMContextRef,
            *mut LLVMValueRef,
            c_uint,
            LLVMBool,
        ) -> LLVMValueRef,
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
        set_thread_local: unsafe extern "C" fn(LLVMValueRef, LLVMBool),
        set_section: unsafe extern "C" fn(LLVMValueRef, *const c_char),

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
        build_udiv: unsafe extern "C" fn(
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
        build_urem: unsafe extern "C" fn(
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
        build_xor: unsafe extern "C" fn(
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
        build_ashr: unsafe extern "C" fn(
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
        build_fp_to_ui: unsafe extern "C" fn(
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
        build_ui_to_fp: unsafe extern "C" fn(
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
        build_select: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_gep2: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMTypeRef,
            LLVMValueRef,
            *mut LLVMValueRef,
            c_uint,
            *const c_char,
        ) -> LLVMValueRef,
        get_inline_asm: unsafe extern "C" fn(
            LLVMTypeRef,
            *const c_char,
            usize,
            *const c_char,
            usize,
            LLVMBool,
            LLVMBool,
            c_int,
            LLVMBool,
        ) -> LLVMValueRef,
        set_volatile: unsafe extern "C" fn(LLVMValueRef, LLVMBool),
        set_alignment: unsafe extern "C" fn(LLVMValueRef, c_uint),
        set_ordering: unsafe extern "C" fn(LLVMValueRef, c_int),
        build_fence:
            unsafe extern "C" fn(LLVMBuilderRef, c_int, LLVMBool, *const c_char) -> LLVMValueRef,
        build_atomic_rmw: unsafe extern "C" fn(
            LLVMBuilderRef,
            c_int,
            LLVMValueRef,
            LLVMValueRef,
            c_int,
            LLVMBool,
        ) -> LLVMValueRef,
        build_atomic_cmpxchg: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            LLVMValueRef,
            c_int,
            c_int,
            LLVMBool,
        ) -> LLVMValueRef,
        vector_type: unsafe extern "C" fn(LLVMTypeRef, c_uint) -> LLVMTypeRef,
        get_element_type: unsafe extern "C" fn(LLVMTypeRef) -> LLVMTypeRef,
        get_vector_size: unsafe extern "C" fn(LLVMTypeRef) -> c_uint,
        build_extract_element: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_insert_element: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        build_shuffle_vector: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        const_vector: unsafe extern "C" fn(*mut LLVMValueRef, c_uint) -> LLVMValueRef,
        count_param_types: unsafe extern "C" fn(LLVMTypeRef) -> c_uint,
        get_param_types: unsafe extern "C" fn(LLVMTypeRef, *mut LLVMTypeRef),
        struct_get_type_at_index: unsafe extern "C" fn(LLVMTypeRef, c_uint) -> LLVMTypeRef,

        // Control Flow, Calls & Intrinsics
        build_br: unsafe extern "C" fn(LLVMBuilderRef, LLVMBasicBlockRef) -> LLVMValueRef,
        build_cond_br: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMBasicBlockRef,
            LLVMBasicBlockRef,
        ) -> LLVMValueRef,
        build_switch: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMBasicBlockRef,
            c_uint,
        ) -> LLVMValueRef,
        add_case: unsafe extern "C" fn(LLVMValueRef, LLVMValueRef, LLVMBasicBlockRef),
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
        handle: *mut c_void,
        lib_path: PathBuf,
        major_version: u16,
        exact_version: Option<(u32, u32, u32)>,
        bindir_hint: Option<PathBuf>,
        opt_binary: OnceLock<Result<PathBuf, String>>,
        sym: BuilderSymbols,
        single_thread_lock: Option<Mutex<()>>,
        layout_cache: RwLock<FxHashMap<String, TargetLayout>>,
    }

    // SAFETY: All function pointers reside in a permanently loaded `libLLVM` shared
    // object initialized once before publication. Each CGU creates its own isolated
    // `LLVMContextRef`/`LLVMModuleRef`/`LLVMBuilderRef`/`LLVMTargetMachineRef`, and
    // `single_thread_lock` serializes calls if `LLVMIsMultithreaded() == 0`.
    unsafe impl Send for LlvmBuilderEngine {}

    unsafe impl Sync for LlvmBuilderEngine {}

    unsafe fn resolve_symbol<T>(handle: *mut c_void, name: &CStr) -> Option<T> {
        let ptr = unsafe { dynlib::lookup_symbol(handle, name) };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: Both POSIX `dlsym` and Win32 `GetProcAddress` return a pointer-sized
        // symbol address compatible with `extern "C" fn` pointers.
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
        bindir_hint: Option<&Path>,
    ) -> Option<&'static LlvmBuilderEngine> {
        static LOAD_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        static LIB_CACHE: OnceLock<RwLock<FxHashMap<PathBuf, Option<&'static LlvmBuilderEngine>>>> =
            OnceLock::new();

        let cache = LIB_CACHE.get_or_init(|| RwLock::new(FxHashMap::default()));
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

        let loaded = load_library_uncached(canonical_lib_path, major_hint, bindir_hint);
        if let Ok(mut guard) = cache.write() {
            guard.insert(canonical_lib_path.to_path_buf(), loaded);
        }
        loaded
    }

    fn load_library_uncached(
        canonical_lib_path: &Path,
        major_hint: Option<&str>,
        bindir_hint: Option<&Path>,
    ) -> Option<&'static LlvmBuilderEngine> {
        let handle = dynlib::open_library(canonical_lib_path);
        if handle.is_null() {
            return None;
        }

        macro_rules! sym {
            ($name:literal) => {
                match unsafe { resolve_symbol(handle, $name) } {
                    Some(f) => f,
                    None => {
                        unsafe { dynlib::close_library(handle) };
                        return None;
                    }
                }
            };
        }

        let sym = BuilderSymbols {
            context_create: sym!(c"LLVMContextCreate"),
            context_dispose: sym!(c"LLVMContextDispose"),
            is_multithreaded: sym!(c"LLVMIsMultithreaded"),
            get_version: unsafe { resolve_symbol(handle, c"LLVMGetVersion") },
            dispose_message: sym!(c"LLVMDisposeMessage"),

            module_create_with_name_in_context: sym!(c"LLVMModuleCreateWithNameInContext"),
            dispose_module: sym!(c"LLVMDisposeModule"),
            verify_module: sym!(c"LLVMVerifyModule"),
            print_module_to_string: sym!(c"LLVMPrintModuleToString"),
            set_target: sym!(c"LLVMSetTarget"),
            set_data_layout: sym!(c"LLVMSetDataLayout"),
            append_module_inline_asm: sym!(c"LLVMAppendModuleInlineAsm"),

            create_builder_in_context: sym!(c"LLVMCreateBuilderInContext"),
            dispose_builder: sym!(c"LLVMDisposeBuilder"),
            position_builder_at_end: sym!(c"LLVMPositionBuilderAtEnd"),
            position_builder_before: sym!(c"LLVMPositionBuilderBefore"),
            get_insert_block: sym!(c"LLVMGetInsertBlock"),
            get_basic_block_parent: sym!(c"LLVMGetBasicBlockParent"),
            get_entry_basic_block: sym!(c"LLVMGetEntryBasicBlock"),
            get_first_instruction: sym!(c"LLVMGetFirstInstruction"),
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
            count_struct_element_types: sym!(c"LLVMCountStructElementTypes"),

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
            create_type_attribute: sym!(c"LLVMCreateTypeAttribute"),
            create_string_attribute: sym!(c"LLVMCreateStringAttribute"),
            add_attribute_at_index: sym!(c"LLVMAddAttributeAtIndex"),
            add_call_site_attribute: sym!(c"LLVMAddCallSiteAttribute"),

            const_int: sym!(c"LLVMConstInt"),
            const_real: sym!(c"LLVMConstReal"),
            const_bit_cast: sym!(c"LLVMConstBitCast"),
            const_null: sym!(c"LLVMConstNull"),
            const_array: sym!(c"LLVMConstArray"),
            const_struct_in_context: sym!(c"LLVMConstStructInContext"),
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
            set_thread_local: sym!(c"LLVMSetThreadLocal"),
            set_section: sym!(c"LLVMSetSection"),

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
            build_udiv: sym!(c"LLVMBuildUDiv"),
            build_srem: sym!(c"LLVMBuildSRem"),
            build_urem: sym!(c"LLVMBuildURem"),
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
            build_xor: sym!(c"LLVMBuildXor"),
            build_shl: sym!(c"LLVMBuildShl"),
            build_lshr: sym!(c"LLVMBuildLShr"),
            build_ashr: sym!(c"LLVMBuildAShr"),

            build_trunc: sym!(c"LLVMBuildTrunc"),
            build_zext: sym!(c"LLVMBuildZExt"),
            build_sext: sym!(c"LLVMBuildSExt"),
            build_fp_to_si: sym!(c"LLVMBuildFPToSI"),
            build_fp_to_ui: sym!(c"LLVMBuildFPToUI"),
            build_si_to_fp: sym!(c"LLVMBuildSIToFP"),
            build_ui_to_fp: sym!(c"LLVMBuildUIToFP"),
            build_fp_trunc: sym!(c"LLVMBuildFPTrunc"),
            build_fp_ext: sym!(c"LLVMBuildFPExt"),
            build_ptr_to_int: sym!(c"LLVMBuildPtrToInt"),
            build_int_to_ptr: sym!(c"LLVMBuildIntToPtr"),
            build_bit_cast: sym!(c"LLVMBuildBitCast"),
            build_select: sym!(c"LLVMBuildSelect"),
            build_gep2: sym!(c"LLVMBuildGEP2"),
            get_inline_asm: sym!(c"LLVMGetInlineAsm"),
            set_volatile: sym!(c"LLVMSetVolatile"),
            set_alignment: sym!(c"LLVMSetAlignment"),
            set_ordering: sym!(c"LLVMSetOrdering"),
            build_fence: sym!(c"LLVMBuildFence"),
            build_atomic_rmw: sym!(c"LLVMBuildAtomicRMW"),
            build_atomic_cmpxchg: sym!(c"LLVMBuildAtomicCmpXchg"),
            vector_type: sym!(c"LLVMVectorType"),
            get_element_type: sym!(c"LLVMGetElementType"),
            get_vector_size: sym!(c"LLVMGetVectorSize"),
            build_extract_element: sym!(c"LLVMBuildExtractElement"),
            build_insert_element: sym!(c"LLVMBuildInsertElement"),
            build_shuffle_vector: sym!(c"LLVMBuildShuffleVector"),
            const_vector: sym!(c"LLVMConstVector"),
            count_param_types: sym!(c"LLVMCountParamTypes"),
            get_param_types: sym!(c"LLVMGetParamTypes"),
            struct_get_type_at_index: sym!(c"LLVMStructGetTypeAtIndex"),

            build_br: sym!(c"LLVMBuildBr"),
            build_cond_br: sym!(c"LLVMBuildCondBr"),
            build_switch: sym!(c"LLVMBuildSwitch"),
            add_case: sym!(c"LLVMAddCase"),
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

        if !crate::host::tools::llvm_capi::with_llvm_target_init_lock(|| {
            if !initialize_all_targets(handle) {
                return false;
            }
            // Disable FastISel at -O0 globally (matching `llvm_capi.rs` and `llc -fast-isel=0`).
            if let Some(parse_cli_opts) = unsafe {
                resolve_symbol::<unsafe extern "C" fn(c_int, *const *const c_char, *const c_char)>(
                    handle,
                    c"LLVMParseCommandLineOptions",
                )
            } {
                crate::host::tools::llvm_capi::init_llvm_cli_opts_once(parse_cli_opts);
            }
            true
        }) {
            return None;
        }

        let multithreaded = unsafe { (sym.is_multithreaded)() } != 0;
        let exact_version = sym.get_version.and_then(|get_ver| {
            let mut major: c_uint = 0;
            let mut minor: c_uint = 0;
            let mut patch: c_uint = 0;
            unsafe { get_ver(&mut major, &mut minor, &mut patch) };
            (major >= 15).then_some((major, minor, patch))
        });
        let major_version = exact_version
            .map(|(m, _, _)| m as u16)
            .unwrap_or_else(|| infer_major_version(canonical_lib_path, major_hint));
        let engine = Box::leak(Box::new(LlvmBuilderEngine {
            handle,
            lib_path: canonical_lib_path.to_path_buf(),
            major_version,
            exact_version,
            bindir_hint: bindir_hint.map(Path::to_path_buf),
            opt_binary: OnceLock::new(),
            sym,
            single_thread_lock: if multithreaded {
                None
            } else {
                Some(Mutex::new(()))
            },
            layout_cache: RwLock::new(FxHashMap::default()),
        }));
        Some(engine)
    }

    fn find_libllvm_candidates(libdir: &Path, major_version: Option<&str>) -> Vec<PathBuf> {
        let mut candidates = Vec::new();
        #[cfg(target_os = "windows")]
        {
            let mut search_dirs = vec![libdir.to_path_buf()];
            if let Some(parent) = libdir.parent() {
                let sibling_bin = parent.join("bin");
                if sibling_bin.is_dir() && sibling_bin != libdir {
                    search_dirs.push(sibling_bin);
                }
            }
            for dir in &search_dirs {
                candidates.push(dir.join("LLVM-C.dll"));
                if let Some(major) = major_version {
                    candidates.push(dir.join(format!("libLLVM-{major}.dll")));
                    candidates.push(dir.join(format!("LLVM-{major}.dll")));
                }
                candidates.push(dir.join("libLLVM.dll"));
                if let Ok(entries) = std::fs::read_dir(dir) {
                    let mut extra: Vec<PathBuf> = entries
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            p.file_name()
                                .and_then(|n| n.to_str())
                                .map(|name| {
                                    let lower = name.to_ascii_lowercase();
                                    lower.ends_with(".dll")
                                        && (lower.starts_with("libllvm-")
                                            || lower.starts_with("llvm-c")
                                            || lower.starts_with("llvm-"))
                                })
                                .unwrap_or(false)
                        })
                        .collect();
                    extra.sort();
                    candidates.extend(extra);
                }
            }
        }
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
        #[cfg(all(unix, not(target_os = "macos")))]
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

    fn parse_llvm_version_triple(text: &str) -> Option<(u32, u32, u32)> {
        let marker = "LLVM version ";
        let idx = text.find(marker)?;
        let rest = &text[idx + marker.len()..];
        let token = rest
            .split(|c: char| !(c.is_ascii_digit() || c == '.'))
            .next()?;
        let mut parts = token.split('.');
        let major: u32 = parts.next()?.parse().ok()?;
        let minor: u32 = parts.next().unwrap_or("0").parse().ok()?;
        let patch: u32 = parts.next().unwrap_or("0").parse().ok()?;
        Some((major, minor, patch))
    }

    fn probe_opt_version(opt_path: &Path) -> Option<(u32, u32, u32)> {
        let out = Command::new(opt_path)
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        parse_llvm_version_triple(&stdout).or_else(|| {
            let stderr = String::from_utf8_lossy(&out.stderr);
            parse_llvm_version_triple(&stderr)
        })
    }

    struct PrivateTempFile {
        path: PathBuf,
    }

    impl PrivateTempFile {
        fn create_with_bytes(prefix: &str, ext: &str, bytes: &[u8]) -> Result<Self, String> {
            use std::io::Write;

            static NEXT_SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir();
            let pid = std::process::id();
            for _ in 0..1024 {
                let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
                let path = dir.join(format!(".{prefix}-{pid}-{seq}.{ext}"));
                let mut opts = std::fs::OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600);
                }
                match opts.open(&path) {
                    Ok(mut file) => {
                        let guard = Self { path };
                        file.write_all(bytes).map_err(|e| {
                            format!(
                                "failed to write ThinLTO temporary bitcode {}: {e}",
                                guard.path.display()
                            )
                        })?;
                        file.flush().map_err(|e| {
                            format!(
                                "failed to flush ThinLTO temporary bitcode {}: {e}",
                                guard.path.display()
                            )
                        })?;
                        return Ok(guard);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => {
                        return Err(format!(
                            "failed to create ThinLTO temporary bitcode {}: {e}",
                            path.display()
                        ));
                    }
                }
            }
            Err("failed to allocate unique temporary file for ThinLTO summary emission".into())
        }
    }

    impl Drop for PrivateTempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    fn query_llvm_config_dirs_and_major(
        llvm_config: &Path,
    ) -> Option<(Option<PathBuf>, PathBuf, Option<String>)> {
        let parse_major = |raw_ver: Option<&str>| -> Option<String> {
            raw_ver.and_then(|v| {
                let first = v.split('.').next()?;
                (!first.is_empty() && first.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| first.to_owned())
            })
        };

        if let Ok(out) = Command::new(llvm_config)
            .args(["--bindir", "--libdir", "--version"])
            .output()
            && out.status.success()
            && let Ok(text) = std::str::from_utf8(&out.stdout)
        {
            let lines: Vec<&str> = text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
            if lines.len() >= 3
                && let Ok(canonical_lib) = std::fs::canonicalize(lines[1])
                && canonical_lib.is_dir()
            {
                let bindir = std::fs::canonicalize(lines[0]).ok().filter(|p| p.is_dir());
                return Some((bindir, canonical_lib, parse_major(Some(lines[2]))));
            }
        }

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
        Some((None, canonical_lib, parse_major(raw_ver)))
    }

    impl LlvmBuilderEngine {
        /// Load `libLLVM` from an explicit library directory.
        pub fn load_from_libdir(
            libdir: &Path,
            major_version: Option<&str>,
        ) -> Option<&'static Self> {
            let sibling_bin = libdir
                .parent()
                .map(|p| p.join("bin"))
                .filter(|p| p.is_dir());
            Self::load_from_libdir_with_bindir(libdir, major_version, sibling_bin.as_deref())
        }

        fn load_from_libdir_with_bindir(
            libdir: &Path,
            major_version: Option<&str>,
            bindir_hint: Option<&Path>,
        ) -> Option<&'static Self> {
            let canonical_libdir = std::fs::canonicalize(libdir).ok()?;
            if !canonical_libdir.is_dir() {
                return None;
            }
            let derived_bindir = bindir_hint.map(Path::to_path_buf).or_else(|| {
                canonical_libdir
                    .parent()
                    .map(|p| p.join("bin"))
                    .filter(|p| p.is_dir())
            });
            let mut seen = Vec::new();
            for candidate in find_libllvm_candidates(&canonical_libdir, major_version) {
                let Ok(canonical_lib) = std::fs::canonicalize(&candidate) else {
                    continue;
                };
                if !canonical_lib.is_file() || seen.contains(&canonical_lib) {
                    continue;
                }
                seen.push(canonical_lib.clone());
                if let Some(engine) =
                    load_library(&canonical_lib, major_version, derived_bindir.as_deref())
                {
                    return Some(engine);
                }
            }
            None
        }

        /// Discover and load `libLLVM` matching `toolchain.llvm_config` (falling back to
        /// common system LLVM 21/20/19 library paths if `llvm-config` is unavailable).
        pub fn load_for_toolchain(toolchain: &Toolchain) -> Result<&'static Self, String> {
            if let Some((bindir, libdir, major)) =
                query_llvm_config_dirs_and_major(&toolchain.llvm_config)
                && let Some(engine) =
                    Self::load_from_libdir_with_bindir(&libdir, major.as_deref(), bindir.as_deref())
            {
                return Ok(engine);
            }
            // Fallback probe for standard LLVM installations.
            #[cfg(windows)]
            {
                if let Ok(explicit_lib) = std::env::var("LUNA_LLVM_LIB")
                    && let Ok(canonical) = std::fs::canonicalize(&explicit_lib)
                    && canonical.is_file()
                    && let Some(engine) = load_library(&canonical, None, None)
                {
                    return Ok(engine);
                }
                for env_var in ["LLVM_SYS_210_PREFIX", "LLVM_PREFIX"] {
                    if let Ok(prefix) = std::env::var(env_var) {
                        let p = PathBuf::from(prefix);
                        let bin_hint = p.join("bin");
                        for sub in ["bin", "lib"] {
                            if let Some(engine) = Self::load_from_libdir_with_bindir(
                                &p.join(sub),
                                None,
                                bin_hint.is_dir().then_some(bin_hint.as_path()),
                            ) {
                                return Ok(engine);
                            }
                        }
                    }
                }
                for (dir, major) in [
                    (r"C:\Program Files\LLVM\bin", None),
                    (r"C:\Program Files\LLVM\lib", None),
                    (r"C:\msys64\clang64\bin", None),
                    (r"C:\msys64\ucrt64\bin", None),
                    (r"C:\msys64\mingw64\bin", None),
                ] {
                    if let Some(engine) = Self::load_from_libdir(Path::new(dir), major) {
                        return Ok(engine);
                    }
                }
            }
            #[cfg(unix)]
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

        /// Resolve and cache an `opt` binary matching this loaded `libLLVM` release
        /// for emitting ThinLTO `GLOBALVAL_SUMMARY_BLOCK` + `HASH` bitcode records.
        pub fn resolve_opt_binary(&self) -> Result<&Path, String> {
            self.opt_binary
                .get_or_init(|| self.discover_opt_binary())
                .as_deref()
                .map_err(Clone::clone)
        }

        fn discover_opt_binary(&self) -> Result<PathBuf, String> {
            #[cfg(windows)]
            let opt_name = "opt.exe";
            #[cfg(not(windows))]
            let opt_name = "opt";

            let mut candidates: Vec<PathBuf> = Vec::new();
            let mut push_unique = |p: PathBuf| {
                if p.is_file() && !candidates.contains(&p) {
                    candidates.push(p);
                }
            };

            if let Ok(explicit) = std::env::var("LUNA_LLVM_OPT")
                && !explicit.is_empty()
            {
                push_unique(PathBuf::from(explicit));
            }
            if let Some(ref bindir) = self.bindir_hint {
                push_unique(bindir.join(opt_name));
            }
            if let Some(lib_parent) = self.lib_path.parent().and_then(|p| p.parent()) {
                push_unique(lib_parent.join("bin").join(opt_name));
            }

            let major = self.major_version;
            #[cfg(unix)]
            {
                for dir in [
                    format!("/usr/lib/llvm{major}/bin"),
                    format!("/usr/lib/llvm-{major}/bin"),
                    format!("/opt/homebrew/opt/llvm@{major}/bin"),
                    "/opt/homebrew/opt/llvm/bin".to_string(),
                ] {
                    push_unique(PathBuf::from(dir).join(opt_name));
                }
            }

            if let Some(path_env) = std::env::var_os("PATH") {
                #[cfg(windows)]
                let versioned_opt = format!("opt-{major}.exe");
                #[cfg(not(windows))]
                let versioned_opt = format!("opt-{major}");

                for dir in std::env::split_paths(&path_env) {
                    push_unique(dir.join(&versioned_opt));
                }
                for dir in std::env::split_paths(&path_env) {
                    push_unique(dir.join(opt_name));
                }
            }

            let mut same_major: Option<PathBuf> = None;
            let mut newer_major: Option<PathBuf> = None;
            for cand in candidates {
                let Some(ver) = probe_opt_version(&cand) else {
                    continue;
                };
                if let Some(exact) = self.exact_version
                    && ver == exact
                {
                    return Ok(cand);
                }
                if ver.0 == u32::from(major) {
                    if same_major.is_none() {
                        same_major = Some(cand);
                    }
                } else if ver.0 > u32::from(major) && newer_major.is_none() {
                    newer_major = Some(cand);
                }
            }

            if let Some(p) = same_major.or(newer_major) {
                return Ok(p);
            }

            Err(format!(
                "cannot find an LLVM `opt` binary compatible with loaded libLLVM {major} ({}) \
                 to emit ThinLTO GLOBALVAL_SUMMARY_BLOCK bitcode",
                self.lib_path.display()
            ))
        }

        /// Re-encode serialized LLVM bitcode with a ThinLTO `GLOBALVAL_SUMMARY_BLOCK` and
        /// SHA-1 `MODULE_CODE_HASH` via the matching `opt` tool (since LLVM-C's
        /// `LLVMWriteBitcodeToMemoryBuffer` omits module summary indices and hashes).
        pub(crate) fn emit_thinlto_bitcode_with_summary(
            &self,
            raw_bc: &[u8],
            verify_module: bool,
        ) -> Result<Vec<u8>, String> {
            let opt_path = self.resolve_opt_binary()?;
            let temp_in = PrivateTempFile::create_with_bytes("luna-thinlto-in", "bc", raw_bc)?;
            let mut cmd = Command::new(opt_path);
            cmd.arg("-passes=no-op-module")
                .arg("-module-summary")
                .arg("-module-hash");
            if !verify_module {
                cmd.arg("-disable-verify");
            }
            cmd.arg(&temp_in.path)
                .arg("-o")
                .arg("-")
                .stdin(std::process::Stdio::null());

            let output = cmd.output().map_err(|e| {
                format!(
                    "failed to invoke `{}` for ThinLTO summary emission: {e}",
                    opt_path.display()
                )
            })?;
            drop(temp_in);

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(format!(
                    "`{}` -module-summary -module-hash failed ({}): {}",
                    opt_path.display(),
                    output.status,
                    stderr.trim()
                ));
            }

            validate_artifact_bytes(
                &output.stdout,
                "CGU ThinLTO bitcode",
                ArtifactKind::LlvmBitcode,
            )?;
            if !bitcode_has_thinlto_summary_and_hash(&output.stdout) {
                return Err(format!(
                    "ThinLTO bitcode emitted by `{}` is missing GLOBALVAL_SUMMARY_BLOCK or MODULE_CODE_HASH",
                    opt_path.display()
                ));
            }
            Ok(output.stdout)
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
        ret_ty: LLVMTypeRef,
        ret_is_void: bool,
        call_conv: c_uint,
        target_features: Option<String>,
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

    fn ieee_format(kind: c_int) -> Option<IeeeFormat> {
        match kind {
            LLVM_HALF_TYPE_KIND => Some(IeeeFormat::F16),
            LLVM_BFLOAT_TYPE_KIND => Some(IeeeFormat::Bf16),
            LLVM_FLOAT_TYPE_KIND => Some(IeeeFormat::F32),
            LLVM_DOUBLE_TYPE_KIND => Some(IeeeFormat::F64),
            _ => None,
        }
    }

    struct ActiveModule {
        little_endian: Option<bool>,
        debug: Option<dwarf::Session>,
        // Drop order is load-bearing: `entry_builder`/`builder` -> `module` -> `target_machine` -> `context`!
        _module_name: String,
        effective_triple: String,
        builder: LLVMBuilderRef,
        entry_builder: LLVMBuilderRef,
        module: LLVMModuleRef,
        target_machine: LLVMTargetMachineRef,
        context: LLVMContextRef,
        engine: &'static LlvmBuilderEngine,
    }

    impl ActiveModule {
        /// Work on complete IEEE encodings. This keeps nextafter in the source
        /// format and avoids incorrect masked selects on some x86 LLVM backends
        /// for `llvm.minimumnum` and `llvm.maximumnum` at -O0.
        fn ordered_float_pair(
            &self,
            a: LLVMValueRef,
            b: LLVMValueRef,
            op: &str,
            name: *const c_char,
        ) -> Option<LLVMValueRef> {
            let sym = &self.engine.sym;
            let builder = self.builder;
            unsafe {
                let ft = (sym.type_of)(a);
                let fmt = ieee_format((sym.get_type_kind)(ft))?;
                if ft != (sym.type_of)(b) {
                    return None;
                }
                let it = (sym.int_type_in_context)(self.context, fmt.width());
                let constant = |n| (sym.const_int)(it, n, 0);
                let cmp = |pred, x, y| (sym.build_icmp)(builder, pred, x, y, c"fp.cmp".as_ptr());
                let select =
                    |cond, t, f| (sym.build_select)(builder, cond, t, f, c"fp.sel".as_ptr());
                let sign = constant(fmt.sign_mask());
                let mag = constant(fmt.sign_mask() - 1);
                let decode = |v| {
                    let raw = (sym.build_bit_cast)(builder, v, it, c"fp.bits".as_ptr());
                    let abs = (sym.build_and)(builder, raw, mag, c"fp.abs".as_ptr());
                    let nan = cmp(LLVM_INT_UGT, abs, constant(fmt.infinity()));
                    (raw, abs, nan)
                };
                let (x, ax, nx) = decode(a);
                let (y, ay, ny) = decode(b);
                let zero = constant(0);
                let quiet_nan = constant(fmt.quiet_nan());
                let bits = if op == "nextafter" {
                    // Move toward zero when signs differ or magnitude decreases.
                    // Both encodings of zero compare equal and return y.
                    let sx = (sym.build_and)(builder, x, sign, c"fp.sx".as_ptr());
                    let sy = (sym.build_and)(builder, y, sign, c"fp.sy".as_ptr());
                    let down = (sym.build_or)(
                        builder,
                        cmp(LLVM_INT_NE, sx, sy),
                        cmp(LLVM_INT_UGT, ax, ay),
                        c"fp.down".as_ptr(),
                    );
                    let delta = select(down, constant(u64::MAX), constant(1));
                    let step = (sym.build_add)(builder, x, delta, c"fp.step".as_ptr());
                    let from_zero = (sym.build_or)(builder, sy, constant(1), c"fp.tiny".as_ptr());
                    let at_zero = select(cmp(LLVM_INT_EQ, ay, zero), y, from_zero);
                    let moving = select(cmp(LLVM_INT_EQ, ax, zero), at_zero, step);
                    let value = select(cmp(LLVM_INT_EQ, x, y), y, moving);
                    let nan = (sym.build_or)(builder, nx, ny, c"fp.nan".as_ptr());
                    select(nan, quiet_nan, value)
                } else {
                    // Signed integer order on these keys puts -0 below +0.
                    let key = |raw| {
                        let flip = select(cmp(LLVM_INT_SLT, raw, zero), mag, zero);
                        (sym.build_xor)(builder, raw, flip, c"fp.key".as_ptr())
                    };
                    let pred = if op == "minimumnum" {
                        LLVM_INT_SLT
                    } else {
                        LLVM_INT_SGT
                    };
                    let ordered = select(cmp(pred, key(x), key(y)), x, y);
                    select(nx, select(ny, quiet_nan, y), select(ny, x, ordered))
                };
                Some((sym.build_bit_cast)(builder, bits, ft, name))
            }
        }

        /// Always hoist fixed-size `alloca` instructions to the start of the active
        /// function's entry basic block using `entry_builder` so loops never execute
        /// dynamic stack allocations (`sub %rsp`) and LLVM `mem2reg`/`SROA` can promote
        /// all temporary slots to SSA registers.
        #[inline]
        unsafe fn build_entry_alloca(
            &self,
            elem_ty: LLVMTypeRef,
            c_name: *const c_char,
        ) -> LLVMValueRef {
            let sym = &self.engine.sym;
            let cur_bb = unsafe { (sym.get_insert_block)(self.builder) };
            if !cur_bb.is_null() {
                let func = unsafe { (sym.get_basic_block_parent)(cur_bb) };
                if !func.is_null() {
                    let entry_bb = unsafe { (sym.get_entry_basic_block)(func) };
                    if !entry_bb.is_null() {
                        let first_inst = unsafe { (sym.get_first_instruction)(entry_bb) };
                        if !first_inst.is_null() {
                            unsafe {
                                (sym.position_builder_before)(self.entry_builder, first_inst)
                            };
                        } else {
                            unsafe { (sym.position_builder_at_end)(self.entry_builder, entry_bb) };
                        }
                        // Positioning before an instruction copies its debug location.
                        // Synthetic allocas have no source location, and the auxiliary
                        // builder is reused across function boundaries.
                        if let Some(d) = &self.debug {
                            d.clear_builder(self.entry_builder);
                        }
                        return unsafe { (sym.build_alloca)(self.entry_builder, elem_ty, c_name) };
                    }
                }
            }
            unsafe { (sym.build_alloca)(self.builder, elem_ty, c_name) }
        }
    }

    impl Drop for ActiveModule {
        fn drop(&mut self) {
            self.debug.take();
            unsafe {
                if !self.entry_builder.is_null() {
                    (self.engine.sym.dispose_builder)(self.entry_builder);
                }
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
        type_cache: FxHashMap<LlvmTypeDesc, LlvmTypeId>,
        /// Raw LLVM type (`Void` -> `void`).
        llvm_types: Vec<LLVMTypeRef>,
        /// Value-position LLVM type (`Void` -> `{}` empty struct so allocas/fields stay legal).
        llvm_value_types: Vec<LLVMTypeRef>,
        empty_struct_ty: LLVMTypeRef,

        functions: Vec<FnEntry>,
        resolved_fn_cache: FxHashMap<String, ConcreteFnInfo>,
        blocks: Vec<LLVMBasicBlockRef>,
        /// Owning function `(ret_llvm_ty, ret_is_void)` for each block so switching between
        /// pre-declared functions via `position_at_end` always restores the right return type.
        block_fn_rets: Vec<(LLVMTypeRef, bool)>,
        values: Vec<LLVMValueRef>,

        /// Tracks the active function being constructed so `PlaceholderCallee` resolves cleanly.
        current_fn_symbol: Option<String>,
        current_fn_ret_ty: Option<LLVMTypeRef>,
        current_fn_ret_is_void: bool,

        /// Byte length of every constant string global created via `const_string_global`,
        /// enabling automatic `{ ptr, i64 }` packing when stored/returned into a Flurry `str`.
        string_global_lens: FxHashMap<LLVMValueRef, u64>,
        /// Track element type for allocas so `build_store` can coerce string globals cleanly.
        alloca_elem_types: FxHashMap<LLVMValueRef, LLVMTypeRef>,
        /// Most recently built `call` instruction (even when returning `void` / `sret`), so
        /// `add_last_call_site_type_attr` attaches `byval(T)` / `sret(T)` directly to it.
        last_call_inst: Option<LLVMValueRef>,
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
                type_cache: FxHashMap::default(),
                llvm_types: Vec::new(),
                llvm_value_types: Vec::new(),
                empty_struct_ty: null_mut(),
                functions: Vec::new(),
                resolved_fn_cache: FxHashMap::default(),
                blocks: Vec::new(),
                block_fn_rets: Vec::new(),
                values: Vec::new(),
                current_fn_symbol: None,
                current_fn_ret_ty: None,
                current_fn_ret_is_void: false,
                string_global_lens: FxHashMap::default(),
                alloca_elem_types: FxHashMap::default(),
                last_call_inst: None,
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

        /// Variant of [`Self::for_cgu`] sharing a prebuilt frozen [`SharedUnitSymbolIndex`]
        /// across parallel CGU workers.
        pub fn for_cgu_shared(
            engine: &'static LlvmBuilderEngine,
            options: LlvmBuilderOptions,
            fcu: &Fcu,
            cgu: &CguDescriptor,
            all_units: &[IirUnit],
            shared: Arc<SharedUnitSymbolIndex>,
        ) -> Self {
            let mut sink = Self::new(engine, options);
            sink.resolver = Some(CguSymbolResolver::build_with_shared(
                fcu, cgu, all_units, shared,
            ));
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

        /// Emit target assembly text for the active LLVM module (used by `luna dump --emit asm`).
        pub fn emit_assembly_text(&mut self) -> Result<String, String> {
            if let Some(ref err) = self.error {
                return Err(err.clone());
            }
            let _lock = self
                .engine
                .single_thread_lock
                .as_ref()
                .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
            let active = self
                .active
                .as_ref()
                .ok_or_else(|| "LLVM module has not been initialized".to_string())?;
            let sym = &self.engine.sym;
            let mut err_msg: *mut c_char = null_mut();
            let mut out_buf: LLVMMemoryBufferRef = null_mut();
            let failed = unsafe {
                (sym.target_machine_emit_to_memory_buffer)(
                    active.target_machine,
                    active.module,
                    LLVM_ASSEMBLY_FILE,
                    &mut err_msg,
                    &mut out_buf,
                )
            };
            if failed != 0 || out_buf.is_null() {
                if !out_buf.is_null() {
                    unsafe { (sym.dispose_memory_buffer)(out_buf) };
                }
                let msg = self.engine.take_message(err_msg);
                return Err(format!("LLVM assembly emission failed: {msg}"));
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
            Ok(String::from_utf8_lossy(&bytes).into_owned())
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

        fn call_conv_code(&self, abi: CallConv) -> c_uint {
            match abi {
                CallConv::C => LLVM_C_CALL_CONV,
                CallConv::System => {
                    let is_win32 = self.options.target.pointer_bits == 32
                        && crate::host::tools::TargetTripleInfo::parse(&self.options.target.triple)
                            .is_windows;
                    if is_win32 {
                        LLVM_X86_STDCALL_CALL_CONV
                    } else {
                        LLVM_C_CALL_CONV
                    }
                }
                CallConv::Stdcall => LLVM_X86_STDCALL_CALL_CONV,
                CallConv::Win64 => LLVM_WIN64_CALL_CONV,
                CallConv::Sysv64 => LLVM_X86_64_SYSV_CALL_CONV,
                CallConv::FlurryFast => LLVM_FAST_CALL_CONV,
                CallConv::Cold => {
                    let arch =
                        crate::host::tools::TargetTripleInfo::parse(&self.options.target.triple)
                            .arch;
                    if matches!(arch, "x86_64" | "x86" | "i386" | "i686") {
                        LLVM_COLD_CALL_CONV
                    } else {
                        LLVM_C_CALL_CONV
                    }
                }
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
                ResolvedLlvmType::Alignment(bytes) => LlvmTypeDesc::Alignment(*bytes),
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
                ResolvedLlvmType::Vector { elem, len } => {
                    let eid = self.intern_resolved_type(elem);
                    LlvmTypeDesc::Vector {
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
            self.get_or_declare_concrete_fn_ext(
                symbol,
                abi,
                param_llvm_tys,
                ret_llvm_ty,
                ret_is_void,
                false,
                false,
            )
        }

        #[allow(clippy::too_many_arguments)]
        fn get_or_declare_concrete_fn_ext(
            &mut self,
            symbol: &str,
            abi: CallConv,
            param_llvm_tys: &[LLVMTypeRef],
            ret_llvm_ty: LLVMTypeRef,
            ret_is_void: bool,
            is_variadic: bool,
            is_weak: bool,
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
                    c_int::from(is_variadic),
                )
            };
            let existing = unsafe { (sym.get_named_function)(active.module, c_sym.as_ptr()) };
            let fn_val = if !existing.is_null() {
                existing
            } else {
                unsafe { (sym.add_function)(active.module, c_sym.as_ptr(), fn_ty) }
            };
            let cc = self.call_conv_code(abi);
            let linkage = if is_weak {
                LLVM_EXTERNAL_WEAK_LINKAGE
            } else {
                LLVM_EXTERNAL_LINKAGE
            };
            unsafe {
                (sym.set_function_call_conv)(fn_val, cc);
                (sym.set_linkage)(fn_val, linkage);
            }
            let actual_fn_ty = unsafe { (sym.global_get_value_type)(fn_val) };
            let target_features = self
                .resolver
                .as_ref()
                .and_then(|r| r.resolve_symbol(symbol))
                .and_then(|s| s.target_features.clone());
            let info = ConcreteFnInfo {
                value: fn_val,
                fn_ty: if actual_fn_ty.is_null() {
                    fn_ty
                } else {
                    actual_fn_ty
                },
                ret_ty: ret_llvm_ty,
                ret_is_void,
                call_conv: cc,
                target_features,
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
            // Coerce integer widths when an unsuffixed literal / index (e.g. `i32 0`) meets `usize`/`i64`.
            if unsafe { (sym.get_type_kind)(actual_ty) } == LLVM_INTEGER_TYPE_KIND
                && unsafe { (sym.get_type_kind)(expected_ty) } == LLVM_INTEGER_TYPE_KIND
            {
                let src_w = unsafe { (sym.get_int_type_width)(actual_ty) };
                let dst_w = unsafe { (sym.get_int_type_width)(expected_ty) };
                if src_w < dst_w {
                    return unsafe {
                        (sym.build_zext)(active.builder, val, expected_ty, c"int_zext".as_ptr())
                    };
                } else if src_w > dst_w {
                    return unsafe {
                        (sym.build_trunc)(active.builder, val, expected_ty, c"int_trunc".as_ptr())
                    };
                }
            }
            // Coerce 0-capture closure struct `{ ptr }` <-> raw function pointer `ptr`.
            if unsafe { (sym.get_type_kind)(actual_ty) } == LLVM_STRUCT_TYPE_KIND
                && unsafe { (sym.get_type_kind)(expected_ty) } == LLVM_POINTER_TYPE_KIND
                && unsafe { (sym.count_struct_element_types)(actual_ty) } == 1
            {
                let f0 = unsafe { (sym.struct_get_type_at_index)(actual_ty, 0) };
                if !f0.is_null() && unsafe { (sym.get_type_kind)(f0) } == LLVM_POINTER_TYPE_KIND {
                    return unsafe {
                        (sym.build_extract_value)(active.builder, val, 0, c"cl_fn_p".as_ptr())
                    };
                }
            }
            if unsafe { (sym.get_type_kind)(actual_ty) } == LLVM_POINTER_TYPE_KIND
                && unsafe { (sym.get_type_kind)(expected_ty) } == LLVM_STRUCT_TYPE_KIND
                && unsafe { (sym.count_struct_element_types)(expected_ty) } == 1
            {
                let f0 = unsafe { (sym.struct_get_type_at_index)(expected_ty, 0) };
                if !f0.is_null() && unsafe { (sym.get_type_kind)(f0) } == LLVM_POINTER_TYPE_KIND {
                    let undef = unsafe { (sym.get_undef)(expected_ty) };
                    return unsafe {
                        (sym.build_insert_value)(active.builder, undef, val, 0, c"cl_wrap".as_ptr())
                    };
                }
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
                // Outlined closures inherit the unit-wide local table. Unused
                // slots must not consume the bounded stack of a suspended task.
                (_, _, FcuOptLevel::O0) => c"default<O0>,function(dce)",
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
            let entry_builder = unsafe { (sym.create_builder_in_context)(context) };
            if entry_builder.is_null() {
                unsafe {
                    (sym.dispose_builder)(builder);
                    (sym.dispose_module)(module);
                    (sym.context_dispose)(context);
                }
                self.record_error("LLVMCreateBuilderInContext (entry_builder) returned null");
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
                        (sym.dispose_builder)(entry_builder);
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
                little_endian: data_layout.split('-').find_map(|field| match field {
                    "e" => Some(true),
                    "E" => Some(false),
                    _ => None,
                }),
                debug: None,
                _module_name: name.to_string(),
                effective_triple,
                builder,
                entry_builder,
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
            self.block_fn_rets.clear();
            self.values.clear();
            self.current_fn_symbol = None;
            self.current_fn_ret_ty = None;
            self.current_fn_ret_is_void = false;
            self.string_global_lens.clear();
            self.alloca_elem_types.clear();
            self.last_call_inst = None;
        }

        fn debug_function(
            &mut self,
            fcu: &Fcu,
            unit: &IirUnit,
            func: LlvmFnId,
            lifted: Option<(&str, u32)>,
        ) {
            if !self.options.debug.enabled() {
                return;
            }
            let Some(value) = self.concrete_fn_value(func) else {
                return;
            };
            let Some(active) = &mut self.active else {
                return;
            };
            if active.debug.is_none() {
                match dwarf::Session::new(active, &self.options, fcu) {
                    Ok(d) => active.debug = Some(d),
                    Err(e) => {
                        self.record_error(e);
                        return;
                    }
                }
            }
            if let Some(debug) = active.debug.as_mut() {
                debug.function(fcu, unit, value, lifted);
            }
        }

        fn debug_end_function(&mut self) {
            if let Some(d) = self.active.as_mut().and_then(|m| m.debug.as_mut()) {
                d.clear();
            }
        }

        fn debug_location(&mut self, pos: u32) -> u32 {
            self.active
                .as_mut()
                .and_then(|m| m.debug.as_mut())
                .map_or(0, |d| d.location(pos))
        }

        fn debug_block(&mut self, enter: bool) {
            if let Some(d) = self.active.as_mut().and_then(|m| m.debug.as_mut()) {
                d.block(enter);
            }
        }

        fn debug_binding(
            &mut self,
            fcu: &Fcu,
            unit: &IirUnit,
            local: usize,
            arg: Option<u32>,
            slot: LlvmValId,
            value: LlvmValId,
        ) {
            if !self.options.debug.enabled() {
                return;
            }
            let storage = self.get_val(slot);
            let value = self.get_val(value);
            if let Some(d) = self.active.as_mut().and_then(|m| m.debug.as_mut()) {
                d.binding(fcu, unit, local, arg, storage, value);
            }
        }

        fn end_module(&mut self) {
            if let Some(active) = &mut self.active {
                active.debug.take();
            }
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
                LlvmTypeDesc::Alignment(bytes) => {
                    // [0 x <N x i8>] changes alignment without storing a vector.
                    let byte = unsafe { (sym.int_type_in_context)(ctx, 8) };
                    let aligned = unsafe { (sym.vector_type)(byte, *bytes) };
                    let t = unsafe { (sym.array_type)(aligned, 0) };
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
                LlvmTypeDesc::Vector { elem, len } => {
                    let elem_ty = self.get_value_type(*elem);
                    let t = unsafe { (sym.vector_type)(elem_ty, *len as c_uint) };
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

            // Prefer the resolved signature for direct references.
            let resolved_spec = self
                .resolver
                .as_ref()
                .and_then(|r| r.resolve_symbol(symbol))
                .cloned();

            let resolved_type_attrs: Vec<(u32, LlvmTypeParamAttr, ResolvedLlvmType)> =
                resolved_spec
                    .as_ref()
                    .map(|s| s.param_type_attrs.clone())
                    .unwrap_or_default();
            let (eff_abi, eff_params, eff_ret_ty, eff_ret_is_void, eff_vararg, eff_weak) =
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
                            spec.is_variadic,
                            spec.is_weak,
                        )
                    } else {
                        let p_llvm: Vec<LLVMTypeRef> =
                            param_tys.iter().map(|&p| self.get_value_type(p)).collect();
                        (
                            spec.abi,
                            p_llvm,
                            self.get_raw_type(ret_ty),
                            self.is_void_type(ret_ty),
                            spec.is_variadic,
                            spec.is_weak,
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
                        false,
                        false,
                    )
                };

            let info = self
                .get_or_declare_concrete_fn_ext(
                    symbol,
                    eff_abi,
                    &eff_params,
                    eff_ret_ty,
                    eff_ret_is_void,
                    eff_vararg,
                    eff_weak,
                )
                .unwrap_or(ConcreteFnInfo {
                    value: null_mut(),
                    fn_ty: null_mut(),
                    ret_ty: eff_ret_ty,
                    ret_is_void: eff_ret_is_void,
                    call_conv: self.call_conv_code(eff_abi),
                    target_features: None,
                });

            let id = LlvmFnId(self.functions.len() as u32);
            self.functions.push(FnEntry::Concrete(info));
            for (pidx, tattr, rty) in resolved_type_attrs {
                let tid = self.intern_resolved_type(&rty);
                self.add_param_type_attr(id, pidx, tattr, tid);
                if tattr == LlvmTypeParamAttr::SRet {
                    self.add_param_attr(id, pidx, LlvmParamAttr::NoAlias);
                }
            }
            id
        }

        fn define_fn(
            &mut self,
            symbol: &str,
            abi: CallConv,
            param_tys: &[LlvmTypeId],
            ret_ty: LlvmTypeId,
        ) -> LlvmFnId {
            // Defining a cleanup thunk can happen in the middle of a source
            // function. Only actual body transitions change the debug scope.
            // Preserve the enclosing `IirUnit`'s symbol when emitting lifted closures or effect
            // handlers so `PlaceholderCallee` lookups still resolve against the parent unit's
            // `unit.callees` table!
            if self
                .resolver
                .as_ref()
                .is_none_or(|r| r.caller_callees.contains_key(symbol))
            {
                self.current_fn_symbol = Some(symbol.to_string());
            }
            let ret_llvm = self.get_raw_type(ret_ty);
            let ret_is_void = self.is_void_type(ret_ty);
            self.current_fn_ret_ty = Some(ret_llvm);
            self.current_fn_ret_is_void = ret_is_void;

            let eff_abi = if symbol == "main" || symbol == "__main_void" {
                CallConv::C
            } else {
                abi
            };
            let param_llvm: Vec<LLVMTypeRef> =
                param_tys.iter().map(|&p| self.get_value_type(p)).collect();
            let info = self
                .get_or_declare_concrete_fn(symbol, eff_abi, &param_llvm, ret_llvm, ret_is_void)
                .unwrap_or(ConcreteFnInfo {
                    value: null_mut(),
                    fn_ty: null_mut(),
                    ret_ty: ret_llvm,
                    ret_is_void,
                    call_conv: self.call_conv_code(eff_abi),
                    target_features: None,
                });

            // Stamp `"target-cpu"` and `"target-features"` string attributes onto every
            // defined function so ThinLTO `.flbc` bitcode preserves full native ISA features
            // (AVX2 / AVX-512 / BMI2 / PCLMUL / NEON) during `ld.lld` LTO backend codegen!
            if !info.value.is_null()
                && let Some(active) = &self.active
            {
                let sym = &self.engine.sym;
                if let Some(ref cpu) = self.options.cpu
                    && !cpu.is_empty()
                    && cpu != "native"
                {
                    let k = b"target-cpu";
                    let v = cpu.as_bytes();
                    unsafe {
                        let attr = (sym.create_string_attribute)(
                            active.context,
                            k.as_ptr().cast(),
                            k.len() as c_uint,
                            v.as_ptr().cast(),
                            v.len() as c_uint,
                        );
                        (sym.add_attribute_at_index)(
                            info.value,
                            LLVM_ATTRIBUTE_FUNCTION_INDEX,
                            attr,
                        );
                    }
                }
                let per_fn_features = self
                    .resolver
                    .as_ref()
                    .and_then(|r| r.resolve_symbol(symbol))
                    .and_then(|s| s.target_features.as_deref());
                if let Some(merged_features) =
                    merge_llvm_target_features(self.options.attrs.as_deref(), per_fn_features)
                {
                    let k = b"target-features";
                    let v = merged_features.as_bytes();
                    unsafe {
                        let attr = (sym.create_string_attribute)(
                            active.context,
                            k.as_ptr().cast(),
                            k.len() as c_uint,
                            v.as_ptr().cast(),
                            v.len() as c_uint,
                        );
                        (sym.add_attribute_at_index)(
                            info.value,
                            LLVM_ATTRIBUTE_FUNCTION_INDEX,
                            attr,
                        );
                    }
                }
            }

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
                LlvmFnAttr::NoReturn => ("noreturn", 0),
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

        fn set_fn_section(&mut self, func: LlvmFnId, section: &str) {
            if self.error.is_some() || section.is_empty() {
                return;
            }
            // Only apply ELF `.text.unlikely`-style section names on ELF targets;
            // Mach-O requires `SEGMENT,section` syntax and COFF uses different rules.
            let triple = &self.options.target.triple;
            if triple.contains("darwin")
                || triple.contains("macos")
                || triple.contains("ios")
                || triple.contains("windows")
            {
                return;
            }
            let Some(fn_val) = self.concrete_fn_value(func) else {
                return;
            };
            let c_sec = Self::to_cstring(section);
            unsafe {
                (self.engine.sym.set_section)(fn_val, c_sec.as_ptr());
            }
        }

        fn set_available_externally(&mut self, func: LlvmFnId) {
            if let Some(value) = self.concrete_fn_value(func) {
                unsafe {
                    (self.engine.sym.set_linkage)(value, LLVM_AVAILABLE_EXTERNALLY_LINKAGE);
                }
            }
        }

        fn set_fn_weak_odr(&mut self, func: LlvmFnId) {
            if self.error.is_some() {
                return;
            }
            let Some(fn_val) = self.concrete_fn_value(func) else {
                return;
            };
            unsafe {
                (self.engine.sym.set_linkage)(fn_val, LLVM_WEAK_ODR_LINKAGE);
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

        fn add_param_type_attr(
            &mut self,
            func: LlvmFnId,
            param_index: u32,
            attr: LlvmTypeParamAttr,
            ty: LlvmTypeId,
        ) {
            if self.error.is_some() {
                return;
            }
            let Some(fn_val) = self.concrete_fn_value(func) else {
                return;
            };
            let llvm_ty = self.get_value_type(ty);
            let Some(active) = &self.active else { return };
            let sym = &self.engine.sym;
            unsafe {
                if param_index >= (sym.count_params)(fn_val) {
                    return;
                }
                let kind = match attr {
                    LlvmTypeParamAttr::ByVal => {
                        (sym.get_enum_attribute_kind_for_name)(c"byval".as_ptr(), "byval".len())
                    }
                    LlvmTypeParamAttr::SRet => {
                        (sym.get_enum_attribute_kind_for_name)(c"sret".as_ptr(), "sret".len())
                    }
                };
                if kind != 0 {
                    let attr_ref = (sym.create_type_attribute)(active.context, kind, llvm_ty);
                    (sym.add_attribute_at_index)(fn_val, param_index + 1, attr_ref);
                }
            }
        }

        fn add_last_call_site_type_attr(
            &mut self,
            param_index: u32,
            attr: LlvmTypeParamAttr,
            ty: LlvmTypeId,
        ) {
            if self.error.is_some() {
                return;
            }
            let Some(call_inst) = self.last_call_inst else {
                return;
            };
            let llvm_ty = self.get_value_type(ty);
            let Some(active) = &self.active else { return };
            let sym = &self.engine.sym;
            unsafe {
                let kind = match attr {
                    LlvmTypeParamAttr::ByVal => {
                        (sym.get_enum_attribute_kind_for_name)(c"byval".as_ptr(), "byval".len())
                    }
                    LlvmTypeParamAttr::SRet => {
                        (sym.get_enum_attribute_kind_for_name)(c"sret".as_ptr(), "sret".len())
                    }
                };
                if kind != 0 {
                    let attr_ref = (sym.create_type_attribute)(active.context, kind, llvm_ty);
                    (sym.add_call_site_attribute)(call_inst, param_index + 1, attr_ref);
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

        fn fn_ptr_val(&mut self, func: LlvmFnId) -> LlvmValId {
            if let Some(fn_val) = self.concrete_fn_value(func) {
                self.push_val(fn_val)
            } else {
                let ptr_ty = self.define_type(LlvmTypeDesc::Ptr);
                self.const_null(ptr_ty)
            }
        }

        fn append_block(&mut self, func: LlvmFnId, label: &str) -> LlvmBlockId {
            let fn_ret = match self.functions.get(func.0 as usize) {
                Some(FnEntry::Concrete(info)) => (info.ret_ty, info.ret_is_void),
                _ => (null_mut(), false),
            };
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
            self.block_fn_rets.push(fn_ret);
            id
        }

        fn position_at_end(&mut self, block: LlvmBlockId) {
            let bb = self.get_block(block);
            if let Some(&(ret_ty, ret_is_void)) = self.block_fn_rets.get(block.0 as usize)
                && (!ret_ty.is_null() || ret_is_void)
            {
                self.current_fn_ret_ty = if ret_ty.is_null() { None } else { Some(ret_ty) };
                self.current_fn_ret_is_void = ret_is_void;
            }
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
                if spec.symbol.is_empty() {
                    self.record_error(format!(
                        "missing linked function reference {callee_idx} in {caller_sym}"
                    ));
                    return self.const_undef(ty);
                }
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
                if let Some(info) = self.get_or_declare_concrete_fn_ext(
                    &spec.symbol,
                    spec.abi,
                    &p_llvm,
                    r_llvm,
                    r_void,
                    spec.is_variadic,
                    spec.is_weak,
                ) {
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

        fn define_zeroed_global(&mut self, name: &str, ty: LlvmTypeId) -> LlvmValId {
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
                let g = unsafe { (sym.add_global)(active.module, llvm_ty, c_name.as_ptr()) };
                unsafe {
                    let zero = (sym.const_null)(llvm_ty);
                    (sym.set_initializer)(g, zero);
                    (sym.set_linkage)(g, LLVM_WEAK_ODR_LINKAGE);
                }
                g
            };
            self.push_val(g)
        }

        fn const_array(&mut self, elem_ty: LlvmTypeId, elems: &[LlvmValId]) -> LlvmValId {
            if self.active.is_none() {
                return self.push_val(null_mut());
            }
            let llvm_elem_ty = self.get_value_type(elem_ty);
            let mut raw: Vec<LLVMValueRef> = elems.iter().map(|&v| self.get_val(v)).collect();
            let v = unsafe {
                (self.engine.sym.const_array)(llvm_elem_ty, raw.as_mut_ptr(), raw.len() as c_uint)
            };
            self.push_val(v)
        }

        fn const_struct(
            &mut self,
            _ty: LlvmTypeId,
            fields: &[LlvmValId],
            packed: bool,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let ctx = active.context;
            let mut raw: Vec<LLVMValueRef> = fields.iter().map(|&v| self.get_val(v)).collect();
            let v = unsafe {
                (self.engine.sym.const_struct_in_context)(
                    ctx,
                    raw.as_mut_ptr(),
                    raw.len() as c_uint,
                    if packed { 1 } else { 0 },
                )
            };
            self.push_val(v)
        }

        fn define_global_with_init(
            &mut self,
            name: &str,
            ty: LlvmTypeId,
            init: LlvmValId,
            is_const: bool,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let c_name = Self::to_cstring(name);
            let existing = unsafe { (sym.get_named_global)(active.module, c_name.as_ptr()) };
            let g = if !existing.is_null() {
                existing
            } else {
                let init_val = self.get_val(init);
                let llvm_ty = self.get_value_type(ty);
                let g = unsafe { (sym.add_global)(active.module, llvm_ty, c_name.as_ptr()) };
                unsafe {
                    (sym.set_initializer)(g, init_val);
                    (sym.set_linkage)(g, LLVM_WEAK_ODR_LINKAGE);
                    if is_const {
                        (sym.set_global_constant)(g, 1);
                    }
                }
                g
            };
            self.push_val(g)
        }

        fn define_tls_zeroed_global(&mut self, name: &str, ty: LlvmTypeId) -> LlvmValId {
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
                let g = unsafe { (sym.add_global)(active.module, llvm_ty, c_name.as_ptr()) };
                unsafe {
                    let zero = (sym.const_null)(llvm_ty);
                    (sym.set_initializer)(g, zero);
                    (sym.set_linkage)(g, LLVM_WEAK_ODR_LINKAGE);
                    (sym.set_thread_local)(g, 1);
                }
                g
            };
            self.push_val(g)
        }

        fn define_tls_global_with_init(
            &mut self,
            name: &str,
            ty: LlvmTypeId,
            init: LlvmValId,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let c_name = Self::to_cstring(name);
            let existing = unsafe { (sym.get_named_global)(active.module, c_name.as_ptr()) };
            let g = if !existing.is_null() {
                existing
            } else {
                let init_val = self.get_val(init);
                let llvm_ty = self.get_value_type(ty);
                let g = unsafe { (sym.add_global)(active.module, llvm_ty, c_name.as_ptr()) };
                unsafe {
                    (sym.set_initializer)(g, init_val);
                    (sym.set_linkage)(g, LLVM_INTERNAL_LINKAGE);
                    (sym.set_thread_local)(g, 1);
                }
                g
            };
            self.push_val(g)
        }

        fn define_internal_const_global(
            &mut self,
            name: &str,
            ty: LlvmTypeId,
            init: LlvmValId,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let c_name = Self::to_cstring(name);
            let existing = unsafe { (sym.get_named_global)(active.module, c_name.as_ptr()) };
            let g = if !existing.is_null() {
                existing
            } else {
                let init_val = self.get_val(init);
                let llvm_ty = self.get_value_type(ty);
                let g = unsafe { (sym.add_global)(active.module, llvm_ty, c_name.as_ptr()) };
                unsafe {
                    (sym.set_initializer)(g, init_val);
                    (sym.set_linkage)(g, LLVM_INTERNAL_LINKAGE);
                    (sym.set_global_constant)(g, 1);
                }
                g
            };
            self.push_val(g)
        }

        fn append_module_inline_asm(&mut self, asm: &str) {
            let Some(active) = &self.active else { return };
            unsafe {
                (self.engine.sym.append_module_inline_asm)(
                    active.module,
                    asm.as_ptr().cast::<c_char>(),
                    asm.len(),
                );
            }
        }

        fn build_gep(
            &mut self,
            elem_ty: LlvmTypeId,
            ptr: LlvmValId,
            indices: &[LlvmValId],
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let llvm_ty = self.get_value_type(elem_ty);
            let ptr_val = self.get_val(ptr);
            let mut raw_idx: Vec<LLVMValueRef> = indices.iter().map(|&i| self.get_val(i)).collect();
            let c_name = Self::to_cstring(name);
            let gep = unsafe {
                (self.engine.sym.build_gep2)(
                    active.builder,
                    llvm_ty,
                    ptr_val,
                    if raw_idx.is_empty() {
                        null_mut()
                    } else {
                        raw_idx.as_mut_ptr()
                    },
                    raw_idx.len() as c_uint,
                    c_name.as_ptr(),
                )
            };
            self.push_val(gep)
        }

        fn build_ptr_to_int(
            &mut self,
            val: LlvmValId,
            int_ty: LlvmTypeId,
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let raw = self.get_val(val);
            let dst = self.get_value_type(int_ty);
            let c_name = Self::to_cstring(name);
            let res = unsafe {
                (self.engine.sym.build_ptr_to_int)(active.builder, raw, dst, c_name.as_ptr())
            };
            self.push_val(res)
        }

        fn build_int_to_ptr(
            &mut self,
            val: LlvmValId,
            ptr_ty: LlvmTypeId,
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let raw = self.get_val(val);
            let dst = self.get_value_type(ptr_ty);
            let c_name = Self::to_cstring(name);
            let res = unsafe {
                (self.engine.sym.build_int_to_ptr)(active.builder, raw, dst, c_name.as_ptr())
            };
            self.push_val(res)
        }

        fn build_select(
            &mut self,
            cond: LlvmValId,
            then_val: LlvmValId,
            else_val: LlvmValId,
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let c = self.get_val(cond);
            let t = self.get_val(then_val);
            let e = self.get_val(else_val);
            let c_name = Self::to_cstring(name);
            let res =
                unsafe { (self.engine.sym.build_select)(active.builder, c, t, e, c_name.as_ptr()) };
            self.push_val(res)
        }

        fn build_memcpy(&mut self, dst: LlvmValId, src: LlvmValId, bytes: LlvmValId) {
            let Some(active) = &self.active else { return };
            let sym = &self.engine.sym;
            let raw_dst = self.get_val(dst);
            let raw_src = self.get_val(src);
            let len_v = self.get_val(bytes);
            unsafe {
                let ptr_ty = (sym.pointer_type_in_context)(active.context, 0);
                let dst_v = if (sym.get_type_kind)((sym.type_of)(raw_dst)) == LLVM_POINTER_TYPE_KIND
                {
                    raw_dst
                } else {
                    (sym.build_int_to_ptr)(active.builder, raw_dst, ptr_ty, c"mc_dst".as_ptr())
                };
                let src_v = if (sym.get_type_kind)((sym.type_of)(raw_src)) == LLVM_POINTER_TYPE_KIND
                {
                    raw_src
                } else {
                    (sym.build_int_to_ptr)(active.builder, raw_src, ptr_ty, c"mc_src".as_ptr())
                };
                let i1_ty = (sym.int_type_in_context)(active.context, 1);
                let len_ty = (sym.type_of)(len_v);
                let is_vol = (sym.const_int)(i1_ty, 0, 0);
                let id = (sym.lookup_intrinsic_id)(c"llvm.memcpy".as_ptr(), "llvm.memcpy".len());
                if id == 0 {
                    return;
                }
                let mut ov = [ptr_ty, ptr_ty, len_ty];
                let f = (sym.get_intrinsic_declaration)(active.module, id, ov.as_mut_ptr(), 3);
                let fty = (sym.global_get_value_type)(f);
                let mut args = [dst_v, src_v, len_v, is_vol];
                (sym.build_call2)(active.builder, fty, f, args.as_mut_ptr(), 4, c"".as_ptr());
            }
        }

        fn build_memset(&mut self, dst: LlvmValId, byte: LlvmValId, bytes: LlvmValId) {
            let Some(active) = &self.active else { return };
            let sym = &self.engine.sym;
            let raw_dst = self.get_val(dst);
            let byte_v = self.get_val(byte);
            let len_v = self.get_val(bytes);
            unsafe {
                let ptr_ty = (sym.pointer_type_in_context)(active.context, 0);
                let dst_v = if (sym.get_type_kind)((sym.type_of)(raw_dst)) == LLVM_POINTER_TYPE_KIND
                {
                    raw_dst
                } else {
                    (sym.build_int_to_ptr)(active.builder, raw_dst, ptr_ty, c"ms_dst".as_ptr())
                };
                let i1_ty = (sym.int_type_in_context)(active.context, 1);
                let len_ty = (sym.type_of)(len_v);
                let is_vol = (sym.const_int)(i1_ty, 0, 0);
                let id = (sym.lookup_intrinsic_id)(c"llvm.memset".as_ptr(), "llvm.memset".len());
                if id == 0 {
                    return;
                }
                let mut ov = [ptr_ty, len_ty];
                let f = (sym.get_intrinsic_declaration)(active.module, id, ov.as_mut_ptr(), 2);
                let fty = (sym.global_get_value_type)(f);
                let mut args = [dst_v, byte_v, len_v, is_vol];
                (sym.build_call2)(active.builder, fty, f, args.as_mut_ptr(), 4, c"".as_ptr());
            }
        }

        fn build_atomic_load(
            &mut self,
            ty: LlvmTypeId,
            ptr: LlvmValId,
            ordering: u32,
            align: u32,
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let llvm_ty = self.get_value_type(ty);
            let ptr_val = self.get_val(ptr);
            let c_name = Self::to_cstring(name);
            let loaded = unsafe {
                let inst = (sym.build_load2)(active.builder, llvm_ty, ptr_val, c_name.as_ptr());
                (sym.set_ordering)(inst, ordering as c_int);
                (sym.set_alignment)(inst, align.max(1) as c_uint);
                inst
            };
            self.push_val(loaded)
        }

        fn build_atomic_store(
            &mut self,
            val: LlvmValId,
            ptr: LlvmValId,
            ordering: u32,
            align: u32,
        ) {
            let Some(active) = &self.active else { return };
            let sym = &self.engine.sym;
            let raw_val = self.get_val(val);
            let ptr_val = self.get_val(ptr);
            if raw_val.is_null() || ptr_val.is_null() {
                return;
            }
            unsafe {
                let inst = (sym.build_store)(active.builder, raw_val, ptr_val);
                (sym.set_ordering)(inst, ordering as c_int);
                (sym.set_alignment)(inst, align.max(1) as c_uint);
            }
        }

        fn build_load_aligned(
            &mut self,
            ty: LlvmTypeId,
            ptr: LlvmValId,
            align: u32,
            name: &str,
        ) -> LlvmValId {
            if self.is_void_type(ty) {
                return self.const_null(ty);
            }
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let llvm_ty = self.get_value_type(ty);
            let ptr_val = self.get_val(ptr);
            let c_name = Self::to_cstring(name);
            let loaded = unsafe {
                let inst = (sym.build_load2)(active.builder, llvm_ty, ptr_val, c_name.as_ptr());
                (sym.set_alignment)(inst, align.max(1) as c_uint);
                inst
            };
            self.push_val(loaded)
        }

        fn build_store_aligned(&mut self, val: LlvmValId, ptr: LlvmValId, align: u32) {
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
            unsafe {
                let inst = (sym.build_store)(active.builder, coerced, ptr_val);
                (sym.set_alignment)(inst, align.max(1) as c_uint);
            }
        }

        fn build_load_volatile(&mut self, ty: LlvmTypeId, ptr: LlvmValId, name: &str) -> LlvmValId {
            if self.is_void_type(ty) {
                return self.const_null(ty);
            }
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let llvm_ty = self.get_value_type(ty);
            let ptr_val = self.get_val(ptr);
            let c_name = Self::to_cstring(name);
            let loaded = unsafe {
                let inst = (sym.build_load2)(active.builder, llvm_ty, ptr_val, c_name.as_ptr());
                (sym.set_volatile)(inst, 1);
                inst
            };
            self.push_val(loaded)
        }

        fn build_store_volatile(&mut self, val: LlvmValId, ptr: LlvmValId) {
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
            unsafe {
                let inst = (sym.build_store)(active.builder, coerced, ptr_val);
                (sym.set_volatile)(inst, 1);
            }
        }

        fn supports_direct_effect_dispatch(&self) -> bool {
            true
        }

        fn build_alloca(&mut self, ty: LlvmTypeId, name: &str) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let elem_ty = self.get_value_type(ty);
            let c_name = Self::to_cstring(name);
            let slot = unsafe { active.build_entry_alloca(elem_ty, c_name.as_ptr()) };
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
            self.build_int_binop_signedness(op, lhs, rhs, false, name)
        }

        fn build_int_binop_signedness(
            &mut self,
            op: IntegerOp,
            lhs: LlvmValId,
            rhs: LlvmValId,
            unsigned: bool,
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let l = self.get_val(lhs);
            let mut r = self.get_val(rhs);
            let l_ty = unsafe { (sym.type_of)(l) };
            let r_ty = unsafe { (sym.type_of)(r) };
            if l_ty != r_ty
                && unsafe { (sym.get_type_kind)(l_ty) } == LLVM_INTEGER_TYPE_KIND
                && unsafe { (sym.get_type_kind)(r_ty) } == LLVM_INTEGER_TYPE_KIND
            {
                let lw = unsafe { (sym.get_int_type_width)(l_ty) };
                let rw = unsafe { (sym.get_int_type_width)(r_ty) };
                r = if rw > lw {
                    unsafe { (sym.build_trunc)(active.builder, r, l_ty, c"r_tr".as_ptr()) }
                } else if unsigned {
                    unsafe { (sym.build_zext)(active.builder, r, l_ty, c"r_zx".as_ptr()) }
                } else {
                    unsafe { (sym.build_sext)(active.builder, r, l_ty, c"r_sx".as_ptr()) }
                };
            }
            let c_name = Self::to_cstring(name);
            let res = unsafe {
                match op {
                    IntegerOp::Add | IntegerOp::WrappingAdd => {
                        (sym.build_add)(active.builder, l, r, c_name.as_ptr())
                    }
                    IntegerOp::Subtract | IntegerOp::WrappingSubtract => {
                        (sym.build_sub)(active.builder, l, r, c_name.as_ptr())
                    }
                    IntegerOp::Multiply | IntegerOp::WrappingMultiply => {
                        (sym.build_mul)(active.builder, l, r, c_name.as_ptr())
                    }
                    IntegerOp::DivideTrunc => {
                        if unsigned {
                            (sym.build_udiv)(active.builder, l, r, c_name.as_ptr())
                        } else {
                            (sym.build_sdiv)(active.builder, l, r, c_name.as_ptr())
                        }
                    }
                    IntegerOp::WrappingDivideTrunc => {
                        if unsigned {
                            (sym.build_udiv)(active.builder, l, r, c_name.as_ptr())
                        } else {
                            // Branchless wrapping signed division: if `l == INT_MIN && r == -1`,
                            // substitute divisor `1` so `sdiv(INT_MIN, 1) == INT_MIN` without UB/SIGFPE.
                            let w = (sym.get_int_type_width)(l_ty);
                            let one = (sym.const_int)(l_ty, 1, 0);
                            let min_v = if w <= 64 {
                                (sym.const_int)(l_ty, 1u64 << (w - 1), 0)
                            } else {
                                let sh = (sym.const_int)(l_ty, (w - 1) as c_ulonglong, 0);
                                (sym.build_shl)(active.builder, one, sh, c"wdiv_min".as_ptr())
                            };
                            let neg1 = (sym.const_int)(l_ty, u64::MAX, 1);
                            let is_min = (sym.build_icmp)(
                                active.builder,
                                LLVM_INT_EQ,
                                l,
                                min_v,
                                c"wdiv_ismin".as_ptr(),
                            );
                            let is_neg1 = (sym.build_icmp)(
                                active.builder,
                                LLVM_INT_EQ,
                                r,
                                neg1,
                                c"wdiv_isn1".as_ptr(),
                            );
                            let is_ovf = (sym.build_and)(
                                active.builder,
                                is_min,
                                is_neg1,
                                c"wdiv_ovf".as_ptr(),
                            );
                            let safe_r = (sym.build_select)(
                                active.builder,
                                is_ovf,
                                one,
                                r,
                                c"wdiv_sr".as_ptr(),
                            );
                            (sym.build_sdiv)(active.builder, l, safe_r, c_name.as_ptr())
                        }
                    }
                    IntegerOp::RemainderTrunc => {
                        if unsigned {
                            (sym.build_urem)(active.builder, l, r, c_name.as_ptr())
                        } else {
                            (sym.build_srem)(active.builder, l, r, c_name.as_ptr())
                        }
                    }
                    IntegerOp::Equal => {
                        (sym.build_icmp)(active.builder, LLVM_INT_EQ, l, r, c_name.as_ptr())
                    }
                    IntegerOp::NotEqual => {
                        (sym.build_icmp)(active.builder, LLVM_INT_NE, l, r, c_name.as_ptr())
                    }
                    IntegerOp::Less => (sym.build_icmp)(
                        active.builder,
                        if unsigned { LLVM_INT_ULT } else { LLVM_INT_SLT },
                        l,
                        r,
                        c_name.as_ptr(),
                    ),
                    IntegerOp::LessEqual => (sym.build_icmp)(
                        active.builder,
                        if unsigned { LLVM_INT_ULE } else { LLVM_INT_SLE },
                        l,
                        r,
                        c_name.as_ptr(),
                    ),
                    IntegerOp::Greater => (sym.build_icmp)(
                        active.builder,
                        if unsigned { LLVM_INT_UGT } else { LLVM_INT_SGT },
                        l,
                        r,
                        c_name.as_ptr(),
                    ),
                    IntegerOp::GreaterEqual => (sym.build_icmp)(
                        active.builder,
                        if unsigned { LLVM_INT_UGE } else { LLVM_INT_SGE },
                        l,
                        r,
                        c_name.as_ptr(),
                    ),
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
            let lhs_ty = unsafe { (sym.type_of)(l) };
            let lhs_kind = unsafe { (sym.get_type_kind)(lhs_ty) };
            let eff_kind = if lhs_kind == LLVM_VECTOR_TYPE_KIND {
                unsafe { (sym.get_type_kind)((sym.get_element_type)(lhs_ty)) }
            } else {
                lhs_kind
            };
            let is_float = matches!(
                eff_kind,
                LLVM_HALF_TYPE_KIND
                    | LLVM_BFLOAT_TYPE_KIND
                    | LLVM_FLOAT_TYPE_KIND
                    | LLVM_DOUBLE_TYPE_KIND
            );
            let res = if is_float {
                let fp_pred = match pred {
                    LlvmCmpPred::Eq | LlvmCmpPred::Oeq => LLVM_REAL_OEQ,
                    LlvmCmpPred::One => LLVM_REAL_ONE,
                    LlvmCmpPred::Ne | LlvmCmpPred::Une => LLVM_REAL_UNE,
                    LlvmCmpPred::Slt | LlvmCmpPred::Ult | LlvmCmpPred::Olt => LLVM_REAL_OLT,
                    LlvmCmpPred::Sle | LlvmCmpPred::Ule | LlvmCmpPred::Ole => LLVM_REAL_OLE,
                    LlvmCmpPred::Sgt | LlvmCmpPred::Ugt | LlvmCmpPred::Ogt => LLVM_REAL_OGT,
                    LlvmCmpPred::Sge | LlvmCmpPred::Uge | LlvmCmpPred::Oge => LLVM_REAL_OGE,
                };
                unsafe { (sym.build_fcmp)(active.builder, fp_pred, l, r, c_name.as_ptr()) }
            } else {
                let int_pred = match pred {
                    LlvmCmpPred::Eq | LlvmCmpPred::Oeq => LLVM_INT_EQ,
                    LlvmCmpPred::Ne | LlvmCmpPred::One | LlvmCmpPred::Une => LLVM_INT_NE,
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

        fn build_xor(&mut self, lhs: LlvmValId, rhs: LlvmValId, name: &str) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let l = self.get_val(lhs);
            let r = self.get_val(rhs);
            let c_name = Self::to_cstring(name);
            let res = unsafe { (self.engine.sym.build_xor)(active.builder, l, r, c_name.as_ptr()) };
            self.push_val(res)
        }

        fn build_shl(&mut self, lhs: LlvmValId, rhs: LlvmValId, name: &str) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let l = self.get_val(lhs);
            let r = self.get_val(rhs);
            let c_name = Self::to_cstring(name);
            let res = unsafe { (self.engine.sym.build_shl)(active.builder, l, r, c_name.as_ptr()) };
            self.push_val(res)
        }

        fn build_lshr(&mut self, lhs: LlvmValId, rhs: LlvmValId, name: &str) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let l = self.get_val(lhs);
            let r = self.get_val(rhs);
            let c_name = Self::to_cstring(name);
            let res =
                unsafe { (self.engine.sym.build_lshr)(active.builder, l, r, c_name.as_ptr()) };
            self.push_val(res)
        }

        fn const_vector(&mut self, elems: &[LlvmValId]) -> LlvmValId {
            let mut raw: Vec<LLVMValueRef> = elems.iter().map(|&v| self.get_val(v)).collect();
            let res =
                unsafe { (self.engine.sym.const_vector)(raw.as_mut_ptr(), raw.len() as c_uint) };
            self.push_val(res)
        }

        fn build_bitcast(&mut self, val: LlvmValId, dst_ty: LlvmTypeId, name: &str) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let v = self.get_val(val);
            let dt = self.get_value_type(dst_ty);
            let c_name = Self::to_cstring(name);
            let res =
                unsafe { (self.engine.sym.build_bit_cast)(active.builder, v, dt, c_name.as_ptr()) };
            self.push_val(res)
        }

        fn build_shuffle_vector(
            &mut self,
            v1: LlvmValId,
            v2: LlvmValId,
            mask: &[u32],
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let a = self.get_val(v1);
            let b = self.get_val(v2);
            let i32_ty = unsafe { (sym.int_type_in_context)(active.context, 32) };
            let mut mvals: Vec<LLVMValueRef> = mask
                .iter()
                .map(|&idx| unsafe { (sym.const_int)(i32_ty, idx as u64, 0) })
                .collect();
            let mask_vec = unsafe { (sym.const_vector)(mvals.as_mut_ptr(), mvals.len() as c_uint) };
            let c_name = Self::to_cstring(name);
            let res = unsafe {
                (sym.build_shuffle_vector)(active.builder, a, b, mask_vec, c_name.as_ptr())
            };
            self.push_val(res)
        }

        fn build_extract_element(&mut self, vec: LlvmValId, idx: u32, name: &str) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let v = self.get_val(vec);
            let i32_ty = unsafe { (sym.int_type_in_context)(active.context, 32) };
            let idx_v = unsafe { (sym.const_int)(i32_ty, idx as u64, 0) };
            let c_name = Self::to_cstring(name);
            let res =
                unsafe { (sym.build_extract_element)(active.builder, v, idx_v, c_name.as_ptr()) };
            self.push_val(res)
        }

        fn build_insert_element(
            &mut self,
            vec: LlvmValId,
            elem: LlvmValId,
            idx: u32,
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let v = self.get_val(vec);
            let e = self.get_val(elem);
            let i32_ty = unsafe { (sym.int_type_in_context)(active.context, 32) };
            let idx_v = unsafe { (sym.const_int)(i32_ty, idx as u64, 0) };
            let c_name = Self::to_cstring(name);
            let res =
                unsafe { (sym.build_insert_element)(active.builder, v, e, idx_v, c_name.as_ptr()) };
            self.push_val(res)
        }

        fn target_is_little_endian(&self) -> Option<bool> {
            self.active.as_ref()?.little_endian
        }

        fn supports_vec_u8_lut16(&self) -> bool {
            let Some(active) = &self.active else {
                return false;
            };
            let triple = active.effective_triple.as_str();
            let attrs = self.options.attrs.as_deref().unwrap_or("");
            let cpu = self.options.cpu.as_deref().unwrap_or("");
            if triple.starts_with("x86_64")
                || triple.starts_with("i686")
                || triple.starts_with("i386")
            {
                if attrs.contains("-ssse3") {
                    return false;
                }
                if attrs.contains("+ssse3")
                    || attrs.contains("+sse4.1")
                    || attrs.contains("+sse4.2")
                    || attrs.contains("+avx")
                {
                    return true;
                }
                !cpu.is_empty() && cpu != "generic" && cpu != "x86-64"
            } else if triple.starts_with("aarch64") || triple.starts_with("arm64") {
                !attrs.contains("-neon")
            } else {
                false
            }
        }

        fn build_vec_u8_umax(&mut self, a: LlvmValId, b: LlvmValId, name: &str) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let va = self.get_val(a);
            let vb = self.get_val(b);
            let i8_ty = unsafe { (sym.int_type_in_context)(active.context, 8) };
            let v16i8_ty = unsafe { (sym.vector_type)(i8_ty, 16) };
            let intr_name = "llvm.umax";
            let id =
                unsafe { (sym.lookup_intrinsic_id)(intr_name.as_ptr().cast(), intr_name.len()) };
            if id == 0 {
                let gt = unsafe {
                    (sym.build_icmp)(active.builder, LLVM_INT_UGT, va, vb, c"umax_gt".as_ptr())
                };
                let c_name = Self::to_cstring(name);
                let sel =
                    unsafe { (sym.build_select)(active.builder, gt, va, vb, c_name.as_ptr()) };
                return self.push_val(sel);
            }
            let mut ov = [v16i8_ty];
            let decl =
                unsafe { (sym.get_intrinsic_declaration)(active.module, id, ov.as_mut_ptr(), 1) };
            let fn_ty = unsafe { (sym.global_get_value_type)(decl) };
            let mut args = [va, vb];
            let c_name = Self::to_cstring(name);
            let res = unsafe {
                (sym.build_call2)(
                    active.builder,
                    fn_ty,
                    decl,
                    args.as_mut_ptr(),
                    2,
                    c_name.as_ptr(),
                )
            };
            self.push_val(res)
        }

        fn build_vec_u8_usub_sat(&mut self, a: LlvmValId, b: LlvmValId, name: &str) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let va = self.get_val(a);
            let vb = self.get_val(b);
            let i8_ty = unsafe { (sym.int_type_in_context)(active.context, 8) };
            let v16i8_ty = unsafe { (sym.vector_type)(i8_ty, 16) };
            let intr_name = "llvm.usub.sat";
            let id =
                unsafe { (sym.lookup_intrinsic_id)(intr_name.as_ptr().cast(), intr_name.len()) };
            if id == 0 {
                let gt = unsafe {
                    (sym.build_icmp)(active.builder, LLVM_INT_UGT, va, vb, c"usub_gt".as_ptr())
                };
                let diff = unsafe { (sym.build_sub)(active.builder, va, vb, c"usub_d".as_ptr()) };
                let zero = unsafe { (sym.const_null)(v16i8_ty) };
                let c_name = Self::to_cstring(name);
                let sel =
                    unsafe { (sym.build_select)(active.builder, gt, diff, zero, c_name.as_ptr()) };
                return self.push_val(sel);
            }
            let mut ov = [v16i8_ty];
            let decl =
                unsafe { (sym.get_intrinsic_declaration)(active.module, id, ov.as_mut_ptr(), 1) };
            let fn_ty = unsafe { (sym.global_get_value_type)(decl) };
            let mut args = [va, vb];
            let c_name = Self::to_cstring(name);
            let res = unsafe {
                (sym.build_call2)(
                    active.builder,
                    fn_ty,
                    decl,
                    args.as_mut_ptr(),
                    2,
                    c_name.as_ptr(),
                )
            };
            self.push_val(res)
        }

        fn build_vec_u8_lut16(
            &mut self,
            table: LlvmValId,
            indices: LlvmValId,
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let tbl = self.get_val(table);
            let idx = self.get_val(indices);
            let triple = active.effective_triple.as_str();
            let c_name = Self::to_cstring(name);

            if triple.starts_with("x86_64")
                || triple.starts_with("i686")
                || triple.starts_with("i386")
            {
                let intr_name = "llvm.x86.ssse3.pshuf.b.128";
                let id = unsafe {
                    (sym.lookup_intrinsic_id)(intr_name.as_ptr().cast(), intr_name.len())
                };
                if id != 0 {
                    let decl = unsafe {
                        (sym.get_intrinsic_declaration)(active.module, id, null_mut(), 0)
                    };
                    let fn_ty = unsafe { (sym.global_get_value_type)(decl) };
                    let mut args = [tbl, idx];
                    let res = unsafe {
                        (sym.build_call2)(
                            active.builder,
                            fn_ty,
                            decl,
                            args.as_mut_ptr(),
                            2,
                            c_name.as_ptr(),
                        )
                    };
                    return self.push_val(res);
                }
            } else if triple.starts_with("aarch64") || triple.starts_with("arm64") {
                let i8_ty = unsafe { (sym.int_type_in_context)(active.context, 8) };
                let v16i8_ty = unsafe { (sym.vector_type)(i8_ty, 16) };
                let intr_name = "llvm.aarch64.neon.tbl1";
                let id = unsafe {
                    (sym.lookup_intrinsic_id)(intr_name.as_ptr().cast(), intr_name.len())
                };
                if id != 0 {
                    let mut ov = [v16i8_ty];
                    let decl = unsafe {
                        (sym.get_intrinsic_declaration)(active.module, id, ov.as_mut_ptr(), 1)
                    };
                    let fn_ty = unsafe { (sym.global_get_value_type)(decl) };
                    let mut mask_elems = [unsafe { (sym.const_int)(i8_ty, 0x0F, 0) }; 16];
                    let mask15 = unsafe { (sym.const_vector)(mask_elems.as_mut_ptr(), 16) };
                    let masked_idx =
                        unsafe { (sym.build_and)(active.builder, idx, mask15, c"tbl_lo".as_ptr()) };
                    let mut args = [tbl, masked_idx];
                    let looked = unsafe {
                        (sym.build_call2)(
                            active.builder,
                            fn_ty,
                            decl,
                            args.as_mut_ptr(),
                            2,
                            c"tbl_raw".as_ptr(),
                        )
                    };
                    let mut hi_elems = [unsafe { (sym.const_int)(i8_ty, 128, 0) }; 16];
                    let c128 = unsafe { (sym.const_vector)(hi_elems.as_mut_ptr(), 16) };
                    let in_lo = unsafe {
                        (sym.build_icmp)(
                            active.builder,
                            LLVM_INT_ULT,
                            idx,
                            c128,
                            c"tbl_ok".as_ptr(),
                        )
                    };
                    let zero = unsafe { (sym.const_null)(v16i8_ty) };
                    let res = unsafe {
                        (sym.build_select)(active.builder, in_lo, looked, zero, c_name.as_ptr())
                    };
                    return self.push_val(res);
                }
            }
            // Fallback (unreachable when `supports_vec_u8_lut16()` is checked).
            self.push_val(tbl)
        }

        fn build_conv(
            &mut self,
            op: UnaryConvOp,
            val: LlvmValId,
            dst_ty: LlvmTypeId,
            name: &str,
        ) -> LlvmValId {
            self.build_conv_signedness(op, val, false, dst_ty, false, name)
        }

        fn build_conv_signedness(
            &mut self,
            op: UnaryConvOp,
            val: LlvmValId,
            src_unsigned: bool,
            dst_ty: LlvmTypeId,
            dst_unsigned: bool,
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
                    (LLVM_VECTOR_TYPE_KIND, LLVM_INTEGER_TYPE_KIND)
                    | (LLVM_INTEGER_TYPE_KIND, LLVM_VECTOR_TYPE_KIND)
                    | (LLVM_VECTOR_TYPE_KIND, LLVM_VECTOR_TYPE_KIND) => {
                        (sym.build_bit_cast)(active.builder, v, dst, c_name.as_ptr())
                    }
                    (LLVM_INTEGER_TYPE_KIND, LLVM_INTEGER_TYPE_KIND) => {
                        let sw = (sym.get_int_type_width)(src);
                        let dw = (sym.get_int_type_width)(dst);
                        if sw > dw {
                            (sym.build_trunc)(active.builder, v, dst, c_name.as_ptr())
                        } else if sw < dw {
                            if src_unsigned
                                || matches!(op, UnaryConvOp::BitConvert | UnaryConvOp::TakeBits)
                            {
                                (sym.build_zext)(active.builder, v, dst, c_name.as_ptr())
                            } else {
                                (sym.build_sext)(active.builder, v, dst, c_name.as_ptr())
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
                        if matches!(op, UnaryConvOp::BitConvert | UnaryConvOp::TakeBits)
                            && (sym.get_int_type_width)(src) == dst_fb
                        {
                            (sym.build_bit_cast)(active.builder, v, dst, c_name.as_ptr())
                        } else if src_unsigned {
                            (sym.build_ui_to_fp)(active.builder, v, dst, c_name.as_ptr())
                        } else {
                            (sym.build_si_to_fp)(active.builder, v, dst, c_name.as_ptr())
                        }
                    }
                    (_, LLVM_INTEGER_TYPE_KIND) if src_fb > 0 => {
                        if matches!(op, UnaryConvOp::BitConvert | UnaryConvOp::TakeBits)
                            && (sym.get_int_type_width)(dst) == src_fb
                        {
                            (sym.build_bit_cast)(active.builder, v, dst, c_name.as_ptr())
                        } else {
                            // Issue 0107: Use total, poison-free LLVM saturating float-to-int
                            // intrinsics (`llvm.fptoui.sat` / `llvm.fptosi.sat`) so NaN, ±Inf,
                            // negative-to-unsigned, and out-of-range floats never emit `poison` UB.
                            let intr_name = if dst_unsigned {
                                "llvm.fptoui.sat"
                            } else {
                                "llvm.fptosi.sat"
                            };
                            let id = (sym.lookup_intrinsic_id)(
                                intr_name.as_ptr().cast(),
                                intr_name.len(),
                            );
                            if id != 0 {
                                let mut ov = [dst, src];
                                let decl = (sym.get_intrinsic_declaration)(
                                    active.module,
                                    id,
                                    ov.as_mut_ptr(),
                                    2,
                                );
                                let fn_ty = (sym.global_get_value_type)(decl);
                                let mut call_args = [v];
                                (sym.build_call2)(
                                    active.builder,
                                    fn_ty,
                                    decl,
                                    call_args.as_mut_ptr(),
                                    1,
                                    c_name.as_ptr(),
                                )
                            } else if dst_unsigned {
                                (sym.build_fp_to_ui)(active.builder, v, dst, c_name.as_ptr())
                            } else {
                                (sym.build_fp_to_si)(active.builder, v, dst, c_name.as_ptr())
                            }
                        }
                    }
                    (LLVM_POINTER_TYPE_KIND, LLVM_INTEGER_TYPE_KIND) => {
                        (sym.build_ptr_to_int)(active.builder, v, dst, c_name.as_ptr())
                    }
                    (LLVM_INTEGER_TYPE_KIND, LLVM_POINTER_TYPE_KIND) => {
                        (sym.build_int_to_ptr)(active.builder, v, dst, c_name.as_ptr())
                    }
                    (LLVM_POINTER_TYPE_KIND, LLVM_POINTER_TYPE_KIND) => v,
                    _ => self.coerce_value_to_type(v, dst),
                }
            };
            self.push_val(res)
        }

        fn build_bit_extract_dyn(
            &mut self,
            val: LlvmValId,
            start: LlvmValId,
            dst_ty: LlvmTypeId,
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let v = self.get_val(val);
            let s = self.get_val(start);
            let src_ty = unsafe { (sym.type_of)(v) };
            let s_ty = unsafe { (sym.type_of)(s) };
            let src_w = unsafe { (sym.get_int_type_width)(src_ty) };
            let s_w = unsafe { (sym.get_int_type_width)(s_ty) };
            let shift = if s_w < src_w {
                unsafe { (sym.build_zext)(active.builder, s, src_ty, c"bs_zx".as_ptr()) }
            } else if s_w > src_w {
                unsafe { (sym.build_trunc)(active.builder, s, src_ty, c"bs_tr".as_ptr()) }
            } else {
                s
            };
            let shifted =
                unsafe { (sym.build_lshr)(active.builder, v, shift, c"bdyn_shr".as_ptr()) };
            let dst = self.get_value_type(dst_ty);
            let dst_w = unsafe { (sym.get_int_type_width)(dst) };
            let c_name = Self::to_cstring(name);
            let res = if dst_w < src_w {
                unsafe { (sym.build_trunc)(active.builder, shifted, dst, c_name.as_ptr()) }
            } else if dst_w > src_w {
                unsafe { (sym.build_zext)(active.builder, shifted, dst, c_name.as_ptr()) }
            } else {
                shifted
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
            if width == 0 {
                return base;
            }
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let b = self.get_val(base);
            let nb = self.get_val(new_bits);
            let base_ty = unsafe { (sym.type_of)(b) };
            let base_w = unsafe { (sym.get_int_type_width)(base_ty) };
            let nb_w = unsafe { (sym.get_int_type_width)((sym.type_of)(nb)) };
            let w = width.min(base_w);
            let c_name = Self::to_cstring(name);

            let res = unsafe {
                let nb_adj = if nb_w < base_w {
                    (sym.build_zext)(active.builder, nb, base_ty, c"bu_zext".as_ptr())
                } else if nb_w > base_w {
                    (sym.build_trunc)(active.builder, nb, base_ty, c"bu_trunc".as_ptr())
                } else {
                    nb
                };
                // Form the mask in the storage type, including lanes wider than u64.
                let ones = (sym.const_int)(base_ty, u64::MAX, 1);
                let excess = (sym.const_int)(base_ty, (base_w - w) as c_ulonglong, 0);
                let mask_lo = (sym.build_lshr)(active.builder, ones, excess, c"bu_mask".as_ptr());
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
            let Some(_) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let a = self.get_val(agg);
            let mut v = self.get_val(val);
            if a.is_null() || v.is_null() {
                return agg;
            }
            let agg_ty = unsafe { (sym.type_of)(a) };
            let kind = unsafe { (sym.get_type_kind)(agg_ty) };
            match kind {
                LLVM_STRUCT_TYPE_KIND => {
                    let count = unsafe { (sym.count_struct_element_types)(agg_ty) };
                    if idx >= count {
                        return agg;
                    }
                    let field_ty = unsafe { (sym.struct_get_type_at_index)(agg_ty, idx) };
                    if !field_ty.is_null() {
                        v = self.coerce_value_to_type(v, field_ty);
                    }
                }
                LLVM_ARRAY_TYPE_KIND => {}
                _ => return agg,
            }
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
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
            let sym = &self.engine.sym;
            let a = self.get_val(agg);
            if a.is_null() {
                let i8_ty = unsafe { (sym.int_type_in_context)(active.context, 8) };
                return self.push_val(unsafe { (sym.get_undef)(i8_ty) });
            }
            let a_ty = unsafe { (sym.type_of)(a) };
            let kind = unsafe { (sym.get_type_kind)(a_ty) };
            let valid = match kind {
                LLVM_STRUCT_TYPE_KIND => idx < unsafe { (sym.count_struct_element_types)(a_ty) },
                LLVM_ARRAY_TYPE_KIND => true,
                _ => false,
            };
            if !valid {
                return if idx == 0 {
                    agg
                } else {
                    let i8_ty = unsafe { (sym.int_type_in_context)(active.context, 8) };
                    self.push_val(unsafe { (sym.get_undef)(i8_ty) })
                };
            }
            let c_name = Self::to_cstring(name);
            let res = unsafe { (sym.build_extract_value)(active.builder, a, idx, c_name.as_ptr()) };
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

        fn build_switch(
            &mut self,
            val: LlvmValId,
            default_bb: LlvmBlockId,
            cases: &[(LlvmValId, LlvmBlockId)],
        ) {
            let Some(active) = &self.active else { return };
            let v = self.get_val(val);
            let db = self.get_block(default_bb);
            if v.is_null() || db.is_null() {
                return;
            }
            let sw = unsafe {
                (self.engine.sym.build_switch)(active.builder, v, db, cases.len() as c_uint)
            };
            if sw.is_null() {
                return;
            }
            for &(case_val, dest_bb) in cases {
                let cv = self.get_val(case_val);
                let dbb = self.get_block(dest_bb);
                if !cv.is_null() && !dbb.is_null() {
                    unsafe { (self.engine.sym.add_case)(sw, cv, dbb) };
                }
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
                    if let Some(spec) = spec.filter(|s| !s.symbol.is_empty()) {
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
                            // Never substitute `fallback_ret_ty` from a cached `callee_N`
                            // placeholder: `callee_idx` is per-caller, whereas `fn_cache`
                            // is per-CGU, so another caller's `callee_0` fallback would
                            // corrupt a legitimate `void` return (e.g. C `free`).
                            let _ = fallback_ret_ty;
                            (self.get_raw_type(ret_ty), self.is_void_type(ret_ty))
                        };
                        let info = self.get_or_declare_concrete_fn_ext(
                            &spec.symbol,
                            spec.abi,
                            &p_llvm,
                            r_llvm,
                            r_void,
                            spec.is_variadic,
                            spec.is_weak,
                        );
                        if let Some(ref cinfo) = info
                            && !spec.param_type_attrs.is_empty()
                        {
                            let tattrs: Vec<(u32, LlvmTypeParamAttr, LLVMTypeRef)> = spec
                                .param_type_attrs
                                .iter()
                                .map(|(pidx, ta, rty)| {
                                    let tid = self.intern_resolved_type(rty);
                                    (*pidx, *ta, self.get_value_type(tid))
                                })
                                .collect();
                            if let Some(active) = &self.active {
                                let sym = &self.engine.sym;
                                unsafe {
                                    for (pidx, ta, lty) in tattrs {
                                        if pidx >= (sym.count_params)(cinfo.value) {
                                            continue;
                                        }
                                        let kind = match ta {
                                            LlvmTypeParamAttr::ByVal => (sym
                                                .get_enum_attribute_kind_for_name)(
                                                c"byval".as_ptr(),
                                                "byval".len(),
                                            ),
                                            LlvmTypeParamAttr::SRet => (sym
                                                .get_enum_attribute_kind_for_name)(
                                                c"sret".as_ptr(),
                                                "sret".len(),
                                            ),
                                        };
                                        if kind != 0 {
                                            let a = (sym.create_type_attribute)(
                                                active.context,
                                                kind,
                                                lty,
                                            );
                                            (sym.add_attribute_at_index)(cinfo.value, pidx + 1, a);
                                        }
                                        if ta == LlvmTypeParamAttr::SRet {
                                            let na = (sym.get_enum_attribute_kind_for_name)(
                                                c"noalias".as_ptr(),
                                                "noalias".len(),
                                            );
                                            if na != 0 {
                                                let a = (sym.create_enum_attribute)(
                                                    active.context,
                                                    na,
                                                    0,
                                                );
                                                (sym.add_attribute_at_index)(
                                                    cinfo.value,
                                                    pidx + 1,
                                                    a,
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        info
                    } else {
                        self.record_error(format!(
                            "missing linked callee {callee_idx} in {caller_sym}"
                        ));
                        None
                    }
                }
                None => None,
            };

            let (Some(active), Some(info)) = (self.active.as_ref(), info_opt) else {
                return self.const_undef(ret_ty);
            };
            let sym = &self.engine.sym;
            // Coerce arguments (e.g., string literal global `ptr` -> Flurry `str` `{ ptr, i64 }`)
            // to match the callee's exact LLVM parameter types!
            let declared_param_count = unsafe { (sym.count_param_types)(info.fn_ty) } as usize;
            if declared_param_count > 0 {
                let mut decl_param_tys = vec![null_mut(); declared_param_count];
                unsafe { (sym.get_param_types)(info.fn_ty, decl_param_tys.as_mut_ptr()) };
                for (i, av) in arg_vals.iter_mut().enumerate() {
                    if let Some(&exp_ty) = decl_param_tys.get(i) {
                        *av = self.coerce_value_to_type(*av, exp_ty);
                    }
                }
            }
            let c_name = if info.ret_is_void {
                None
            } else {
                Some(Self::to_cstring(name))
            };
            let c_name_ptr = c_name.as_ref().map_or(c"".as_ptr(), |s| s.as_ptr());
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
                    c_name_ptr,
                )
            };
            unsafe { (sym.set_instruction_call_conv)(call_inst, info.call_conv) };
            // DR-0017: suppress cross-boundary inlining when callee target features
            // are not compatible with caller target features on this target baseline.
            let caller_features = self
                .current_fn_symbol
                .as_deref()
                .and_then(|s| self.resolver.as_ref()?.resolve_symbol(s))
                .and_then(|s| s.target_features.as_deref());
            let callee_features = info.target_features.as_deref();
            if caller_features.is_some() || callee_features.is_some() {
                let mut baseline = self
                    .resolver
                    .as_ref()
                    .map(|r| r.baseline_features().to_vec())
                    .unwrap_or_default();
                if let Some(global_attrs) = self.options.attrs.as_deref() {
                    baseline.extend(fcu_iir::parse_target_feature_overrides(global_attrs));
                }
                if !fcu_iir::target_features_inline_compatible(
                    &baseline,
                    caller_features,
                    callee_features,
                ) {
                    unsafe {
                        let kind = (sym.get_enum_attribute_kind_for_name)(
                            c"noinline".as_ptr(),
                            "noinline".len(),
                        );
                        if kind != 0 {
                            let noinline_attr =
                                (sym.create_enum_attribute)(active.context, kind, 0);
                            (sym.add_call_site_attribute)(
                                call_inst,
                                LLVM_ATTRIBUTE_FUNCTION_INDEX,
                                noinline_attr,
                            );
                        }
                    }
                }
            }
            self.last_call_inst = Some(call_inst);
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
            self.build_indirect_call_with_cc(fn_ptr, CallConv::C, args, ret_ty, name)
        }

        fn build_indirect_call_with_cc(
            &mut self,
            fn_ptr: LlvmValId,
            abi: CallConv,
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
                None
            } else {
                Some(Self::to_cstring(name))
            };
            let c_name_ptr = c_name.as_ref().map_or(c"".as_ptr(), |s| s.as_ptr());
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
                    c_name_ptr,
                )
            };
            let cc = self.call_conv_code(abi);
            unsafe { (sym.set_instruction_call_conv)(call_inst, cc) };
            self.last_call_inst = Some(call_inst);
            if ret_is_void {
                self.const_null(ret_ty)
            } else {
                self.push_val(call_inst)
            }
        }

        fn build_indirect_variadic_call_with_cc(
            &mut self,
            fn_ptr: LlvmValId,
            abi: CallConv,
            fixed_arg_count: usize,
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
            let fixed_n = fixed_arg_count.min(arg_vals.len());
            let mut fixed_tys: Vec<LLVMTypeRef> = arg_vals[..fixed_n]
                .iter()
                .map(|&v| unsafe { (sym.type_of)(v) })
                .collect();
            let ret_llvm = self.get_raw_type(ret_ty);
            let ret_is_void = self.is_void_type(ret_ty);
            let fn_ty = unsafe {
                (sym.function_type)(
                    ret_llvm,
                    if fixed_tys.is_empty() {
                        null_mut()
                    } else {
                        fixed_tys.as_mut_ptr()
                    },
                    fixed_tys.len() as c_uint,
                    1,
                )
            };
            let c_name = if ret_is_void {
                None
            } else {
                Some(Self::to_cstring(name))
            };
            let c_name_ptr = c_name.as_ref().map_or(c"".as_ptr(), |s| s.as_ptr());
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
                    c_name_ptr,
                )
            };
            let cc = self.call_conv_code(abi);
            unsafe { (sym.set_instruction_call_conv)(call_inst, cc) };
            self.last_call_inst = Some(call_inst);
            if ret_is_void {
                self.const_null(ret_ty)
            } else {
                self.push_val(call_inst)
            }
        }

        fn build_str_eq(&mut self, lhs: LlvmValId, rhs: LlvmValId, name: &str) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.push_val(null_mut());
            };
            let sym = &self.engine.sym;
            let ptr_bits = self.options.target.pointer_bits.max(32);
            let ptr_ty = unsafe { (sym.pointer_type_in_context)(active.context, 0) };
            let len_ty = unsafe { (sym.int_type_in_context)(active.context, ptr_bits) };
            let i32_ty = unsafe { (sym.int_type_in_context)(active.context, 32) };
            let str_ty = {
                let mut fs = [ptr_ty, len_ty];
                unsafe { (sym.struct_type_in_context)(active.context, fs.as_mut_ptr(), 2, 0) }
            };
            let lv = self.coerce_value_to_type(self.get_val(lhs), str_ty);
            let rv = self.coerce_value_to_type(self.get_val(rhs), str_ty);
            let l_ptr =
                unsafe { (sym.build_extract_value)(active.builder, lv, 0, c"sl_p".as_ptr()) };
            let l_len =
                unsafe { (sym.build_extract_value)(active.builder, lv, 1, c"sl_l".as_ptr()) };
            let r_ptr =
                unsafe { (sym.build_extract_value)(active.builder, rv, 0, c"sr_p".as_ptr()) };
            let r_len =
                unsafe { (sym.build_extract_value)(active.builder, rv, 1, c"sr_l".as_ptr()) };
            let len_eq = unsafe {
                (sym.build_icmp)(
                    active.builder,
                    LLVM_INT_EQ,
                    l_len,
                    r_len,
                    c"slen_eq".as_ptr(),
                )
            };
            let Some(memcmp_info) = self.get_or_declare_concrete_fn(
                "memcmp",
                CallConv::C,
                &[ptr_ty, ptr_ty, len_ty],
                i32_ty,
                false,
            ) else {
                return self.push_val(len_eq);
            };
            let Some(active) = &self.active else {
                return self.push_val(len_eq);
            };
            let mut margs = [l_ptr, r_ptr, l_len];
            let cmp = unsafe {
                (sym.build_call2)(
                    active.builder,
                    memcmp_info.fn_ty,
                    memcmp_info.value,
                    margs.as_mut_ptr(),
                    3,
                    c"scmp".as_ptr(),
                )
            };
            let zero = unsafe { (sym.const_int)(i32_ty, 0, 0) };
            let bytes_eq = unsafe {
                (sym.build_icmp)(active.builder, LLVM_INT_EQ, cmp, zero, c"sbeq".as_ptr())
            };
            let c_name = Self::to_cstring(name);
            let res = unsafe { (sym.build_and)(active.builder, len_eq, bytes_eq, c_name.as_ptr()) };
            self.push_val(res)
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
            self.build_intrinsic_named(family, variant, op_id, "", args, &[], ret_ty, false, name)
        }

        #[allow(clippy::too_many_arguments)]
        fn build_intrinsic_named(
            &mut self,
            _family: DeclId,
            _variant: u32,
            _op_id: u32,
            canonical_name: &str,
            args: &[LlvmValId],
            arg_unsigned: &[bool],
            ret_ty: LlvmTypeId,
            ret_unsigned: bool,
            name: &str,
        ) -> LlvmValId {
            let Some(active) = &self.active else {
                return self.const_undef(ret_ty);
            };
            let ctx = active.context;
            let module = active.module;
            let builder = active.builder;
            let sym = &self.engine.sym;
            let entry_alloca = |sink: &Self, elem_ty: LLVMTypeRef, cname: *const c_char| unsafe {
                sink.active
                    .as_ref()
                    .map_or(null_mut(), |a| a.build_entry_alloca(elem_ty, cname))
            };
            let ptr_bits = self.options.target.pointer_bits.max(32);
            let i1_ty = unsafe { (sym.int_type_in_context)(ctx, 1) };
            let i8_ty = unsafe { (sym.int_type_in_context)(ctx, 8) };
            let i32_ty = unsafe { (sym.int_type_in_context)(ctx, 32) };
            let i64_ty = unsafe { (sym.int_type_in_context)(ctx, 64) };
            let usize_ty = unsafe { (sym.int_type_in_context)(ctx, ptr_bits) };
            let ptr_ty = unsafe { (sym.pointer_type_in_context)(ctx, 0) };
            let ret_llvm = self.get_value_type(ret_ty);
            let ret_raw = self.get_raw_type(ret_ty);
            let r_void = self.is_void_type(ret_ty);
            let vals: Vec<LLVMValueRef> = args.iter().map(|&a| self.get_val(a)).collect();
            let op_short = canonical_name.rsplit('.').next().unwrap_or(canonical_name);
            let c_name = if r_void {
                CString::default()
            } else {
                Self::to_cstring(name)
            };

            // Helper closure for calling an LLVM intrinsic `@llvm.<name>` with overloaded types.
            let call_llvm_intr = |intr_name: &str,
                                  overload_tys: &mut [LLVMTypeRef],
                                  call_args: &mut [LLVMValueRef],
                                  void_ret: bool|
             -> LLVMValueRef {
                let c_intr = Self::to_cstring(intr_name);
                let id = unsafe { (sym.lookup_intrinsic_id)(c_intr.as_ptr(), intr_name.len()) };
                if id == 0 {
                    return unsafe { (sym.get_undef)(ret_llvm) };
                }
                let f = unsafe {
                    (sym.get_intrinsic_declaration)(
                        module,
                        id,
                        if overload_tys.is_empty() {
                            null_mut()
                        } else {
                            overload_tys.as_mut_ptr()
                        },
                        overload_tys.len(),
                    )
                };
                let fty = unsafe { (sym.global_get_value_type)(f) };
                unsafe {
                    (sym.build_call2)(
                        builder,
                        fty,
                        f,
                        if call_args.is_empty() {
                            null_mut()
                        } else {
                            call_args.as_mut_ptr()
                        },
                        call_args.len() as c_uint,
                        if void_ret {
                            c"".as_ptr()
                        } else {
                            c_name.as_ptr()
                        },
                    )
                }
            };

            // ── 1. Control Intrinsics (`Control.abort`, `Control.panic`) ──────────
            if canonical_name.contains("Control.") || op_short == "abort" || op_short == "panic" {
                if op_short == "abort" || op_short == "panic" {
                    self.build_trap();
                    return self.const_undef(ret_ty);
                }
            }

            // ── 1b. Delimited Continuation Intrinsics (`Continuation.*`) ─────────
            if canonical_name.contains("Continuation.")
                || matches!(
                    op_short,
                    "resume_raw" | "abort_raw" | "crosses_c_frame" | "origin_thread_id"
                )
            {
                let void_ty = unsafe { (sym.void_type_in_context)(ctx) };
                let null_task = unsafe { (sym.const_null)(ptr_ty) };
                match op_short {
                    "resume_raw" if vals.len() >= 3 => {
                        let cont_p = self.coerce_value_to_type(vals[0], ptr_ty);
                        let arg_a = self.coerce_value_to_type(vals[1], i64_ty);
                        let out_a = self.coerce_value_to_type(vals[2], i64_ty);
                        if let Some(info) = self.get_or_declare_concrete_fn(
                            "flurry_cont_resume_raw",
                            CallConv::C,
                            &[ptr_ty, i64_ty, i64_ty, ptr_ty],
                            i64_ty,
                            false,
                        ) {
                            let mut ca = [cont_p, arg_a, out_a, null_task];
                            let raw = unsafe {
                                (sym.build_call2)(
                                    builder,
                                    info.fn_ty,
                                    info.value,
                                    ca.as_mut_ptr(),
                                    4,
                                    c"cont_res".as_ptr(),
                                )
                            };
                            let coerced = self.coerce_value_to_type(raw, ret_llvm);
                            return self.push_val(coerced);
                        }
                    }
                    "abort_raw" if !vals.is_empty() => {
                        let cont_p = self.coerce_value_to_type(vals[0], ptr_ty);
                        if let Some(info) = self.get_or_declare_concrete_fn(
                            "flurry_cont_abort",
                            CallConv::C,
                            &[ptr_ty, ptr_ty],
                            void_ty,
                            true,
                        ) {
                            let mut ca = [cont_p, null_task];
                            unsafe {
                                (sym.build_call2)(
                                    builder,
                                    info.fn_ty,
                                    info.value,
                                    ca.as_mut_ptr(),
                                    2,
                                    c"".as_ptr(),
                                );
                            }
                        }
                        return self.const_null(ret_ty);
                    }
                    "crosses_c_frame" if !vals.is_empty() => {
                        let cont_ptr = self.coerce_value_to_type(vals[0], ptr_ty);
                        let handle = unsafe {
                            (sym.build_load2)(builder, ptr_ty, cont_ptr, c"cont_h".as_ptr())
                        };
                        if let Some(info) = self.get_or_declare_concrete_fn(
                            "flurry_cont_crosses_c_frame",
                            CallConv::C,
                            &[ptr_ty],
                            i1_ty,
                            false,
                        ) {
                            let mut ca = [handle];
                            let res = unsafe {
                                (sym.build_call2)(
                                    builder,
                                    info.fn_ty,
                                    info.value,
                                    ca.as_mut_ptr(),
                                    1,
                                    c_name.as_ptr(),
                                )
                            };
                            return self.push_val(res);
                        }
                    }
                    "origin_thread_id" if !vals.is_empty() => {
                        let cont_ptr = self.coerce_value_to_type(vals[0], ptr_ty);
                        let handle = unsafe {
                            (sym.build_load2)(builder, ptr_ty, cont_ptr, c"cont_h".as_ptr())
                        };
                        if let Some(info) = self.get_or_declare_concrete_fn(
                            "flurry_cont_origin_thread_id",
                            CallConv::C,
                            &[ptr_ty],
                            i64_ty,
                            false,
                        ) {
                            let mut ca = [handle];
                            let res = unsafe {
                                (sym.build_call2)(
                                    builder,
                                    info.fn_ty,
                                    info.value,
                                    ca.as_mut_ptr(),
                                    1,
                                    c_name.as_ptr(),
                                )
                            };
                            return self.push_val(res);
                        }
                    }
                    _ => {}
                }
            }

            // ── 2. Linux x86-64 Direct Inline-Asm Syscalls (`X86.syscall0..6`) ────
            if op_short.starts_with("syscall") && op_short.len() == 8 {
                let target_arch = self
                    .options
                    .target
                    .triple
                    .split('-')
                    .next()
                    .unwrap_or_default();
                if target_arch != "x86_64" && target_arch != "amd64" {
                    self.record_error(format!(
                        "x86-64 syscall intrinsic `{op_short}` is unsupported on target `{}`",
                        self.options.target.triple
                    ));
                    return self.const_undef(ret_ty);
                }
                let constraints = match op_short {
                    "syscall0" => "={rax},{rax},~{rcx},~{r11},~{memory}",
                    "syscall1" => "={rax},{rax},{rdi},~{rcx},~{r11},~{memory}",
                    "syscall2" => "={rax},{rax},{rdi},{rsi},~{rcx},~{r11},~{memory}",
                    "syscall3" => "={rax},{rax},{rdi},{rsi},{rdx},~{rcx},~{r11},~{memory}",
                    "syscall4" => "={rax},{rax},{rdi},{rsi},{rdx},{r10},~{rcx},~{r11},~{memory}",
                    "syscall5" => {
                        "={rax},{rax},{rdi},{rsi},{rdx},{r10},{r8},~{rcx},~{r11},~{memory}"
                    }
                    "syscall6" => {
                        "={rax},{rax},{rdi},{rsi},{rdx},{r10},{r8},{r9},~{rcx},~{r11},~{memory}"
                    }
                    _ => "",
                };
                if !constraints.is_empty() {
                    let mut i64_args: Vec<LLVMValueRef> = vals
                        .iter()
                        .map(|&v| unsafe {
                            let vt = (sym.type_of)(v);
                            if vt == i64_ty {
                                v
                            } else if (sym.get_type_kind)(vt) == LLVM_INTEGER_TYPE_KIND {
                                let w = (sym.get_int_type_width)(vt);
                                if w < 64 {
                                    (sym.build_zext)(builder, v, i64_ty, c"sc_zx".as_ptr())
                                } else {
                                    (sym.build_trunc)(builder, v, i64_ty, c"sc_tr".as_ptr())
                                }
                            } else if (sym.get_type_kind)(vt) == LLVM_POINTER_TYPE_KIND {
                                (sym.build_ptr_to_int)(builder, v, i64_ty, c"sc_p2i".as_ptr())
                            } else {
                                v
                            }
                        })
                        .collect();
                    let mut param_tys = vec![i64_ty; i64_args.len()];
                    let asm_fn_ty = unsafe {
                        (sym.function_type)(
                            i64_ty,
                            param_tys.as_mut_ptr(),
                            param_tys.len() as c_uint,
                            0,
                        )
                    };
                    let c_asm = c"syscall";
                    let c_constr = Self::to_cstring(constraints);
                    let asm_val = unsafe {
                        (sym.get_inline_asm)(
                            asm_fn_ty,
                            c_asm.as_ptr(),
                            "syscall".len(),
                            c_constr.as_ptr(),
                            constraints.len(),
                            1, // HasSideEffects
                            0, // IsAlignStack
                            0, // ATT dialect
                            0, // CanThrow
                        )
                    };
                    let res = unsafe {
                        (sym.build_call2)(
                            builder,
                            asm_fn_ty,
                            asm_val,
                            i64_args.as_mut_ptr(),
                            i64_args.len() as c_uint,
                            c_name.as_ptr(),
                        )
                    };
                    return self.push_val(res);
                }
            }

            // ── 2b. Linux AArch64 Direct Inline-Asm Syscalls (`AArch64.svc0..6`) ──
            if op_short.starts_with("svc") && op_short.len() == 4 {
                let target_arch = self
                    .options
                    .target
                    .triple
                    .split('-')
                    .next()
                    .unwrap_or_default();
                if target_arch != "aarch64" && target_arch != "arm64" {
                    self.record_error(format!(
                        "aarch64 syscall intrinsic `{op_short}` is unsupported on target `{}`",
                        self.options.target.triple
                    ));
                    return self.const_undef(ret_ty);
                }
                let constraints = match op_short {
                    "svc0" => "={x0},{x8},~{memory}",
                    "svc1" => "={x0},{x8},{x0},~{memory}",
                    "svc2" => "={x0},{x8},{x0},{x1},~{memory}",
                    "svc3" => "={x0},{x8},{x0},{x1},{x2},~{memory}",
                    "svc4" => "={x0},{x8},{x0},{x1},{x2},{x3},~{memory}",
                    "svc5" => "={x0},{x8},{x0},{x1},{x2},{x3},{x4},~{memory}",
                    "svc6" => "={x0},{x8},{x0},{x1},{x2},{x3},{x4},{x5},~{memory}",
                    _ => "",
                };
                if !constraints.is_empty() {
                    let mut i64_args: Vec<LLVMValueRef> = vals
                        .iter()
                        .map(|&v| unsafe {
                            let vt = (sym.type_of)(v);
                            if vt == i64_ty {
                                v
                            } else if (sym.get_type_kind)(vt) == LLVM_INTEGER_TYPE_KIND {
                                let w = (sym.get_int_type_width)(vt);
                                if w < 64 {
                                    (sym.build_zext)(builder, v, i64_ty, c"svc_zx".as_ptr())
                                } else {
                                    (sym.build_trunc)(builder, v, i64_ty, c"svc_tr".as_ptr())
                                }
                            } else if (sym.get_type_kind)(vt) == LLVM_POINTER_TYPE_KIND {
                                (sym.build_ptr_to_int)(builder, v, i64_ty, c"svc_p2i".as_ptr())
                            } else {
                                v
                            }
                        })
                        .collect();
                    let mut param_tys = vec![i64_ty; i64_args.len()];
                    let asm_fn_ty = unsafe {
                        (sym.function_type)(
                            i64_ty,
                            param_tys.as_mut_ptr(),
                            param_tys.len() as c_uint,
                            0,
                        )
                    };
                    let c_asm = c"svc #0";
                    let c_constr = Self::to_cstring(constraints);
                    let asm_val = unsafe {
                        (sym.get_inline_asm)(
                            asm_fn_ty,
                            c_asm.as_ptr(),
                            "svc #0".len(),
                            c_constr.as_ptr(),
                            constraints.len(),
                            1, // HasSideEffects
                            0, // IsAlignStack
                            0, // Dialect
                            0, // CanThrow
                        )
                    };
                    let res = unsafe {
                        (sym.build_call2)(
                            builder,
                            asm_fn_ty,
                            asm_val,
                            i64_args.as_mut_ptr(),
                            i64_args.len() as c_uint,
                            c_name.as_ptr(),
                        )
                    };
                    return self.push_val(res);
                }
            }

            // ── 3. Memory Intrinsics (`target.Memory.*`) ──────────────────────────
            if canonical_name.contains("Memory.")
                || matches!(
                    op_short,
                    "raw_read"
                        | "raw_write"
                        | "ptr_read"
                        | "ptr_write"
                        | "volatile_read"
                        | "volatile_write"
                        | "read_unaligned"
                        | "write_unaligned"
                        | "raw_ptr"
                        | "ptr_addr"
                        | "copy"
                        | "copy_nonoverlapping"
                        | "set_bytes"
                        | "compare_bytes"
                        | "borrow_str"
                        | "uninit"
                        | "zeroed"
                        | "manually_drop_wrap"
                        | "manually_drop_unwrap"
                )
            {
                let as_ptr = |v: LLVMValueRef| -> LLVMValueRef {
                    let vt = unsafe { (sym.type_of)(v) };
                    if unsafe { (sym.get_type_kind)(vt) } == LLVM_POINTER_TYPE_KIND {
                        v
                    } else {
                        unsafe { (sym.build_int_to_ptr)(builder, v, ptr_ty, c"mptr".as_ptr()) }
                    }
                };
                match op_short {
                    "raw_read" | "ptr_read" | "volatile_read" | "read_unaligned" => {
                        if r_void {
                            return self.const_null(ret_ty);
                        }
                        let p = as_ptr(vals[0]);
                        let ld =
                            unsafe { (sym.build_load2)(builder, ret_llvm, p, c_name.as_ptr()) };
                        if op_short == "volatile_read" {
                            unsafe { (sym.set_volatile)(ld, 1) };
                        }
                        if op_short == "read_unaligned" {
                            unsafe { (sym.set_alignment)(ld, 1) };
                        }
                        return self.push_val(ld);
                    }
                    "raw_write" | "ptr_write" | "volatile_write" | "write_unaligned" => {
                        let p = as_ptr(vals[0]);
                        let v = vals[1];
                        if unsafe { (sym.get_type_kind)((sym.type_of)(v)) } != LLVM_VOID_TYPE_KIND {
                            let st = unsafe { (sym.build_store)(builder, v, p) };
                            if op_short == "volatile_write" {
                                unsafe { (sym.set_volatile)(st, 1) };
                            }
                            if op_short == "write_unaligned" {
                                unsafe { (sym.set_alignment)(st, 1) };
                            }
                        }
                        return self.const_null(ret_ty);
                    }
                    "raw_ptr" => {
                        let p = as_ptr(vals[0]);
                        return self.push_val(p);
                    }
                    "ptr_addr" => {
                        let v = vals[0];
                        let vt = unsafe { (sym.type_of)(v) };
                        let res = if unsafe { (sym.get_type_kind)(vt) } == LLVM_POINTER_TYPE_KIND {
                            unsafe { (sym.build_ptr_to_int)(builder, v, ret_llvm, c_name.as_ptr()) }
                        } else {
                            v
                        };
                        return self.push_val(res);
                    }
                    "copy" | "copy_nonoverlapping" => {
                        let dst = as_ptr(vals[0]);
                        let src = as_ptr(vals[1]);
                        let count = vals[2];
                        let is_vol = unsafe { (sym.const_int)(i1_ty, 0, 0) };
                        let intr = if op_short == "copy" {
                            "llvm.memmove"
                        } else {
                            "llvm.memcpy"
                        };
                        let mut ov = [ptr_ty, ptr_ty, unsafe { (sym.type_of)(count) }];
                        let mut ca = [dst, src, count, is_vol];
                        call_llvm_intr(intr, &mut ov, &mut ca, true);
                        return self.const_null(ret_ty);
                    }
                    "set_bytes" => {
                        let dst = as_ptr(vals[0]);
                        let byte = vals[1];
                        let count = vals[2];
                        let is_vol = unsafe { (sym.const_int)(i1_ty, 0, 0) };
                        let mut ov = [ptr_ty, unsafe { (sym.type_of)(count) }];
                        let mut ca = [dst, byte, count, is_vol];
                        call_llvm_intr("llvm.memset", &mut ov, &mut ca, true);
                        return self.const_null(ret_ty);
                    }
                    "compare_bytes" => {
                        let lhs = as_ptr(vals[0]);
                        let rhs = as_ptr(vals[1]);
                        let count = vals[2];
                        if let Some(info) = self.get_or_declare_concrete_fn(
                            "memcmp",
                            CallConv::C,
                            &[ptr_ty, ptr_ty, usize_ty],
                            i32_ty,
                            false,
                        ) && let Some(active) = &self.active
                        {
                            let mut ca = [lhs, rhs, count];
                            let res = unsafe {
                                (sym.build_call2)(
                                    active.builder,
                                    info.fn_ty,
                                    info.value,
                                    ca.as_mut_ptr(),
                                    3,
                                    c_name.as_ptr(),
                                )
                            };
                            return self.push_val(res);
                        }
                        return self.const_int(ret_ty, 0, true);
                    }
                    "borrow_str" => {
                        // borrow_str(owner, addr, len) -> str (`{ ptr, usize }`)
                        let str_ty = {
                            let mut fs = [ptr_ty, usize_ty];
                            unsafe { (sym.struct_type_in_context)(ctx, fs.as_mut_ptr(), 2, 0) }
                        };
                        let addr = as_ptr(vals[1]);
                        let len = self.coerce_value_to_type(vals[2], usize_ty);
                        let undef = unsafe { (sym.get_undef)(str_ty) };
                        let s1 = unsafe {
                            (sym.build_insert_value)(builder, undef, addr, 0, c"bs_p".as_ptr())
                        };
                        let s2 = unsafe {
                            (sym.build_insert_value)(builder, s1, len, 1, c_name.as_ptr())
                        };
                        return self.push_val(s2);
                    }
                    "uninit" => return self.const_undef(ret_ty),
                    "zeroed" => return self.const_null(ret_ty),
                    "manually_drop_wrap" | "manually_drop_unwrap" => {
                        return self.push_val(vals[0]);
                    }
                    _ => {}
                }
            }

            // ── 4. Builtin Compiler Ops (`str_byte_length`, `try_integer_convert`, etc.) ─
            match op_short {
                "str_byte_length" | "symbol_byte_length" => {
                    let str_ty = {
                        let mut fs = [ptr_ty, usize_ty];
                        unsafe { (sym.struct_type_in_context)(ctx, fs.as_mut_ptr(), 2, 0) }
                    };
                    let sv = self.coerce_value_to_type(vals[0], str_ty);
                    let len =
                        unsafe { (sym.build_extract_value)(builder, sv, 1, c"slen".as_ptr()) };
                    let lt = unsafe { (sym.type_of)(len) };
                    let res = if lt == ret_llvm {
                        len
                    } else if unsafe { (sym.get_int_type_width)(lt) }
                        < unsafe { (sym.get_int_type_width)(ret_llvm) }
                    {
                        unsafe { (sym.build_zext)(builder, len, ret_llvm, c_name.as_ptr()) }
                    } else {
                        unsafe { (sym.build_trunc)(builder, len, ret_llvm, c_name.as_ptr()) }
                    };
                    return self.push_val(res);
                }
                "str_byte" | "symbol_byte" => {
                    let str_ty = {
                        let mut fs = [ptr_ty, usize_ty];
                        unsafe { (sym.struct_type_in_context)(ctx, fs.as_mut_ptr(), 2, 0) }
                    };
                    let sv = self.coerce_value_to_type(vals[0], str_ty);
                    let sp = unsafe { (sym.build_extract_value)(builder, sv, 0, c"sb_p".as_ptr()) };
                    let slen =
                        unsafe { (sym.build_extract_value)(builder, sv, 1, c"sb_len".as_ptr()) };
                    let idx_v = self.coerce_value_to_type(vals[1], usize_ty);
                    if unsafe { (sym.get_type_kind)(ret_llvm) } == LLVM_STRUCT_TYPE_KIND {
                        // Returns `?u8` (`{ i1, i8 }`): branchlessly bounds-check `idx < len` and
                        // redirect out-of-bounds loads to a read-only zero byte so no OOB read occurs
                        // and no basic-block split desynchronizes enclosing PHI predecessors!
                        let in_bounds = unsafe {
                            (sym.build_icmp)(builder, LLVM_INT_ULT, idx_v, slen, c"sb_ib".as_ptr())
                        };
                        let mut idx = [idx_v];
                        let gep_p = unsafe {
                            (sym.build_gep2)(
                                builder,
                                i8_ty,
                                sp,
                                idx.as_mut_ptr(),
                                1,
                                c"sb_g".as_ptr(),
                            )
                        };
                        let z_global_name = c"_FL_str_byte_oob_zero";
                        let existing_z =
                            unsafe { (sym.get_named_global)(module, z_global_name.as_ptr()) };
                        let z_ptr = if !existing_z.is_null() {
                            existing_z
                        } else {
                            let g =
                                unsafe { (sym.add_global)(module, i8_ty, z_global_name.as_ptr()) };
                            unsafe {
                                let z0 = (sym.const_int)(i8_ty, 0, 0);
                                (sym.set_initializer)(g, z0);
                                (sym.set_global_constant)(g, 1);
                                (sym.set_linkage)(g, LLVM_PRIVATE_LINKAGE);
                            }
                            g
                        };
                        let safe_p = unsafe {
                            (sym.build_select)(builder, in_bounds, gep_p, z_ptr, c"sb_sp".as_ptr())
                        };
                        let b =
                            unsafe { (sym.build_load2)(builder, i8_ty, safe_p, c"sb_b".as_ptr()) };
                        let undef_ok = unsafe { (sym.get_undef)(ret_llvm) };
                        let some1 = unsafe {
                            (sym.build_insert_value)(
                                builder,
                                undef_ok,
                                in_bounds,
                                0,
                                c"sb_s0".as_ptr(),
                            )
                        };
                        let some_val = unsafe {
                            (sym.build_insert_value)(builder, some1, b, 1, c_name.as_ptr())
                        };
                        return self.push_val(some_val);
                    }
                    let mut idx = [idx_v];
                    let bp = unsafe {
                        (sym.build_gep2)(builder, i8_ty, sp, idx.as_mut_ptr(), 1, c"sb_g".as_ptr())
                    };
                    let b = unsafe { (sym.build_load2)(builder, i8_ty, bp, c_name.as_ptr()) };
                    return self.push_val(b);
                }
                "str_slice" => {
                    let str_ty = {
                        let mut fs = [ptr_ty, usize_ty];
                        unsafe { (sym.struct_type_in_context)(ctx, fs.as_mut_ptr(), 2, 0) }
                    };
                    let sv = self.coerce_value_to_type(vals[0], str_ty);
                    let sp = unsafe { (sym.build_extract_value)(builder, sv, 0, c"ss_p".as_ptr()) };
                    let slen =
                        unsafe { (sym.build_extract_value)(builder, sv, 1, c"ss_slen".as_ptr()) };
                    let start = self.coerce_value_to_type(vals[1], usize_ty);
                    let end = self.coerce_value_to_type(vals[2], usize_ty);
                    let mut idx = [start];
                    let new_p = unsafe {
                        (sym.build_gep2)(builder, i8_ty, sp, idx.as_mut_ptr(), 1, c"ss_g".as_ptr())
                    };
                    let new_len = unsafe { (sym.build_sub)(builder, end, start, c"ss_l".as_ptr()) };
                    let undef_s = unsafe { (sym.get_undef)(str_ty) };
                    let s1 = unsafe {
                        (sym.build_insert_value)(builder, undef_s, new_p, 0, c"ss_r1".as_ptr())
                    };
                    let s2 = unsafe {
                        (sym.build_insert_value)(builder, s1, new_len, 1, c"ss_r2".as_ptr())
                    };
                    // If return type is `?str` (`{ i1, { ptr, usize } }`), bounds-check `start <= end <= slen`.
                    let is_opt = matches!(
                        self.type_descs.get(ret_ty.0 as usize),
                        Some(LlvmTypeDesc::Struct { fields, .. })
                            if fields.len() == 2
                                && matches!(
                                    self.type_descs.get(fields[0].0 as usize),
                                    Some(LlvmTypeDesc::Int(1))
                                )
                    );
                    if is_opt {
                        let le1 = unsafe {
                            (sym.build_icmp)(builder, LLVM_INT_ULE, start, end, c"ss_le1".as_ptr())
                        };
                        let le2 = unsafe {
                            (sym.build_icmp)(builder, LLVM_INT_ULE, end, slen, c"ss_le2".as_ptr())
                        };
                        let ok = unsafe { (sym.build_and)(builder, le1, le2, c"ss_ok".as_ptr()) };
                        let undef_o = unsafe { (sym.get_undef)(ret_llvm) };
                        let o1 = unsafe {
                            (sym.build_insert_value)(builder, undef_o, ok, 0, c"ss_o1".as_ptr())
                        };
                        let o2 = unsafe {
                            (sym.build_insert_value)(builder, o1, s2, 1, c_name.as_ptr())
                        };
                        return self.push_val(o2);
                    }
                    return self.push_val(s2);
                }
                "integer_representation" => {
                    // `integer_representation(v: SrcInt) -> u128`: zero-extend to `ret_llvm` (`i128`).
                    let src_v = vals[0];
                    let src_ty = unsafe { (sym.type_of)(src_v) };
                    let sw = unsafe { (sym.get_int_type_width)(src_ty) };
                    let dw = unsafe { (sym.get_int_type_width)(ret_llvm) };
                    let res = if sw == dw {
                        src_v
                    } else if sw < dw {
                        unsafe { (sym.build_zext)(builder, src_v, ret_llvm, c_name.as_ptr()) }
                    } else {
                        unsafe { (sym.build_trunc)(builder, src_v, ret_llvm, c_name.as_ptr()) }
                    };
                    return self.push_val(res);
                }
                "try_integer_convert" => {
                    // `try_integer_convert(v: SrcInt) -> ?DstInt` (`{ i1, DstInt }`).
                    // Extract DstInt type from `ret_ty` (`Struct([i1, DstInt])`).
                    let dst_elem_ty = match self.type_descs.get(ret_ty.0 as usize) {
                        Some(LlvmTypeDesc::Struct { fields, .. }) if fields.len() >= 2 => {
                            self.get_value_type(fields[1])
                        }
                        _ => usize_ty,
                    };
                    let src_v = vals[0];
                    let src_ty = unsafe { (sym.type_of)(src_v) };
                    let sw = unsafe { (sym.get_int_type_width)(src_ty) };
                    let dw = unsafe { (sym.get_int_type_width)(dst_elem_ty) };
                    let src_u = arg_unsigned.first().copied().unwrap_or(false);
                    let converted = if sw > dw {
                        unsafe {
                            (sym.build_trunc)(builder, src_v, dst_elem_ty, c"tic_tr".as_ptr())
                        }
                    } else if sw < dw {
                        if src_u {
                            unsafe {
                                (sym.build_zext)(builder, src_v, dst_elem_ty, c"tic_zx".as_ptr())
                            }
                        } else {
                            unsafe {
                                (sym.build_sext)(builder, src_v, dst_elem_ty, c"tic_sx".as_ptr())
                            }
                        }
                    } else {
                        src_v
                    };
                    // Check round-trip & sign preservation for exact range check!
                    let ok = if sw == dw && src_u == ret_unsigned {
                        unsafe { (sym.const_int)(i1_ty, 1, 0) }
                    } else {
                        let back = if dw < sw {
                            if ret_unsigned {
                                unsafe {
                                    (sym.build_zext)(builder, converted, src_ty, c"tic_b".as_ptr())
                                }
                            } else {
                                unsafe {
                                    (sym.build_sext)(builder, converted, src_ty, c"tic_b".as_ptr())
                                }
                            }
                        } else if dw > sw {
                            unsafe {
                                (sym.build_trunc)(builder, converted, src_ty, c"tic_b".as_ptr())
                            }
                        } else {
                            converted
                        };
                        let eq = unsafe {
                            (sym.build_icmp)(builder, LLVM_INT_EQ, back, src_v, c"tic_eq".as_ptr())
                        };
                        if !src_u && ret_unsigned {
                            let z = unsafe { (sym.const_int)(src_ty, 0, 1) };
                            let nonneg = unsafe {
                                (sym.build_icmp)(
                                    builder,
                                    LLVM_INT_SGE,
                                    src_v,
                                    z,
                                    c"tic_nn".as_ptr(),
                                )
                            };
                            unsafe { (sym.build_and)(builder, eq, nonneg, c"tic_ok".as_ptr()) }
                        } else if src_u && !ret_unsigned && dw <= sw {
                            let z = unsafe { (sym.const_int)(dst_elem_ty, 0, 1) };
                            let nonneg = unsafe {
                                (sym.build_icmp)(
                                    builder,
                                    LLVM_INT_SGE,
                                    converted,
                                    z,
                                    c"tic_nn".as_ptr(),
                                )
                            };
                            unsafe { (sym.build_and)(builder, eq, nonneg, c"tic_ok".as_ptr()) }
                        } else {
                            eq
                        }
                    };
                    let undef = unsafe { (sym.get_undef)(ret_llvm) };
                    let s1 = unsafe {
                        (sym.build_insert_value)(builder, undef, ok, 0, c"tic_t".as_ptr())
                    };
                    let s2 = unsafe {
                        (sym.build_insert_value)(builder, s1, converted, 1, c_name.as_ptr())
                    };
                    return self.push_val(s2);
                }
                "char_from_u32" => {
                    let v = vals[0];
                    let max_cp = unsafe { (sym.const_int)(i32_ty, 0x10_FFFF, 0) };
                    let lo_sur = unsafe { (sym.const_int)(i32_ty, 0xD800, 0) };
                    let hi_sur = unsafe { (sym.const_int)(i32_ty, 0xDFFF, 0) };
                    let le_max = unsafe {
                        (sym.build_icmp)(builder, LLVM_INT_ULE, v, max_cp, c"cf_m".as_ptr())
                    };
                    let lt_lo = unsafe {
                        (sym.build_icmp)(builder, LLVM_INT_ULT, v, lo_sur, c"cf_l".as_ptr())
                    };
                    let gt_hi = unsafe {
                        (sym.build_icmp)(builder, LLVM_INT_UGT, v, hi_sur, c"cf_h".as_ptr())
                    };
                    let not_sur =
                        unsafe { (sym.build_or)(builder, lt_lo, gt_hi, c"cf_ns".as_ptr()) };
                    let ok =
                        unsafe { (sym.build_and)(builder, le_max, not_sur, c"cf_ok".as_ptr()) };
                    let undef = unsafe { (sym.get_undef)(ret_llvm) };
                    let s1 = unsafe {
                        (sym.build_insert_value)(builder, undef, ok, 0, c"cf_t".as_ptr())
                    };
                    let s2 =
                        unsafe { (sym.build_insert_value)(builder, s1, v, 1, c_name.as_ptr()) };
                    return self.push_val(s2);
                }
                "char_to_u32" => return self.push_val(vals[0]),
                "enum_variant_index" => {
                    let p = vals[0];
                    let tag8 = unsafe { (sym.build_load2)(builder, i8_ty, p, c"evi_b".as_ptr()) };
                    let res = unsafe { (sym.build_zext)(builder, tag8, ret_llvm, c_name.as_ptr()) };
                    return self.push_val(res);
                }
                _ => {}
            }

            // ── 5. Scalar Bitwise, Wrapping, Saturating, Overflow & Math Intrinsics ──
            let u0 = arg_unsigned.first().copied().unwrap_or(ret_unsigned);
            match op_short {
                "wrapping_add" => {
                    let r = unsafe { (sym.build_add)(builder, vals[0], vals[1], c_name.as_ptr()) };
                    return self.push_val(r);
                }
                "wrapping_sub" => {
                    let r = unsafe { (sym.build_sub)(builder, vals[0], vals[1], c_name.as_ptr()) };
                    return self.push_val(r);
                }
                "wrapping_mul" => {
                    let r = unsafe { (sym.build_mul)(builder, vals[0], vals[1], c_name.as_ptr()) };
                    return self.push_val(r);
                }
                "bit_and" => {
                    let r = unsafe { (sym.build_and)(builder, vals[0], vals[1], c_name.as_ptr()) };
                    return self.push_val(r);
                }
                "bit_or" => {
                    let r = unsafe { (sym.build_or)(builder, vals[0], vals[1], c_name.as_ptr()) };
                    return self.push_val(r);
                }
                "bit_xor" => {
                    let r = unsafe { (sym.build_xor)(builder, vals[0], vals[1], c_name.as_ptr()) };
                    return self.push_val(r);
                }
                "wrapping_shl" | "shl" => {
                    let lt = unsafe { (sym.type_of)(vals[0]) };
                    let lw = unsafe { (sym.get_int_type_width)(lt) };
                    let mask = unsafe { (sym.const_int)(lt, (lw - 1) as c_ulonglong, 0) };
                    let r_adj = {
                        let rt = unsafe { (sym.type_of)(vals[1]) };
                        let rw = unsafe { (sym.get_int_type_width)(rt) };
                        if rw < lw {
                            unsafe { (sym.build_zext)(builder, vals[1], lt, c"sh_z".as_ptr()) }
                        } else if rw > lw {
                            unsafe { (sym.build_trunc)(builder, vals[1], lt, c"sh_t".as_ptr()) }
                        } else {
                            vals[1]
                        }
                    };
                    let amt = unsafe { (sym.build_and)(builder, r_adj, mask, c"sh_m".as_ptr()) };
                    let r = unsafe { (sym.build_shl)(builder, vals[0], amt, c_name.as_ptr()) };
                    return self.push_val(r);
                }
                "wrapping_shr" | "shr" => {
                    let lt = unsafe { (sym.type_of)(vals[0]) };
                    let lw = unsafe { (sym.get_int_type_width)(lt) };
                    let mask = unsafe { (sym.const_int)(lt, (lw - 1) as c_ulonglong, 0) };
                    let r_adj = {
                        let rt = unsafe { (sym.type_of)(vals[1]) };
                        let rw = unsafe { (sym.get_int_type_width)(rt) };
                        if rw < lw {
                            unsafe { (sym.build_zext)(builder, vals[1], lt, c"sh_z".as_ptr()) }
                        } else if rw > lw {
                            unsafe { (sym.build_trunc)(builder, vals[1], lt, c"sh_t".as_ptr()) }
                        } else {
                            vals[1]
                        }
                    };
                    let amt = unsafe { (sym.build_and)(builder, r_adj, mask, c"sh_m".as_ptr()) };
                    let r = if u0 {
                        unsafe { (sym.build_lshr)(builder, vals[0], amt, c_name.as_ptr()) }
                    } else {
                        unsafe { (sym.build_ashr)(builder, vals[0], amt, c_name.as_ptr()) }
                    };
                    return self.push_val(r);
                }
                "ctlz" | "cttz" => {
                    let lt = unsafe { (sym.type_of)(vals[0]) };
                    let is_zero_poison = unsafe { (sym.const_int)(i1_ty, 0, 0) };
                    let intr = if op_short == "ctlz" {
                        "llvm.ctlz"
                    } else {
                        "llvm.cttz"
                    };
                    let mut ov = [lt];
                    let mut ca = [vals[0], is_zero_poison];
                    let raw = call_llvm_intr(intr, &mut ov, &mut ca, false);
                    let res = if unsafe { (sym.type_of)(raw) } == ret_llvm {
                        raw
                    } else if unsafe { (sym.get_int_type_width)(lt) }
                        > unsafe { (sym.get_int_type_width)(ret_llvm) }
                    {
                        unsafe { (sym.build_trunc)(builder, raw, ret_llvm, c_name.as_ptr()) }
                    } else {
                        unsafe { (sym.build_zext)(builder, raw, ret_llvm, c_name.as_ptr()) }
                    };
                    return self.push_val(res);
                }
                "ctpop" | "bswap" | "bitreverse" => {
                    let lt = unsafe { (sym.type_of)(vals[0]) };
                    let intr = match op_short {
                        "ctpop" => "llvm.ctpop",
                        "bswap" => "llvm.bswap",
                        _ => "llvm.bitreverse",
                    };
                    let mut ov = [lt];
                    let mut ca = [vals[0]];
                    let raw = call_llvm_intr(intr, &mut ov, &mut ca, false);
                    let res = if unsafe { (sym.type_of)(raw) } == ret_llvm {
                        raw
                    } else if unsafe { (sym.get_int_type_width)(lt) }
                        > unsafe { (sym.get_int_type_width)(ret_llvm) }
                    {
                        unsafe { (sym.build_trunc)(builder, raw, ret_llvm, c_name.as_ptr()) }
                    } else {
                        unsafe { (sym.build_zext)(builder, raw, ret_llvm, c_name.as_ptr()) }
                    };
                    return self.push_val(res);
                }
                "fshl" | "fshr" => {
                    let lt = unsafe { (sym.type_of)(vals[0]) };
                    let intr = if op_short == "fshl" {
                        "llvm.fshl"
                    } else {
                        "llvm.fshr"
                    };
                    let mut ov = [lt];
                    let mut ca = [vals[0], vals[1], vals[2]];
                    let r = call_llvm_intr(intr, &mut ov, &mut ca, false);
                    return self.push_val(r);
                }
                "add_sat" | "sub_sat" => {
                    let lt = unsafe { (sym.type_of)(vals[0]) };
                    let intr = match (op_short, u0) {
                        ("add_sat", true) => "llvm.uadd.sat",
                        ("add_sat", false) => "llvm.sadd.sat",
                        ("sub_sat", true) => "llvm.usub.sat",
                        _ => "llvm.ssub.sat",
                    };
                    let mut ov = [lt];
                    let mut ca = [vals[0], vals[1]];
                    let r = call_llvm_intr(intr, &mut ov, &mut ca, false);
                    return self.push_val(r);
                }
                "add_overflow" | "sub_overflow" | "mul_overflow" => {
                    let lt = unsafe { (sym.type_of)(vals[0]) };
                    let intr = match (op_short, u0) {
                        ("add_overflow", true) => "llvm.uadd.with.overflow",
                        ("add_overflow", false) => "llvm.sadd.with.overflow",
                        ("sub_overflow", true) => "llvm.usub.with.overflow",
                        ("sub_overflow", false) => "llvm.ssub.with.overflow",
                        ("mul_overflow", true) => "llvm.umul.with.overflow",
                        _ => "llvm.smul.with.overflow",
                    };
                    let mut ov = [lt];
                    let mut ca = [vals[0], vals[1]];
                    let r = call_llvm_intr(intr, &mut ov, &mut ca, false);
                    if ret_llvm == i1_ty {
                        let flag =
                            unsafe { (sym.build_extract_value)(builder, r, 1, c_name.as_ptr()) };
                        return self.push_val(flag);
                    }
                    return self.push_val(r);
                }
                "mul_high" => {
                    let lt = unsafe { (sym.type_of)(vals[0]) };
                    let w = unsafe { (sym.get_int_type_width)(lt) };
                    let wide_ty = unsafe { (sym.int_type_in_context)(ctx, w * 2) };
                    let (a, b) = if u0 {
                        (
                            unsafe {
                                (sym.build_zext)(builder, vals[0], wide_ty, c"mh_a".as_ptr())
                            },
                            unsafe {
                                (sym.build_zext)(builder, vals[1], wide_ty, c"mh_b".as_ptr())
                            },
                        )
                    } else {
                        (
                            unsafe {
                                (sym.build_sext)(builder, vals[0], wide_ty, c"mh_a".as_ptr())
                            },
                            unsafe {
                                (sym.build_sext)(builder, vals[1], wide_ty, c"mh_b".as_ptr())
                            },
                        )
                    };
                    let prod = unsafe { (sym.build_mul)(builder, a, b, c"mh_p".as_ptr()) };
                    let sh = unsafe { (sym.const_int)(wide_ty, w as c_ulonglong, 0) };
                    let hi = unsafe { (sym.build_lshr)(builder, prod, sh, c"mh_h".as_ptr()) };
                    let r = unsafe { (sym.build_trunc)(builder, hi, lt, c_name.as_ptr()) };
                    return self.push_val(r);
                }
                "min" | "max" => {
                    let lt = unsafe { (sym.type_of)(vals[0]) };
                    let pred = match (op_short, u0) {
                        ("min", true) => LLVM_INT_ULT,
                        ("min", false) => LLVM_INT_SLT,
                        ("max", true) => LLVM_INT_UGT,
                        _ => LLVM_INT_SGT,
                    };
                    let c = unsafe {
                        (sym.build_icmp)(builder, pred, vals[0], vals[1], c"mm_c".as_ptr())
                    };
                    let _ = lt;
                    let r = unsafe {
                        (sym.build_select)(builder, c, vals[0], vals[1], c_name.as_ptr())
                    };
                    return self.push_val(r);
                }
                "abs" => {
                    let lt = unsafe { (sym.type_of)(vals[0]) };
                    let is_min_poison = unsafe { (sym.const_int)(i1_ty, 0, 0) };
                    let mut ov = [lt];
                    let mut ca = [vals[0], is_min_poison];
                    let r = call_llvm_intr("llvm.abs", &mut ov, &mut ca, false);
                    return self.push_val(r);
                }
                "sqrt" | "floor" | "ceil" | "trunc" | "roundeven" | "round" | "fabs" | "sin"
                | "cos" | "exp" | "exp2" | "log" | "log2" | "log10" => {
                    let ft = unsafe { (sym.type_of)(vals[0]) };
                    let intr = format!("llvm.{op_short}");
                    let mut ov = [ft];
                    let mut ca = [vals[0]];
                    let r = call_llvm_intr(&intr, &mut ov, &mut ca, false);
                    return self.push_val(r);
                }
                "fma" => {
                    let [a, b, c] = vals.as_slice() else {
                        self.record_error("fma requires three floating operands");
                        return self.const_undef(ret_ty);
                    };
                    let ft = unsafe { (sym.type_of)(*a) };
                    let format = ieee_format(unsafe { (sym.get_type_kind)(ft) });
                    if format.is_none()
                        || ft != unsafe { (sym.type_of)(*b) }
                        || ft != unsafe { (sym.type_of)(*c) }
                        || ft != ret_llvm
                    {
                        self.record_error("fma requires matching floating operands and result");
                        return self.const_undef(ret_ty);
                    }
                    if let Some(format @ (IeeeFormat::F16 | IeeeFormat::Bf16)) = format
                        && let Some(active) = self.active.as_ref()
                    {
                        let r = active.half_fma(format, [*a, *b, *c], c_name.as_ptr());
                        return self.push_val(r);
                    }
                    let mut ov = [ft];
                    let mut ca = [vals[0], vals[1], vals[2]];
                    let r = call_llvm_intr("llvm.fma", &mut ov, &mut ca, false);
                    return self.push_val(r);
                }
                "minimumnum" | "maximumnum" | "nextafter" => {
                    if let [a, b] = vals.as_slice()
                        && let Some(active) = self.active.as_ref()
                        && let Some(r) =
                            active.ordered_float_pair(*a, *b, op_short, c_name.as_ptr())
                    {
                        return self.push_val(r);
                    }
                    self.record_error(format!(
                        "{op_short} requires two matching floating operands"
                    ));
                    return self.const_undef(ret_ty);
                }
                "copysign" | "pow" | "minimum" | "maximum" => {
                    let ft = unsafe { (sym.type_of)(vals[0]) };
                    let intr = format!("llvm.{op_short}");
                    let mut ov = [ft];
                    let mut ca = [vals[0], vals[1]];
                    let r = call_llvm_intr(&intr, &mut ov, &mut ca, false);
                    return self.push_val(r);
                }
                "isnan" => {
                    let r = unsafe {
                        (sym.build_fcmp)(builder, LLVM_REAL_UNO, vals[0], vals[0], c_name.as_ptr())
                    };
                    return self.push_val(r);
                }
                "isfinite" => {
                    let ft = unsafe { (sym.type_of)(vals[0]) };
                    let mut ov = [ft];
                    let mut ca = [vals[0]];
                    let abs_v = call_llvm_intr("llvm.fabs", &mut ov, &mut ca, false);
                    let inf = unsafe { (sym.const_real)(ft, f64::INFINITY) };
                    let r = unsafe {
                        (sym.build_fcmp)(builder, LLVM_REAL_OLT, abs_v, inf, c_name.as_ptr())
                    };
                    return self.push_val(r);
                }
                "isinf" => {
                    let ft = unsafe { (sym.type_of)(vals[0]) };
                    let mut ov = [ft];
                    let mut ca = [vals[0]];
                    let abs_v = call_llvm_intr("llvm.fabs", &mut ov, &mut ca, false);
                    let inf = unsafe { (sym.const_real)(ft, f64::INFINITY) };
                    let r = unsafe {
                        (sym.build_fcmp)(builder, LLVM_REAL_OEQ, abs_v, inf, c_name.as_ptr())
                    };
                    return self.push_val(r);
                }
                "signbit" => {
                    let ft = unsafe { (sym.type_of)(vals[0]) };
                    let fk = unsafe { (sym.get_type_kind)(ft) };
                    let i16_ty = unsafe { (sym.int_type_in_context)(ctx, 16) };
                    let ity = match fk {
                        LLVM_HALF_TYPE_KIND | LLVM_BFLOAT_TYPE_KIND => i16_ty,
                        LLVM_FLOAT_TYPE_KIND => i32_ty,
                        _ => i64_ty,
                    };
                    let bits =
                        unsafe { (sym.build_bit_cast)(builder, vals[0], ity, c"sb_bits".as_ptr()) };
                    let zero = unsafe { (sym.const_int)(ity, 0, 0) };
                    let r = unsafe {
                        (sym.build_icmp)(builder, LLVM_INT_SLT, bits, zero, c_name.as_ptr())
                    };
                    return self.push_val(r);
                }
                "isnormal" | "issubnormal" => {
                    let ft = unsafe { (sym.type_of)(vals[0]) };
                    let fk = unsafe { (sym.get_type_kind)(ft) };
                    let Some(fmt) = ieee_format(fk) else {
                        self.record_error(format!("{op_short} requires a floating operand"));
                        return self.const_undef(ret_ty);
                    };
                    let ity = unsafe { (sym.int_type_in_context)(ctx, fmt.width()) };
                    let (exp_mask, mant_mask) = (fmt.infinity(), fmt.fraction_mask());
                    let bits =
                        unsafe { (sym.build_bit_cast)(builder, vals[0], ity, c"fp_bits".as_ptr()) };
                    let zero = unsafe { (sym.const_int)(ity, 0, 0) };
                    let em = unsafe { (sym.const_int)(ity, exp_mask as c_ulonglong, 0) };
                    let exp = unsafe { (sym.build_and)(builder, bits, em, c"fp_exp".as_ptr()) };
                    let r = if op_short == "isnormal" {
                        let nz = unsafe {
                            (sym.build_icmp)(builder, LLVM_INT_NE, exp, zero, c"fp_enz".as_ptr())
                        };
                        let nf = unsafe {
                            (sym.build_icmp)(builder, LLVM_INT_NE, exp, em, c"fp_enf".as_ptr())
                        };
                        unsafe { (sym.build_and)(builder, nz, nf, c_name.as_ptr()) }
                    } else {
                        let mm = unsafe { (sym.const_int)(ity, mant_mask as c_ulonglong, 0) };
                        let mant =
                            unsafe { (sym.build_and)(builder, bits, mm, c"fp_mant".as_ptr()) };
                        let ez = unsafe {
                            (sym.build_icmp)(builder, LLVM_INT_EQ, exp, zero, c"fp_ez".as_ptr())
                        };
                        let mnz = unsafe {
                            (sym.build_icmp)(builder, LLVM_INT_NE, mant, zero, c"fp_mnz".as_ptr())
                        };
                        unsafe { (sym.build_and)(builder, ez, mnz, c_name.as_ptr()) }
                    };
                    return self.push_val(r);
                }
                "powi" => {
                    let ft = unsafe { (sym.type_of)(vals[0]) };
                    let fk = unsafe { (sym.get_type_kind)(ft) };
                    let f32_ty = unsafe { (sym.float_type_in_context)(ctx) };
                    let promote = matches!(fk, LLVM_HALF_TYPE_KIND | LLVM_BFLOAT_TYPE_KIND);
                    let work_ty = if promote { f32_ty } else { ft };
                    let base = if promote {
                        unsafe { (sym.build_fp_ext)(builder, vals[0], f32_ty, c"pw_ext".as_ptr()) }
                    } else {
                        vals[0]
                    };
                    let mut ov = [work_ty, i32_ty];
                    let mut ca = [base, vals[1]];
                    let raw = call_llvm_intr("llvm.powi", &mut ov, &mut ca, false);
                    let r = if promote {
                        unsafe { (sym.build_fp_trunc)(builder, raw, ft, c_name.as_ptr()) }
                    } else {
                        raw
                    };
                    return self.push_val(r);
                }
                "ldexp" => {
                    let ft = unsafe { (sym.type_of)(vals[0]) };
                    let fk = unsafe { (sym.get_type_kind)(ft) };
                    let f32_ty = unsafe { (sym.float_type_in_context)(ctx) };
                    let f64_ty = unsafe { (sym.double_type_in_context)(ctx) };
                    let is_f64 = fk == LLVM_DOUBLE_TYPE_KIND;
                    let promote = matches!(fk, LLVM_HALF_TYPE_KIND | LLVM_BFLOAT_TYPE_KIND);
                    let work_ty = if is_f64 { f64_ty } else { f32_ty };
                    let fn_name = if is_f64 { "ldexp" } else { "ldexpf" };
                    let x = if promote {
                        unsafe { (sym.build_fp_ext)(builder, vals[0], f32_ty, c"ld_ext".as_ptr()) }
                    } else {
                        vals[0]
                    };
                    let mut ptys = [work_ty, i32_ty];
                    let fty = unsafe { (sym.function_type)(work_ty, ptys.as_mut_ptr(), 2, 0) };
                    let c_fn = Self::to_cstring(fn_name);
                    let fval = {
                        let existing = unsafe { (sym.get_named_function)(module, c_fn.as_ptr()) };
                        if !existing.is_null() {
                            existing
                        } else {
                            unsafe { (sym.add_function)(module, c_fn.as_ptr(), fty) }
                        }
                    };
                    let mut ca = [x, vals[1]];
                    let raw = unsafe {
                        (sym.build_call2)(builder, fty, fval, ca.as_mut_ptr(), 2, c_name.as_ptr())
                    };
                    let r = if promote {
                        unsafe { (sym.build_fp_trunc)(builder, raw, ft, c_name.as_ptr()) }
                    } else {
                        raw
                    };
                    return self.push_val(r);
                }
                "tan" | "asin" | "acos" | "atan" | "sinh" | "cosh" | "tanh" | "asinh" | "acosh"
                | "atanh" | "cbrt" | "expm1" | "log1p" | "erf" | "erfc" | "tgamma" | "lgamma" => {
                    let ft = unsafe { (sym.type_of)(vals[0]) };
                    let fk = unsafe { (sym.get_type_kind)(ft) };
                    let f32_ty = unsafe { (sym.float_type_in_context)(ctx) };
                    let f64_ty = unsafe { (sym.double_type_in_context)(ctx) };
                    let is_f64 = fk == LLVM_DOUBLE_TYPE_KIND;
                    let promote = matches!(fk, LLVM_HALF_TYPE_KIND | LLVM_BFLOAT_TYPE_KIND);
                    let work_ty = if is_f64 { f64_ty } else { f32_ty };
                    let fn_name = if is_f64 {
                        op_short.to_string()
                    } else {
                        format!("{op_short}f")
                    };
                    let x = if promote {
                        unsafe { (sym.build_fp_ext)(builder, vals[0], f32_ty, c"lm_ext".as_ptr()) }
                    } else {
                        vals[0]
                    };
                    let mut ptys = [work_ty];
                    let fty = unsafe { (sym.function_type)(work_ty, ptys.as_mut_ptr(), 1, 0) };
                    let c_fn = Self::to_cstring(&fn_name);
                    let fval = {
                        let existing = unsafe { (sym.get_named_function)(module, c_fn.as_ptr()) };
                        if !existing.is_null() {
                            existing
                        } else {
                            unsafe { (sym.add_function)(module, c_fn.as_ptr(), fty) }
                        }
                    };
                    let mut ca = [x];
                    let raw = unsafe {
                        (sym.build_call2)(builder, fty, fval, ca.as_mut_ptr(), 1, c_name.as_ptr())
                    };
                    let r = if promote {
                        unsafe { (sym.build_fp_trunc)(builder, raw, ft, c_name.as_ptr()) }
                    } else {
                        raw
                    };
                    return self.push_val(r);
                }
                "atan2" | "hypot" | "fdim" => {
                    let ft = unsafe { (sym.type_of)(vals[0]) };
                    let fk = unsafe { (sym.get_type_kind)(ft) };
                    let f32_ty = unsafe { (sym.float_type_in_context)(ctx) };
                    let f64_ty = unsafe { (sym.double_type_in_context)(ctx) };
                    let is_f64 = fk == LLVM_DOUBLE_TYPE_KIND;
                    let promote = matches!(fk, LLVM_HALF_TYPE_KIND | LLVM_BFLOAT_TYPE_KIND);
                    let work_ty = if is_f64 { f64_ty } else { f32_ty };
                    let fn_name = if is_f64 {
                        op_short.to_string()
                    } else {
                        format!("{op_short}f")
                    };
                    let x = if promote {
                        unsafe { (sym.build_fp_ext)(builder, vals[0], f32_ty, c"lm2_x".as_ptr()) }
                    } else {
                        vals[0]
                    };
                    let y = if promote {
                        unsafe { (sym.build_fp_ext)(builder, vals[1], f32_ty, c"lm2_y".as_ptr()) }
                    } else {
                        vals[1]
                    };
                    let mut ptys = [work_ty, work_ty];
                    let fty = unsafe { (sym.function_type)(work_ty, ptys.as_mut_ptr(), 2, 0) };
                    let c_fn = Self::to_cstring(&fn_name);
                    let fval = {
                        let existing = unsafe { (sym.get_named_function)(module, c_fn.as_ptr()) };
                        if !existing.is_null() {
                            existing
                        } else {
                            unsafe { (sym.add_function)(module, c_fn.as_ptr(), fty) }
                        }
                    };
                    let mut ca = [x, y];
                    let raw = unsafe {
                        (sym.build_call2)(builder, fty, fval, ca.as_mut_ptr(), 2, c_name.as_ptr())
                    };
                    let r = if promote {
                        unsafe { (sym.build_fp_trunc)(builder, raw, ft, c_name.as_ptr()) }
                    } else {
                        raw
                    };
                    return self.push_val(r);
                }
                "lgamma_sign" => {
                    let ft = unsafe { (sym.type_of)(vals[0]) };
                    let fk = unsafe { (sym.get_type_kind)(ft) };
                    let f32_ty = unsafe { (sym.float_type_in_context)(ctx) };
                    let f64_ty = unsafe { (sym.double_type_in_context)(ctx) };
                    let is_f64 = fk == LLVM_DOUBLE_TYPE_KIND;
                    let promote = matches!(fk, LLVM_HALF_TYPE_KIND | LLVM_BFLOAT_TYPE_KIND);
                    let work_ty = if is_f64 { f64_ty } else { f32_ty };
                    let fn_name = if is_f64 { "lgamma_r" } else { "lgammaf_r" };
                    let x = if promote {
                        unsafe { (sym.build_fp_ext)(builder, vals[0], f32_ty, c"lg_ext".as_ptr()) }
                    } else {
                        vals[0]
                    };
                    let sign_slot = entry_alloca(self, i32_ty, c"lg_signp".as_ptr());
                    let mut ptys = [work_ty, ptr_ty];
                    let fty = unsafe { (sym.function_type)(work_ty, ptys.as_mut_ptr(), 2, 0) };
                    let c_fn = Self::to_cstring(fn_name);
                    let fval = {
                        let existing = unsafe { (sym.get_named_function)(module, c_fn.as_ptr()) };
                        if !existing.is_null() {
                            existing
                        } else {
                            unsafe { (sym.add_function)(module, c_fn.as_ptr(), fty) }
                        }
                    };
                    let mut ca = [x, sign_slot];
                    unsafe {
                        (sym.build_call2)(builder, fty, fval, ca.as_mut_ptr(), 2, c"lg_r".as_ptr());
                    }
                    let sign =
                        unsafe { (sym.build_load2)(builder, i32_ty, sign_slot, c_name.as_ptr()) };
                    return self.push_val(sign);
                }
                "remquo_rem" | "remquo_quo" => {
                    let ft = unsafe { (sym.type_of)(vals[0]) };
                    let fk = unsafe { (sym.get_type_kind)(ft) };
                    let f32_ty = unsafe { (sym.float_type_in_context)(ctx) };
                    let f64_ty = unsafe { (sym.double_type_in_context)(ctx) };
                    let is_f64 = fk == LLVM_DOUBLE_TYPE_KIND;
                    let promote = matches!(fk, LLVM_HALF_TYPE_KIND | LLVM_BFLOAT_TYPE_KIND);
                    let work_ty = if is_f64 { f64_ty } else { f32_ty };
                    let fn_name = if is_f64 { "remquo" } else { "remquof" };
                    let x = if promote {
                        unsafe { (sym.build_fp_ext)(builder, vals[0], f32_ty, c"rq_x".as_ptr()) }
                    } else {
                        vals[0]
                    };
                    let y = if promote {
                        unsafe { (sym.build_fp_ext)(builder, vals[1], f32_ty, c"rq_y".as_ptr()) }
                    } else {
                        vals[1]
                    };
                    let quo_slot = entry_alloca(self, i32_ty, c"rq_quop".as_ptr());
                    let mut ptys = [work_ty, work_ty, ptr_ty];
                    let fty = unsafe { (sym.function_type)(work_ty, ptys.as_mut_ptr(), 3, 0) };
                    let c_fn = Self::to_cstring(fn_name);
                    let fval = {
                        let existing = unsafe { (sym.get_named_function)(module, c_fn.as_ptr()) };
                        if !existing.is_null() {
                            existing
                        } else {
                            unsafe { (sym.add_function)(module, c_fn.as_ptr(), fty) }
                        }
                    };
                    let mut ca = [x, y, quo_slot];
                    let rem_raw = unsafe {
                        (sym.build_call2)(
                            builder,
                            fty,
                            fval,
                            ca.as_mut_ptr(),
                            3,
                            c"rq_rem".as_ptr(),
                        )
                    };
                    let r = if op_short == "remquo_quo" {
                        unsafe { (sym.build_load2)(builder, i32_ty, quo_slot, c_name.as_ptr()) }
                    } else if promote {
                        unsafe { (sym.build_fp_trunc)(builder, rem_raw, ft, c_name.as_ptr()) }
                    } else {
                        rem_raw
                    };
                    return self.push_val(r);
                }
                // ── 6. Atomic Intrinsics (`target.Atomic.*`) ──────────────────────
                "fence" | "compiler_fence" => {
                    // SequentiallyConsistent = 7
                    let single = if op_short == "compiler_fence" { 1 } else { 0 };
                    unsafe { (sym.build_fence)(builder, 7, single, c"".as_ptr()) };
                    return self.const_null(ret_ty);
                }
                "load" if canonical_name.contains("Atomic.") => {
                    let is_i1 = ret_llvm == i1_ty;
                    let cell_ty = if is_i1 {
                        unsafe { (sym.int_type_in_context)(ctx, 8) }
                    } else {
                        ret_llvm
                    };
                    let align = match unsafe { (sym.get_type_kind)(cell_ty) } {
                        LLVM_INTEGER_TYPE_KIND => {
                            let bytes = unsafe { (sym.get_int_type_width)(cell_ty) }.div_ceil(8);
                            bytes.next_power_of_two().max(1)
                        }
                        LLVM_POINTER_TYPE_KIND => (self.options.target.pointer_bits / 8).max(1),
                        LLVM_DOUBLE_TYPE_KIND => 8,
                        LLVM_FLOAT_TYPE_KIND => 4,
                        LLVM_HALF_TYPE_KIND | LLVM_BFLOAT_TYPE_KIND => 2,
                        _ => 8,
                    };
                    let ld = unsafe {
                        let inst = (sym.build_load2)(builder, cell_ty, vals[0], c_name.as_ptr());
                        // SequentiallyConsistent = 7: prevents LLVM from hoisting, sinking,
                        // CSEing, or reordering atomic loads across synchronization boundaries
                        // and emits `ldar` on AArch64.
                        (sym.set_ordering)(inst, 7);
                        (sym.set_alignment)(inst, align as c_uint);
                        inst
                    };
                    let r = if is_i1 {
                        unsafe { (sym.build_trunc)(builder, ld, i1_ty, c_name.as_ptr()) }
                    } else {
                        ld
                    };
                    return self.push_val(r);
                }
                "swap" | "fetch_add" | "fetch_sub" | "fetch_and" | "fetch_or" | "fetch_xor"
                | "fetch_max" | "fetch_min"
                    if canonical_name.contains("Atomic.") =>
                {
                    let rmw_op = match (op_short, ret_unsigned) {
                        ("swap", _) => 0,
                        ("fetch_add", _) => 1,
                        ("fetch_sub", _) => 2,
                        ("fetch_and", _) => 3,
                        ("fetch_or", _) => 5,
                        ("fetch_xor", _) => 6,
                        ("fetch_max", false) => 7,
                        ("fetch_min", false) => 8,
                        ("fetch_max", true) => 9,
                        _ => 10,
                    };
                    // LLVM `atomicrmw` requires byte-sized integer operands (min 8 bits);
                    // widen `bool` (`i1`) to `i8` and truncate the old value back to `i1`.
                    let val_ty = unsafe { (sym.type_of)(vals[1]) };
                    let is_i1 = val_ty == i1_ty;
                    let rmw_val = if is_i1 {
                        let i8_t = unsafe { (sym.int_type_in_context)(ctx, 8) };
                        unsafe { (sym.build_zext)(builder, vals[1], i8_t, c"at_zext".as_ptr()) }
                    } else {
                        vals[1]
                    };
                    let raw_r =
                        unsafe { (sym.build_atomic_rmw)(builder, rmw_op, vals[0], rmw_val, 7, 0) };
                    let r = if is_i1 {
                        unsafe { (sym.build_trunc)(builder, raw_r, i1_ty, c_name.as_ptr()) }
                    } else {
                        raw_r
                    };
                    return self.push_val(r);
                }
                "cmpxchg" | "cmpxchg_weak" if canonical_name.contains("Atomic.") => {
                    let exp_ty = unsafe { (sym.type_of)(vals[2]) };
                    let is_i1 = exp_ty == i1_ty;
                    let (cx_exp, cx_des) = if is_i1 {
                        let i8_t = unsafe { (sym.int_type_in_context)(ctx, 8) };
                        let e1 = unsafe {
                            (sym.build_load2)(builder, i1_ty, vals[1], c"cx_exp1".as_ptr())
                        };
                        let e8 =
                            unsafe { (sym.build_zext)(builder, e1, i8_t, c"cx_exp8".as_ptr()) };
                        let d8 = unsafe {
                            (sym.build_zext)(builder, vals[2], i8_t, c"cx_des8".as_ptr())
                        };
                        (e8, d8)
                    } else {
                        let e = unsafe {
                            (sym.build_load2)(builder, exp_ty, vals[1], c"cx_exp".as_ptr())
                        };
                        (e, vals[2])
                    };
                    let res_pair = unsafe {
                        (sym.build_atomic_cmpxchg)(builder, vals[0], cx_exp, cx_des, 7, 4, 0)
                    };
                    let old_raw = unsafe {
                        (sym.build_extract_value)(builder, res_pair, 0, c"cx_old".as_ptr())
                    };
                    let old_v = if is_i1 {
                        unsafe { (sym.build_trunc)(builder, old_raw, i1_ty, c"cx_old1".as_ptr()) }
                    } else {
                        old_raw
                    };
                    let ok =
                        unsafe { (sym.build_extract_value)(builder, res_pair, 1, c_name.as_ptr()) };
                    unsafe { (sym.build_store)(builder, old_v, vals[1]) };
                    return self.push_val(ok);
                }
                // ── 7. X86 Architectural, BMI, PCLMUL & SIMD Intrinsics ───────────
                "pause" => {
                    let target_arch = self
                        .options
                        .target
                        .triple
                        .split('-')
                        .next()
                        .unwrap_or_default();
                    if matches!(target_arch, "x86_64" | "amd64" | "i386" | "i686" | "x86") {
                        call_llvm_intr("llvm.x86.sse2.pause", &mut [], &mut [], true);
                    } else if matches!(target_arch, "aarch64" | "arm64") {
                        let one = unsafe { (sym.const_int)(i32_ty, 1, 0) };
                        let mut ca = [one];
                        call_llvm_intr("llvm.aarch64.hint", &mut [], &mut ca, true);
                    }
                    return self.const_null(ret_ty);
                }
                "rdtsc" => {
                    let r = call_llvm_intr("llvm.readcyclecounter", &mut [], &mut [], false);
                    return self.push_val(r);
                }
                "lfence" => {
                    let target_arch = self
                        .options
                        .target
                        .triple
                        .split('-')
                        .next()
                        .unwrap_or_default();
                    if matches!(target_arch, "x86_64" | "amd64" | "i386" | "i686" | "x86") {
                        call_llvm_intr("llvm.x86.sse2.lfence", &mut [], &mut [], true);
                    } else {
                        unsafe { (sym.build_fence)(builder, 4, 0, c"".as_ptr()) };
                    }
                    return self.const_null(ret_ty);
                }
                "sfence" => {
                    let target_arch = self
                        .options
                        .target
                        .triple
                        .split('-')
                        .next()
                        .unwrap_or_default();
                    if matches!(target_arch, "x86_64" | "amd64" | "i386" | "i686" | "x86") {
                        call_llvm_intr("llvm.x86.sse.sfence", &mut [], &mut [], true);
                    } else {
                        unsafe { (sym.build_fence)(builder, 5, 0, c"".as_ptr()) };
                    }
                    return self.const_null(ret_ty);
                }
                "mfence" => {
                    let target_arch = self
                        .options
                        .target
                        .triple
                        .split('-')
                        .next()
                        .unwrap_or_default();
                    if matches!(target_arch, "x86_64" | "amd64" | "i386" | "i686" | "x86") {
                        call_llvm_intr("llvm.x86.sse2.mfence", &mut [], &mut [], true);
                    } else {
                        unsafe { (sym.build_fence)(builder, 7, 0, c"".as_ptr()) };
                    }
                    return self.const_null(ret_ty);
                }
                "prefetch_t0" | "prefetch" => {
                    let p = unsafe {
                        (sym.build_int_to_ptr)(builder, vals[0], ptr_ty, c"pf_p".as_ptr())
                    };
                    let z = unsafe { (sym.const_int)(i32_ty, 0, 0) };
                    let three = unsafe { (sym.const_int)(i32_ty, 3, 0) };
                    let one = unsafe { (sym.const_int)(i32_ty, 1, 0) };
                    let mut ov = [ptr_ty];
                    let mut ca = [p, z, three, one];
                    call_llvm_intr("llvm.prefetch", &mut ov, &mut ca, true);
                    return self.const_null(ret_ty);
                }
                // ── 7b. AArch64 Architectural Hints, Timers, Barriers & Cache Ops ─
                "yield_hint" => {
                    let target_arch = self
                        .options
                        .target
                        .triple
                        .split('-')
                        .next()
                        .unwrap_or_default();
                    if matches!(target_arch, "aarch64" | "arm64") {
                        let one = unsafe { (sym.const_int)(i32_ty, 1, 0) };
                        let mut ca = [one];
                        call_llvm_intr("llvm.aarch64.hint", &mut [], &mut ca, true);
                    } else if matches!(target_arch, "x86_64" | "amd64" | "i386" | "i686" | "x86") {
                        call_llvm_intr("llvm.x86.sse2.pause", &mut [], &mut [], true);
                    }
                    return self.const_null(ret_ty);
                }
                "cntvct_el0" | "ctr_el0" => {
                    let target_arch = self
                        .options
                        .target
                        .triple
                        .split('-')
                        .next()
                        .unwrap_or_default();
                    if matches!(target_arch, "aarch64" | "arm64") {
                        let asm_str = if op_short == "cntvct_el0" {
                            "mrs $0, cntvct_el0"
                        } else {
                            "mrs $0, ctr_el0"
                        };
                        let constraints = "=r";
                        let asm_fn_ty = unsafe { (sym.function_type)(i64_ty, null_mut(), 0, 0) };
                        let c_asm = Self::to_cstring(asm_str);
                        let c_constr = Self::to_cstring(constraints);
                        let asm_val = unsafe {
                            (sym.get_inline_asm)(
                                asm_fn_ty,
                                c_asm.as_ptr(),
                                asm_str.len(),
                                c_constr.as_ptr(),
                                constraints.len(),
                                1,
                                0,
                                0,
                                0,
                            )
                        };
                        let res = unsafe {
                            (sym.build_call2)(
                                builder,
                                asm_fn_ty,
                                asm_val,
                                null_mut(),
                                0,
                                c_name.as_ptr(),
                            )
                        };
                        return self.push_val(res);
                    }
                    if op_short == "cntvct_el0" {
                        let r = call_llvm_intr("llvm.readcyclecounter", &mut [], &mut [], false);
                        return self.push_val(r);
                    }
                    return self.push_val(unsafe { (sym.const_int)(i64_ty, 0, 0) });
                }
                "dmb_ish" | "dmb_ishld" | "dmb_ishst" | "dsb_ish" | "isb" => {
                    let target_arch = self
                        .options
                        .target
                        .triple
                        .split('-')
                        .next()
                        .unwrap_or_default();
                    if matches!(target_arch, "aarch64" | "arm64") {
                        let asm_str = match op_short {
                            "dmb_ish" => "dmb ish",
                            "dmb_ishld" => "dmb ishld",
                            "dmb_ishst" => "dmb ishst",
                            "dsb_ish" => "dsb ish",
                            _ => "isb",
                        };
                        let constraints = "~{memory}";
                        let void_ty = unsafe { (sym.void_type_in_context)(ctx) };
                        let asm_fn_ty = unsafe { (sym.function_type)(void_ty, null_mut(), 0, 0) };
                        let c_asm = Self::to_cstring(asm_str);
                        let c_constr = Self::to_cstring(constraints);
                        let asm_val = unsafe {
                            (sym.get_inline_asm)(
                                asm_fn_ty,
                                c_asm.as_ptr(),
                                asm_str.len(),
                                c_constr.as_ptr(),
                                constraints.len(),
                                1,
                                0,
                                0,
                                0,
                            )
                        };
                        unsafe {
                            (sym.build_call2)(
                                builder,
                                asm_fn_ty,
                                asm_val,
                                null_mut(),
                                0,
                                c"".as_ptr(),
                            );
                        }
                    } else {
                        let ord = match op_short {
                            "dmb_ishld" => 4,
                            "dmb_ishst" => 5,
                            _ => 7,
                        };
                        unsafe { (sym.build_fence)(builder, ord, 0, c"".as_ptr()) };
                    }
                    return self.const_null(ret_ty);
                }
                "dc_cvau" | "ic_ivau" => {
                    let target_arch = self
                        .options
                        .target
                        .triple
                        .split('-')
                        .next()
                        .unwrap_or_default();
                    if matches!(target_arch, "aarch64" | "arm64") && !vals.is_empty() {
                        let asm_str = if op_short == "dc_cvau" {
                            "dc cvau, $0"
                        } else {
                            "ic ivau, $0"
                        };
                        let constraints = "r,~{memory}";
                        let addr_i64 = unsafe {
                            let vt = (sym.type_of)(vals[0]);
                            if vt == i64_ty {
                                vals[0]
                            } else if (sym.get_type_kind)(vt) == LLVM_INTEGER_TYPE_KIND {
                                let w = (sym.get_int_type_width)(vt);
                                if w < 64 {
                                    (sym.build_zext)(builder, vals[0], i64_ty, c"cm_zx".as_ptr())
                                } else {
                                    (sym.build_trunc)(builder, vals[0], i64_ty, c"cm_tr".as_ptr())
                                }
                            } else if (sym.get_type_kind)(vt) == LLVM_POINTER_TYPE_KIND {
                                (sym.build_ptr_to_int)(builder, vals[0], i64_ty, c"cm_p2i".as_ptr())
                            } else {
                                vals[0]
                            }
                        };
                        let void_ty = unsafe { (sym.void_type_in_context)(ctx) };
                        let mut param_tys = [i64_ty];
                        let asm_fn_ty =
                            unsafe { (sym.function_type)(void_ty, param_tys.as_mut_ptr(), 1, 0) };
                        let c_asm = Self::to_cstring(asm_str);
                        let c_constr = Self::to_cstring(constraints);
                        let asm_val = unsafe {
                            (sym.get_inline_asm)(
                                asm_fn_ty,
                                c_asm.as_ptr(),
                                asm_str.len(),
                                c_constr.as_ptr(),
                                constraints.len(),
                                1,
                                0,
                                0,
                                0,
                            )
                        };
                        let mut ca = [addr_i64];
                        unsafe {
                            (sym.build_call2)(
                                builder,
                                asm_fn_ty,
                                asm_val,
                                ca.as_mut_ptr(),
                                1,
                                c"".as_ptr(),
                            );
                        }
                    }
                    return self.const_null(ret_ty);
                }
                "tzcnt64" => {
                    let z = unsafe { (sym.const_int)(i1_ty, 0, 0) };
                    let mut ov = [i64_ty];
                    let mut ca = [vals[0], z];
                    let r = call_llvm_intr("llvm.cttz", &mut ov, &mut ca, false);
                    return self.push_val(r);
                }
                "blsr64" => {
                    let m1 = unsafe { (sym.const_int)(i64_ty, u64::MAX, 1) };
                    let dec = unsafe { (sym.build_add)(builder, vals[0], m1, c"blsr_d".as_ptr()) };
                    let r = unsafe { (sym.build_and)(builder, vals[0], dec, c_name.as_ptr()) };
                    return self.push_val(r);
                }
                "blsi64" => {
                    let neg = unsafe { (sym.build_neg)(builder, vals[0], c"blsi_n".as_ptr()) };
                    let r = unsafe { (sym.build_and)(builder, vals[0], neg, c_name.as_ptr()) };
                    return self.push_val(r);
                }
                "pext64" => {
                    let target_arch = self
                        .options
                        .target
                        .triple
                        .split('-')
                        .next()
                        .unwrap_or_default();
                    if !matches!(target_arch, "x86_64" | "amd64") {
                        self.record_error(format!(
                            "x86-64 BMI2 intrinsic `pext64` is unsupported on target `{}`",
                            self.options.target.triple
                        ));
                        return self.const_undef(ret_ty);
                    }
                    let mut ca = [vals[0], vals[1]];
                    let r = call_llvm_intr("llvm.x86.bmi.pext.64", &mut [], &mut ca, false);
                    return self.push_val(r);
                }
                "pdep64" => {
                    let target_arch = self
                        .options
                        .target
                        .triple
                        .split('-')
                        .next()
                        .unwrap_or_default();
                    if !matches!(target_arch, "x86_64" | "amd64") {
                        self.record_error(format!(
                            "x86-64 BMI2 intrinsic `pdep64` is unsupported on target `{}`",
                            self.options.target.triple
                        ));
                        return self.const_undef(ret_ty);
                    }
                    let mut ca = [vals[0], vals[1]];
                    let r = call_llvm_intr("llvm.x86.bmi.pdep.64", &mut [], &mut ca, false);
                    return self.push_val(r);
                }
                "clmul_prefix_xor" => {
                    let target_arch = self
                        .options
                        .target
                        .triple
                        .split('-')
                        .next()
                        .unwrap_or_default();
                    if !matches!(target_arch, "x86_64" | "amd64" | "i386" | "i686" | "x86") {
                        self.record_error(format!(
                            "x86 PCLMUL intrinsic `clmul_prefix_xor` is unsupported on target `{}`",
                            self.options.target.triple
                        ));
                        return self.const_undef(ret_ty);
                    }
                    let v2i64 = unsafe { (sym.vector_type)(i64_ty, 2) };
                    let zvec = unsafe { (sym.const_null)(v2i64) };
                    let idx0 = unsafe { (sym.const_int)(i32_ty, 0, 0) };
                    let v0 = unsafe {
                        (sym.build_insert_element)(builder, zvec, vals[0], idx0, c"cm_v0".as_ptr())
                    };
                    let mut m_elems = [unsafe { (sym.const_int)(i64_ty, u64::MAX, 1) }, unsafe {
                        (sym.const_int)(i64_ty, 0, 0)
                    }];
                    let mask_vec = unsafe { (sym.const_vector)(m_elems.as_mut_ptr(), 2) };
                    let imm0 = unsafe { (sym.const_int)(i8_ty, 0, 0) };
                    let mut ca = [v0, mask_vec, imm0];
                    let prod = call_llvm_intr("llvm.x86.pclmulqdq", &mut [], &mut ca, false);
                    let r = unsafe {
                        (sym.build_extract_element)(builder, prod, idx0, c_name.as_ptr())
                    };
                    return self.push_val(r);
                }
                "pclmulqdq" => {
                    let target_arch = self
                        .options
                        .target
                        .triple
                        .split('-')
                        .next()
                        .unwrap_or_default();
                    if !matches!(target_arch, "x86_64" | "amd64" | "i386" | "i686" | "x86") {
                        self.record_error(format!(
                            "x86 PCLMUL intrinsic `pclmulqdq` is unsupported on target `{}`",
                            self.options.target.triple
                        ));
                        return self.const_undef(ret_ty);
                    }
                    let v2i64 = unsafe { (sym.vector_type)(i64_ty, 2) };
                    let to_v2 = |v: LLVMValueRef| -> LLVMValueRef {
                        let v_raw = if unsafe { (sym.get_type_kind)((sym.type_of)(v)) }
                            == LLVM_STRUCT_TYPE_KIND
                        {
                            unsafe { (sym.build_extract_value)(builder, v, 0, c"pc_e".as_ptr()) }
                        } else {
                            v
                        };
                        if unsafe { (sym.get_type_kind)((sym.type_of)(v_raw)) }
                            == LLVM_VECTOR_TYPE_KIND
                        {
                            if unsafe { (sym.type_of)(v_raw) } == v2i64 {
                                return v_raw;
                            }
                            return unsafe {
                                (sym.build_bit_cast)(builder, v_raw, v2i64, c"pc_bc".as_ptr())
                            };
                        }
                        let slot = entry_alloca(self, v2i64, c"pc_a".as_ptr());
                        unsafe { (sym.set_alignment)(slot, 16) };
                        unsafe { (sym.build_store)(builder, v, slot) };
                        let ld =
                            unsafe { (sym.build_load2)(builder, v2i64, slot, c"pc_l".as_ptr()) };
                        unsafe { (sym.set_alignment)(ld, 16) };
                        ld
                    };
                    let va = to_v2(vals[0]);
                    let vb = to_v2(vals[1]);
                    let mut ca = [va, vb, vals[2]];
                    let prod = call_llvm_intr("llvm.x86.pclmulqdq", &mut [], &mut ca, false);
                    let ret_kind = unsafe { (sym.get_type_kind)(ret_llvm) };
                    if ret_kind == LLVM_VECTOR_TYPE_KIND {
                        let r = if ret_llvm == v2i64 {
                            prod
                        } else {
                            unsafe {
                                (sym.build_bit_cast)(builder, prod, ret_llvm, c_name.as_ptr())
                            }
                        };
                        return self.push_val(r);
                    }
                    if ret_kind == LLVM_STRUCT_TYPE_KIND {
                        let f0 = unsafe { (sym.struct_get_type_at_index)(ret_llvm, 0) };
                        if !f0.is_null()
                            && unsafe { (sym.get_type_kind)(f0) } == LLVM_VECTOR_TYPE_KIND
                        {
                            let cast = if f0 == v2i64 {
                                prod
                            } else {
                                unsafe {
                                    (sym.build_bit_cast)(builder, prod, f0, c"pc_bc".as_ptr())
                                }
                            };
                            let u = unsafe { (sym.get_undef)(ret_llvm) };
                            let r = unsafe {
                                (sym.build_insert_value)(builder, u, cast, 0, c_name.as_ptr())
                            };
                            return self.push_val(r);
                        }
                    }
                    let slot = entry_alloca(self, v2i64, c"pc_r".as_ptr());
                    unsafe { (sym.set_alignment)(slot, 16) };
                    let st = unsafe { (sym.build_store)(builder, prod, slot) };
                    unsafe { (sym.set_alignment)(st, 16) };
                    let r = unsafe { (sym.build_load2)(builder, ret_llvm, slot, c_name.as_ptr()) };
                    unsafe { (sym.set_alignment)(r, 16) };
                    return self.push_val(r);
                }
                "loadu_128" | "loada_128" | "loadu_256" | "loada_256" | "loadu_512"
                | "loada_512" => {
                    let aligned = op_short.starts_with("loada_");
                    let bytes = if op_short.ends_with("512") {
                        64u32
                    } else if op_short.ends_with("256") {
                        32u32
                    } else {
                        16u32
                    };
                    let vty = unsafe { (sym.vector_type)(i8_ty, bytes) };
                    let p = unsafe {
                        (sym.build_int_to_ptr)(builder, vals[0], ptr_ty, c"vl_p".as_ptr())
                    };
                    let vld = unsafe { (sym.build_load2)(builder, vty, p, c"vl_v".as_ptr()) };
                    unsafe { (sym.set_alignment)(vld, if aligned { bytes } else { 1 }) };
                    let ret_kind = unsafe { (sym.get_type_kind)(ret_llvm) };
                    if ret_kind == LLVM_VECTOR_TYPE_KIND {
                        let r = if ret_llvm == vty {
                            vld
                        } else {
                            unsafe { (sym.build_bit_cast)(builder, vld, ret_llvm, c_name.as_ptr()) }
                        };
                        return self.push_val(r);
                    }
                    if ret_kind == LLVM_STRUCT_TYPE_KIND {
                        let f0 = unsafe { (sym.struct_get_type_at_index)(ret_llvm, 0) };
                        if !f0.is_null()
                            && unsafe { (sym.get_type_kind)(f0) } == LLVM_VECTOR_TYPE_KIND
                        {
                            let cast = if f0 == vty {
                                vld
                            } else {
                                unsafe { (sym.build_bit_cast)(builder, vld, f0, c"vl_bc".as_ptr()) }
                            };
                            let u = unsafe { (sym.get_undef)(ret_llvm) };
                            let r = unsafe {
                                (sym.build_insert_value)(builder, u, cast, 0, c_name.as_ptr())
                            };
                            return self.push_val(r);
                        }
                    }
                    let slot = entry_alloca(self, vty, c"vl_s".as_ptr());
                    unsafe { (sym.set_alignment)(slot, bytes) };
                    let st = unsafe { (sym.build_store)(builder, vld, slot) };
                    unsafe { (sym.set_alignment)(st, bytes) };
                    let r = unsafe { (sym.build_load2)(builder, ret_llvm, slot, c_name.as_ptr()) };
                    unsafe { (sym.set_alignment)(r, bytes) };
                    return self.push_val(r);
                }
                "storeu_128" | "storea_128" | "storeu_256" | "storea_256" | "storeu_512"
                | "storea_512" => {
                    let aligned = op_short.starts_with("storea_");
                    let bytes = if op_short.ends_with("512") {
                        64u32
                    } else if op_short.ends_with("256") {
                        32u32
                    } else {
                        16u32
                    };
                    let vty = unsafe { (sym.vector_type)(i8_ty, bytes) };
                    let v_unwrapped = if unsafe { (sym.get_type_kind)((sym.type_of)(vals[1])) }
                        == LLVM_STRUCT_TYPE_KIND
                    {
                        unsafe { (sym.build_extract_value)(builder, vals[1], 0, c"vs_e".as_ptr()) }
                    } else {
                        vals[1]
                    };
                    let vval = if unsafe { (sym.get_type_kind)((sym.type_of)(v_unwrapped)) }
                        == LLVM_VECTOR_TYPE_KIND
                    {
                        if unsafe { (sym.type_of)(v_unwrapped) } == vty {
                            v_unwrapped
                        } else {
                            unsafe {
                                (sym.build_bit_cast)(builder, v_unwrapped, vty, c"vs_bc".as_ptr())
                            }
                        }
                    } else {
                        let slot = entry_alloca(self, vty, c"vs_s".as_ptr());
                        unsafe { (sym.set_alignment)(slot, bytes) };
                        let st0 = unsafe { (sym.build_store)(builder, vals[1], slot) };
                        unsafe { (sym.set_alignment)(st0, bytes) };
                        let ld = unsafe { (sym.build_load2)(builder, vty, slot, c"vs_v".as_ptr()) };
                        unsafe { (sym.set_alignment)(ld, bytes) };
                        ld
                    };
                    let p = unsafe {
                        (sym.build_int_to_ptr)(builder, vals[0], ptr_ty, c"vs_p".as_ptr())
                    };
                    let st = unsafe { (sym.build_store)(builder, vval, p) };
                    unsafe { (sym.set_alignment)(st, if aligned { bytes } else { 1 }) };
                    return self.const_null(ret_ty);
                }
                "splat_epi8" | "splat_epi8_256" | "splat_epi32" | "splat_epi64" => {
                    let bytes = if canonical_name.contains(".avx512.") || op_short.ends_with("512")
                    {
                        64u32
                    } else if canonical_name.contains(".avx2.") || op_short.ends_with("256") {
                        32u32
                    } else {
                        16u32
                    };
                    let (elem_ty, elem_bytes) = if op_short.contains("epi64") {
                        (i64_ty, 8u32)
                    } else if op_short.contains("epi32") {
                        (i32_ty, 4u32)
                    } else {
                        (i8_ty, 1u32)
                    };
                    let lanes = bytes / elem_bytes;
                    let vty = unsafe { (sym.vector_type)(elem_ty, lanes) };
                    let undef = unsafe { (sym.get_undef)(vty) };
                    let idx0 = unsafe { (sym.const_int)(i32_ty, 0, 0) };
                    let v0 = unsafe {
                        (sym.build_insert_element)(builder, undef, vals[0], idx0, c"sp0".as_ptr())
                    };
                    let mask = unsafe { (sym.const_null)((sym.vector_type)(i32_ty, lanes)) };
                    let sv = unsafe {
                        (sym.build_shuffle_vector)(builder, v0, undef, mask, c"splat".as_ptr())
                    };
                    let ret_kind = unsafe { (sym.get_type_kind)(ret_llvm) };
                    if ret_kind == LLVM_VECTOR_TYPE_KIND {
                        let r = if ret_llvm == vty {
                            sv
                        } else {
                            unsafe { (sym.build_bit_cast)(builder, sv, ret_llvm, c_name.as_ptr()) }
                        };
                        return self.push_val(r);
                    }
                    if ret_kind == LLVM_STRUCT_TYPE_KIND {
                        let f0 = unsafe { (sym.struct_get_type_at_index)(ret_llvm, 0) };
                        if !f0.is_null()
                            && unsafe { (sym.get_type_kind)(f0) } == LLVM_VECTOR_TYPE_KIND
                        {
                            let cast = if f0 == vty {
                                sv
                            } else {
                                unsafe { (sym.build_bit_cast)(builder, sv, f0, c"sp_bc".as_ptr()) }
                            };
                            let u = unsafe { (sym.get_undef)(ret_llvm) };
                            let r = unsafe {
                                (sym.build_insert_value)(builder, u, cast, 0, c_name.as_ptr())
                            };
                            return self.push_val(r);
                        }
                    }
                    let slot = entry_alloca(self, vty, c"sp_s".as_ptr());
                    unsafe { (sym.set_alignment)(slot, bytes) };
                    let st = unsafe { (sym.build_store)(builder, sv, slot) };
                    unsafe { (sym.set_alignment)(st, bytes) };
                    let r = unsafe { (sym.build_load2)(builder, ret_llvm, slot, c_name.as_ptr()) };
                    unsafe { (sym.set_alignment)(r, bytes) };
                    return self.push_val(r);
                }
                "vmovb2m" | "vpcmpeqb_mask" | "vpcmpltu8_mask" | "vpcmpgtu8_mask"
                | "vpcmpgtb_mask" => {
                    let vty = unsafe { (sym.vector_type)(i8_ty, 64) };
                    let to_vec64 = |v: LLVMValueRef| -> LLVMValueRef {
                        let v_raw = if unsafe { (sym.get_type_kind)((sym.type_of)(v)) }
                            == LLVM_STRUCT_TYPE_KIND
                        {
                            unsafe { (sym.build_extract_value)(builder, v, 0, c"tv64_e".as_ptr()) }
                        } else {
                            v
                        };
                        if unsafe { (sym.get_type_kind)((sym.type_of)(v_raw)) }
                            == LLVM_VECTOR_TYPE_KIND
                        {
                            if unsafe { (sym.type_of)(v_raw) } == vty {
                                return v_raw;
                            }
                            return unsafe {
                                (sym.build_bit_cast)(builder, v_raw, vty, c"tv64_bc".as_ptr())
                            };
                        }
                        let slot = entry_alloca(self, vty, c"tv64".as_ptr());
                        unsafe { (sym.set_alignment)(slot, 64) };
                        let st = unsafe { (sym.build_store)(builder, v, slot) };
                        unsafe { (sym.set_alignment)(st, 64) };
                        let ld =
                            unsafe { (sym.build_load2)(builder, vty, slot, c"tv64_l".as_ptr()) };
                        unsafe { (sym.set_alignment)(ld, 64) };
                        ld
                    };
                    let va = to_vec64(vals[0]);
                    let cmp = if op_short == "vmovb2m" {
                        let zv = unsafe { (sym.const_null)(vty) };
                        unsafe { (sym.build_icmp)(builder, LLVM_INT_SLT, va, zv, c"m64".as_ptr()) }
                    } else {
                        let vb = to_vec64(vals[1]);
                        let pred = match op_short {
                            "vpcmpeqb_mask" => LLVM_INT_EQ,
                            "vpcmpltu8_mask" => LLVM_INT_ULT,
                            "vpcmpgtu8_mask" => LLVM_INT_UGT,
                            _ => LLVM_INT_SGT,
                        };
                        unsafe { (sym.build_icmp)(builder, pred, va, vb, c"m64".as_ptr()) }
                    };
                    let r = unsafe { (sym.build_bit_cast)(builder, cmp, i64_ty, c_name.as_ptr()) };
                    return self.push_val(r);
                }
                "pcmpeqb" | "pcmpeqb_256" | "vpcmpeqb" | "pcmpgtb" | "pcmpgtb_256" | "vpcmpgtb"
                | "pcmpltu8" | "pcmpltu8_256" | "vpcmpltu8" | "pand" | "pand_256" | "vpand"
                | "vpandq" | "por" | "por_256" | "vpor" | "vporq" | "pxor" | "pxor_256"
                | "vpxor" | "vpxorq" | "pandn" | "pandn_256" | "vpandn" | "paddb" | "paddb_256"
                | "vpaddb" | "psubb" | "psubb_256" | "vpsubb" | "pminub" | "vpminub" | "pmaxub"
                | "vpmaxub" | "pmovmskb" | "pmovmskb_256" | "vpmovmskb" | "pshufb"
                | "pshufb_256" | "vpshufb" | "psrl_nibble" | "psrl_nibble_256" | "vpsrl_nibble"
                | "paddd" | "vpaddd" | "psubd" | "vpsubd" | "addpd" | "vaddpd" | "subpd"
                | "vsubpd" | "mulpd" | "vmulpd" | "divpd" | "vdivpd" => {
                    let bytes = if canonical_name.contains(".avx512.") || op_short.ends_with("512")
                    {
                        64u32
                    } else if canonical_name.contains(".avx2.")
                        || op_short.ends_with("_256")
                        || op_short.starts_with('v')
                    {
                        32u32
                    } else {
                        16u32
                    };
                    let base_op = op_short
                        .strip_suffix("_256")
                        .unwrap_or(op_short)
                        .strip_prefix('v')
                        .unwrap_or(op_short.strip_suffix("_256").unwrap_or(op_short));
                    let f64_ty = unsafe { (sym.double_type_in_context)(ctx) };
                    let (elem_ty, elem_bytes) = match base_op {
                        "paddd" | "psubd" => (i32_ty, 4u32),
                        "addpd" | "subpd" | "mulpd" | "divpd" => (f64_ty, 8u32),
                        _ => (i8_ty, 1u32),
                    };
                    let lanes = bytes / elem_bytes;
                    let vty = unsafe { (sym.vector_type)(elem_ty, lanes) };
                    let to_vec = |v: LLVMValueRef| -> LLVMValueRef {
                        let v_raw = if unsafe { (sym.get_type_kind)((sym.type_of)(v)) }
                            == LLVM_STRUCT_TYPE_KIND
                        {
                            unsafe { (sym.build_extract_value)(builder, v, 0, c"tv_e".as_ptr()) }
                        } else {
                            v
                        };
                        if unsafe { (sym.get_type_kind)((sym.type_of)(v_raw)) }
                            == LLVM_VECTOR_TYPE_KIND
                        {
                            if unsafe { (sym.type_of)(v_raw) } == vty {
                                return v_raw;
                            }
                            return unsafe {
                                (sym.build_bit_cast)(builder, v_raw, vty, c"tv_bc".as_ptr())
                            };
                        }
                        let slot = entry_alloca(self, vty, c"tv".as_ptr());
                        unsafe { (sym.set_alignment)(slot, bytes) };
                        let st = unsafe { (sym.build_store)(builder, v, slot) };
                        unsafe { (sym.set_alignment)(st, bytes) };
                        let ld = unsafe { (sym.build_load2)(builder, vty, slot, c"tv_l".as_ptr()) };
                        unsafe { (sym.set_alignment)(ld, bytes) };
                        ld
                    };
                    let from_vec = |v: LLVMValueRef| -> LLVMValueRef {
                        let ret_kind = unsafe { (sym.get_type_kind)(ret_llvm) };
                        if ret_kind == LLVM_VECTOR_TYPE_KIND {
                            return if ret_llvm == vty {
                                v
                            } else {
                                unsafe {
                                    (sym.build_bit_cast)(builder, v, ret_llvm, c_name.as_ptr())
                                }
                            };
                        }
                        if ret_kind == LLVM_STRUCT_TYPE_KIND {
                            let f0 = unsafe { (sym.struct_get_type_at_index)(ret_llvm, 0) };
                            if !f0.is_null()
                                && unsafe { (sym.get_type_kind)(f0) } == LLVM_VECTOR_TYPE_KIND
                            {
                                let cast = if f0 == vty {
                                    v
                                } else {
                                    unsafe {
                                        (sym.build_bit_cast)(builder, v, f0, c"fv_bc".as_ptr())
                                    }
                                };
                                let u = unsafe { (sym.get_undef)(ret_llvm) };
                                return unsafe {
                                    (sym.build_insert_value)(builder, u, cast, 0, c_name.as_ptr())
                                };
                            }
                        }
                        let slot = entry_alloca(self, vty, c"fv".as_ptr());
                        unsafe { (sym.set_alignment)(slot, bytes) };
                        let st = unsafe { (sym.build_store)(builder, v, slot) };
                        unsafe { (sym.set_alignment)(st, bytes) };
                        let ld =
                            unsafe { (sym.build_load2)(builder, ret_llvm, slot, c_name.as_ptr()) };
                        unsafe { (sym.set_alignment)(ld, bytes) };
                        ld
                    };
                    match base_op {
                        "pmovmskb" => {
                            let va = to_vec(vals[0]);
                            let mut ca = [va];
                            let intr = if bytes == 32 {
                                "llvm.x86.avx2.pmovmskb"
                            } else {
                                "llvm.x86.sse2.pmovmskb.128"
                            };
                            let r = call_llvm_intr(intr, &mut [], &mut ca, false);
                            return self.push_val(r);
                        }
                        "pshufb" => {
                            let va = to_vec(vals[0]);
                            let vb = to_vec(vals[1]);
                            let mut ca = [va, vb];
                            let intr = if bytes == 64 {
                                "llvm.x86.avx512.pshuf.b.512"
                            } else if bytes == 32 {
                                "llvm.x86.avx2.pshuf.b"
                            } else {
                                "llvm.x86.ssse3.pshuf.b.128"
                            };
                            let rv = call_llvm_intr(intr, &mut [], &mut ca, false);
                            return self.push_val(from_vec(rv));
                        }
                        "psrl_nibble" => {
                            let va = to_vec(vals[0]);
                            let mut fours =
                                vec![unsafe { (sym.const_int)(i8_ty, 4, 0) }; lanes as usize];
                            let sh = unsafe { (sym.const_vector)(fours.as_mut_ptr(), lanes) };
                            let rv = unsafe { (sym.build_lshr)(builder, va, sh, c"nib".as_ptr()) };
                            return self.push_val(from_vec(rv));
                        }
                        "pcmpeqb" | "pcmpgtb" | "pcmpltu8" => {
                            let va = to_vec(vals[0]);
                            let vb = to_vec(vals[1]);
                            let pred = match base_op {
                                "pcmpeqb" => LLVM_INT_EQ,
                                "pcmpgtb" => LLVM_INT_SGT,
                                _ => LLVM_INT_ULT,
                            };
                            let c1 =
                                unsafe { (sym.build_icmp)(builder, pred, va, vb, c"vc".as_ptr()) };
                            let rv = unsafe { (sym.build_sext)(builder, c1, vty, c"vm".as_ptr()) };
                            return self.push_val(from_vec(rv));
                        }
                        "pminub" | "pmaxub" => {
                            let va = to_vec(vals[0]);
                            let vb = to_vec(vals[1]);
                            let intr = if base_op == "pminub" {
                                "llvm.umin"
                            } else {
                                "llvm.umax"
                            };
                            let mut ov = [vty];
                            let mut ca = [va, vb];
                            let rv = call_llvm_intr(intr, &mut ov, &mut ca, false);
                            return self.push_val(from_vec(rv));
                        }
                        "pand" | "pandq" | "por" | "porq" | "pxor" | "pxorq" | "pandn"
                        | "paddb" | "psubb" | "paddd" | "psubd" => {
                            let va = to_vec(vals[0]);
                            let vb = to_vec(vals[1]);
                            let rv = match base_op {
                                "pand" | "pandq" => unsafe {
                                    (sym.build_and)(builder, va, vb, c"vb".as_ptr())
                                },
                                "por" | "porq" => unsafe {
                                    (sym.build_or)(builder, va, vb, c"vb".as_ptr())
                                },
                                "pxor" | "pxorq" => unsafe {
                                    (sym.build_xor)(builder, va, vb, c"vb".as_ptr())
                                },
                                "pandn" => {
                                    let na =
                                        unsafe { (sym.build_not)(builder, va, c"vn".as_ptr()) };
                                    unsafe { (sym.build_and)(builder, na, vb, c"vb".as_ptr()) }
                                }
                                "paddb" | "paddd" => unsafe {
                                    (sym.build_add)(builder, va, vb, c"vb".as_ptr())
                                },
                                _ => unsafe { (sym.build_sub)(builder, va, vb, c"vb".as_ptr()) },
                            };
                            return self.push_val(from_vec(rv));
                        }
                        "addpd" | "subpd" | "mulpd" | "divpd" => {
                            let va = to_vec(vals[0]);
                            let vb = to_vec(vals[1]);
                            let rv = match base_op {
                                "addpd" => unsafe {
                                    (sym.build_fadd)(builder, va, vb, c"vf".as_ptr())
                                },
                                "subpd" => unsafe {
                                    (sym.build_fsub)(builder, va, vb, c"vf".as_ptr())
                                },
                                "mulpd" => unsafe {
                                    (sym.build_fmul)(builder, va, vb, c"vf".as_ptr())
                                },
                                _ => unsafe { (sym.build_fdiv)(builder, va, vb, c"vf".as_ptr()) },
                            };
                            return self.push_val(from_vec(rv));
                        }
                        _ => {}
                    }
                }
                // ── 8. Portable First-Class LLVM `<N x T>` SIMD Intrinsics ────────
                op if op.starts_with("simd_") => {
                    let is_float_kind = |k: c_int| -> bool {
                        matches!(
                            k,
                            LLVM_HALF_TYPE_KIND
                                | LLVM_BFLOAT_TYPE_KIND
                                | LLVM_FLOAT_TYPE_KIND
                                | LLVM_DOUBLE_TYPE_KIND
                        )
                    };
                    // Typed SIMD operands keep their provenance through verification.
                    // Only raw machine addresses require an integer-to-pointer cast.
                    let simd_address = |value: LLVMValueRef| unsafe {
                        if (sym.get_type_kind)((sym.type_of)(value)) == LLVM_POINTER_TYPE_KIND {
                            value
                        } else {
                            (sym.build_int_to_ptr)(builder, value, ptr_ty, c"simd_addr".as_ptr())
                        }
                    };
                    let vec_align_bytes = |vty: LLVMTypeRef| -> u32 {
                        let lanes = unsafe { (sym.get_vector_size)(vty) }.max(1);
                        let elem = unsafe { (sym.get_element_type)(vty) };
                        let elem_bytes = match unsafe { (sym.get_type_kind)(elem) } {
                            LLVM_INTEGER_TYPE_KIND => {
                                unsafe { (sym.get_int_type_width)(elem) }.div_ceil(8).max(1)
                            }
                            LLVM_HALF_TYPE_KIND | LLVM_BFLOAT_TYPE_KIND => 2,
                            LLVM_FLOAT_TYPE_KIND => 4,
                            LLVM_DOUBLE_TYPE_KIND => 8,
                            _ => 8,
                        };
                        let total = elem_bytes.saturating_mul(lanes);
                        total
                            .checked_next_power_of_two()
                            .unwrap_or(64)
                            .clamp(elem_bytes, 64)
                    };
                    let u0 = arg_unsigned.first().copied().unwrap_or(false);
                    match op {
                        "simd_load_unaligned" | "simd_load_aligned" => {
                            let aligned = op == "simd_load_aligned";
                            let p = simd_address(vals[0]);
                            let ld =
                                unsafe { (sym.build_load2)(builder, ret_llvm, p, c_name.as_ptr()) };
                            let align = if aligned {
                                vec_align_bytes(ret_llvm)
                            } else {
                                1
                            };
                            unsafe { (sym.set_alignment)(ld, align) };
                            return self.push_val(ld);
                        }
                        "simd_store_unaligned" | "simd_store_aligned" => {
                            let aligned = op == "simd_store_aligned";
                            let vty = unsafe { (sym.type_of)(vals[1]) };
                            let p = simd_address(vals[0]);
                            let st = unsafe { (sym.build_store)(builder, vals[1], p) };
                            let align = if aligned { vec_align_bytes(vty) } else { 1 };
                            unsafe { (sym.set_alignment)(st, align) };
                            return self.const_null(ret_ty);
                        }
                        "simd_masked_load" => {
                            let lanes = unsafe { (sym.get_vector_size)(ret_llvm) }.max(1);
                            let in_ty = unsafe { (sym.int_type_in_context)(ctx, lanes) };
                            let m_int = if lanes < 64 {
                                unsafe {
                                    (sym.build_trunc)(builder, vals[1], in_ty, c"sml_t".as_ptr())
                                }
                            } else {
                                vals[1]
                            };
                            let mask_vty = unsafe { (sym.vector_type)(i1_ty, lanes) };
                            let mask_v = unsafe {
                                (sym.build_bit_cast)(builder, m_int, mask_vty, c"sml_m".as_ptr())
                            };
                            let p = simd_address(vals[0]);
                            let align_c = unsafe { (sym.const_int)(i32_ty, 1, 0) };
                            let mut ov = [ret_llvm, ptr_ty];
                            let mut ca = [p, align_c, mask_v, vals[2]];
                            let r = call_llvm_intr("llvm.masked.load", &mut ov, &mut ca, false);
                            return self.push_val(r);
                        }
                        "simd_masked_store" => {
                            let vty = unsafe { (sym.type_of)(vals[2]) };
                            let lanes = unsafe { (sym.get_vector_size)(vty) }.max(1);
                            let in_ty = unsafe { (sym.int_type_in_context)(ctx, lanes) };
                            let m_int = if lanes < 64 {
                                unsafe {
                                    (sym.build_trunc)(builder, vals[1], in_ty, c"sms_t".as_ptr())
                                }
                            } else {
                                vals[1]
                            };
                            let mask_vty = unsafe { (sym.vector_type)(i1_ty, lanes) };
                            let mask_v = unsafe {
                                (sym.build_bit_cast)(builder, m_int, mask_vty, c"sms_m".as_ptr())
                            };
                            let p = simd_address(vals[0]);
                            let align_c = unsafe { (sym.const_int)(i32_ty, 1, 0) };
                            let mut ov = [vty, ptr_ty];
                            let mut ca = [vals[2], p, align_c, mask_v];
                            call_llvm_intr("llvm.masked.store", &mut ov, &mut ca, true);
                            return self.const_null(ret_ty);
                        }
                        "simd_splat" => {
                            let lanes = unsafe { (sym.get_vector_size)(ret_llvm) }.max(1);
                            let undef = unsafe { (sym.get_undef)(ret_llvm) };
                            let idx0 = unsafe { (sym.const_int)(i32_ty, 0, 0) };
                            let v0 = unsafe {
                                (sym.build_insert_element)(
                                    builder,
                                    undef,
                                    vals[0],
                                    idx0,
                                    c"ssp0".as_ptr(),
                                )
                            };
                            let mask =
                                unsafe { (sym.const_null)((sym.vector_type)(i32_ty, lanes)) };
                            let r = unsafe {
                                (sym.build_shuffle_vector)(
                                    builder,
                                    v0,
                                    undef,
                                    mask,
                                    c_name.as_ptr(),
                                )
                            };
                            return self.push_val(r);
                        }
                        "simd_extract" => {
                            let idx = unsafe {
                                (sym.build_trunc)(builder, vals[1], i32_ty, c"se_i".as_ptr())
                            };
                            let r = unsafe {
                                (sym.build_extract_element)(builder, vals[0], idx, c_name.as_ptr())
                            };
                            return self.push_val(r);
                        }
                        "simd_insert" => {
                            let idx = unsafe {
                                (sym.build_trunc)(builder, vals[1], i32_ty, c"si_i".as_ptr())
                            };
                            let r = unsafe {
                                (sym.build_insert_element)(
                                    builder,
                                    vals[0],
                                    vals[2],
                                    idx,
                                    c_name.as_ptr(),
                                )
                            };
                            return self.push_val(r);
                        }
                        "simd_bitcast" => {
                            let src_ty = unsafe { (sym.type_of)(vals[0]) };
                            let bit_width = |ty: LLVMTypeRef| -> Option<u32> {
                                let k = unsafe { (sym.get_type_kind)(ty) };
                                match k {
                                    LLVM_INTEGER_TYPE_KIND => {
                                        Some(unsafe { (sym.get_int_type_width)(ty) })
                                    }
                                    LLVM_HALF_TYPE_KIND | LLVM_BFLOAT_TYPE_KIND => Some(16),
                                    LLVM_FLOAT_TYPE_KIND => Some(32),
                                    LLVM_DOUBLE_TYPE_KIND => Some(64),
                                    LLVM_VECTOR_TYPE_KIND => {
                                        let lanes = unsafe { (sym.get_vector_size)(ty) };
                                        let elem = unsafe { (sym.get_element_type)(ty) };
                                        let ek = unsafe { (sym.get_type_kind)(elem) };
                                        let ew = match ek {
                                            LLVM_INTEGER_TYPE_KIND => {
                                                let w = unsafe { (sym.get_int_type_width)(elem) };
                                                // Reject `i1` bool vectors from raw bitcast.
                                                if w < 8 {
                                                    return None;
                                                }
                                                w
                                            }
                                            LLVM_HALF_TYPE_KIND | LLVM_BFLOAT_TYPE_KIND => 16,
                                            LLVM_FLOAT_TYPE_KIND => 32,
                                            LLVM_DOUBLE_TYPE_KIND => 64,
                                            _ => return None,
                                        };
                                        lanes.checked_mul(ew)
                                    }
                                    _ => None,
                                }
                            };
                            if let (Some(sw), Some(dw)) = (bit_width(src_ty), bit_width(ret_llvm))
                                && sw == dw
                            {
                                let r = unsafe {
                                    (sym.build_bit_cast)(
                                        builder,
                                        vals[0],
                                        ret_llvm,
                                        c_name.as_ptr(),
                                    )
                                };
                                return self.push_val(r);
                            }
                            self.build_trap();
                            return self.const_undef(ret_ty);
                        }
                        "simd_cast" => {
                            let src_ty = unsafe { (sym.type_of)(vals[0]) };
                            if src_ty == ret_llvm {
                                return self.push_val(vals[0]);
                            }
                            let se = unsafe { (sym.get_element_type)(src_ty) };
                            let de = unsafe { (sym.get_element_type)(ret_llvm) };
                            let sk = unsafe { (sym.get_type_kind)(se) };
                            let dk = unsafe { (sym.get_type_kind)(de) };
                            let r = match (is_float_kind(sk), is_float_kind(dk)) {
                                (true, true) => {
                                    let sb = if sk == LLVM_DOUBLE_TYPE_KIND {
                                        64
                                    } else if sk == LLVM_FLOAT_TYPE_KIND {
                                        32
                                    } else {
                                        16
                                    };
                                    let db = if dk == LLVM_DOUBLE_TYPE_KIND {
                                        64
                                    } else if dk == LLVM_FLOAT_TYPE_KIND {
                                        32
                                    } else {
                                        16
                                    };
                                    if db > sb {
                                        unsafe {
                                            (sym.build_fp_ext)(
                                                builder,
                                                vals[0],
                                                ret_llvm,
                                                c_name.as_ptr(),
                                            )
                                        }
                                    } else {
                                        unsafe {
                                            (sym.build_fp_trunc)(
                                                builder,
                                                vals[0],
                                                ret_llvm,
                                                c_name.as_ptr(),
                                            )
                                        }
                                    }
                                }
                                (true, false) => {
                                    // Issue 0107: Use total, poison-free vector saturating
                                    // `llvm.fptoui.sat` / `llvm.fptosi.sat` for `Simd.cast`.
                                    let intr_name = if ret_unsigned {
                                        "llvm.fptoui.sat"
                                    } else {
                                        "llvm.fptosi.sat"
                                    };
                                    let mut ov = [ret_llvm, src_ty];
                                    let mut ca = [vals[0]];
                                    call_llvm_intr(intr_name, &mut ov, &mut ca, false)
                                }
                                (false, true) => {
                                    if u0 {
                                        unsafe {
                                            (sym.build_ui_to_fp)(
                                                builder,
                                                vals[0],
                                                ret_llvm,
                                                c_name.as_ptr(),
                                            )
                                        }
                                    } else {
                                        unsafe {
                                            (sym.build_si_to_fp)(
                                                builder,
                                                vals[0],
                                                ret_llvm,
                                                c_name.as_ptr(),
                                            )
                                        }
                                    }
                                }
                                (false, false) => {
                                    let sw = unsafe { (sym.get_int_type_width)(se) };
                                    let dw = unsafe { (sym.get_int_type_width)(de) };
                                    if dw < sw {
                                        unsafe {
                                            (sym.build_trunc)(
                                                builder,
                                                vals[0],
                                                ret_llvm,
                                                c_name.as_ptr(),
                                            )
                                        }
                                    } else if dw > sw {
                                        if u0 {
                                            unsafe {
                                                (sym.build_zext)(
                                                    builder,
                                                    vals[0],
                                                    ret_llvm,
                                                    c_name.as_ptr(),
                                                )
                                            }
                                        } else {
                                            unsafe {
                                                (sym.build_sext)(
                                                    builder,
                                                    vals[0],
                                                    ret_llvm,
                                                    c_name.as_ptr(),
                                                )
                                            }
                                        }
                                    } else {
                                        vals[0]
                                    }
                                }
                            };
                            return self.push_val(r);
                        }
                        "simd_div_has_trap" => {
                            let vty = unsafe { (sym.type_of)(vals[0]) };
                            let elem = unsafe { (sym.get_element_type)(vty) };
                            let is_f = is_float_kind(unsafe { (sym.get_type_kind)(elem) });
                            if is_f {
                                let z = unsafe { (sym.const_int)(i1_ty, 0, 0) };
                                return self.push_val(z);
                            }
                            let lanes = unsafe { (sym.get_vector_size)(vty) }.max(1);
                            let zero_vec = unsafe { (sym.const_null)(vty) };
                            let eq_zero = unsafe {
                                (sym.build_icmp)(
                                    builder,
                                    LLVM_INT_EQ,
                                    vals[1],
                                    zero_vec,
                                    c"sdiv_eq0".as_ptr(),
                                )
                            };
                            let bad_lanes = if !u0 {
                                let w = unsafe { (sym.get_int_type_width)(elem) }.max(1);
                                let min_s = unsafe {
                                    (sym.const_int)(elem, 1u64.wrapping_shl(w.saturating_sub(1)), 0)
                                };
                                let neg1_s = unsafe { (sym.const_int)(elem, u64::MAX, 1) };
                                let mut min_elems = vec![min_s; lanes as usize];
                                let mut neg1_elems = vec![neg1_s; lanes as usize];
                                let min_vec =
                                    unsafe { (sym.const_vector)(min_elems.as_mut_ptr(), lanes) };
                                let neg1_vec =
                                    unsafe { (sym.const_vector)(neg1_elems.as_mut_ptr(), lanes) };
                                let is_min = unsafe {
                                    (sym.build_icmp)(
                                        builder,
                                        LLVM_INT_EQ,
                                        vals[0],
                                        min_vec,
                                        c"sdiv_min".as_ptr(),
                                    )
                                };
                                let is_neg1 = unsafe {
                                    (sym.build_icmp)(
                                        builder,
                                        LLVM_INT_EQ,
                                        vals[1],
                                        neg1_vec,
                                        c"sdiv_n1".as_ptr(),
                                    )
                                };
                                let is_ovf = unsafe {
                                    (sym.build_and)(builder, is_min, is_neg1, c"sdiv_ovf".as_ptr())
                                };
                                unsafe {
                                    (sym.build_or)(builder, eq_zero, is_ovf, c"sdiv_badv".as_ptr())
                                }
                            } else {
                                eq_zero
                            };
                            let mask_int_ty = unsafe { (sym.int_type_in_context)(ctx, lanes) };
                            let mask_bits = unsafe {
                                (sym.build_bit_cast)(
                                    builder,
                                    bad_lanes,
                                    mask_int_ty,
                                    c"sdiv_bits".as_ptr(),
                                )
                            };
                            let zero_bits = unsafe { (sym.const_int)(mask_int_ty, 0, 0) };
                            let any_bad = unsafe {
                                (sym.build_icmp)(
                                    builder,
                                    LLVM_INT_NE,
                                    mask_bits,
                                    zero_bits,
                                    c_name.as_ptr(),
                                )
                            };
                            return self.push_val(any_bad);
                        }
                        "simd_add" | "simd_sub" | "simd_mul" | "simd_div" | "simd_rem" => {
                            let vty = unsafe { (sym.type_of)(vals[0]) };
                            let elem = unsafe { (sym.get_element_type)(vty) };
                            let is_f = is_float_kind(unsafe { (sym.get_type_kind)(elem) });
                            let r = match (op, is_f, u0) {
                                ("simd_add", true, _) => unsafe {
                                    (sym.build_fadd)(builder, vals[0], vals[1], c_name.as_ptr())
                                },
                                ("simd_add", false, _) => unsafe {
                                    (sym.build_add)(builder, vals[0], vals[1], c_name.as_ptr())
                                },
                                ("simd_sub", true, _) => unsafe {
                                    (sym.build_fsub)(builder, vals[0], vals[1], c_name.as_ptr())
                                },
                                ("simd_sub", false, _) => unsafe {
                                    (sym.build_sub)(builder, vals[0], vals[1], c_name.as_ptr())
                                },
                                ("simd_mul", true, _) => unsafe {
                                    (sym.build_fmul)(builder, vals[0], vals[1], c_name.as_ptr())
                                },
                                ("simd_mul", false, _) => unsafe {
                                    (sym.build_mul)(builder, vals[0], vals[1], c_name.as_ptr())
                                },
                                ("simd_div", true, _) => unsafe {
                                    (sym.build_fdiv)(builder, vals[0], vals[1], c_name.as_ptr())
                                },
                                ("simd_div", false, true) => unsafe {
                                    (sym.build_udiv)(builder, vals[0], vals[1], c_name.as_ptr())
                                },
                                ("simd_div", false, false) => unsafe {
                                    (sym.build_sdiv)(builder, vals[0], vals[1], c_name.as_ptr())
                                },
                                ("simd_rem", true, _) => unsafe {
                                    (sym.build_frem)(builder, vals[0], vals[1], c_name.as_ptr())
                                },
                                ("simd_rem", false, true) => unsafe {
                                    (sym.build_urem)(builder, vals[0], vals[1], c_name.as_ptr())
                                },
                                _ => unsafe {
                                    (sym.build_srem)(builder, vals[0], vals[1], c_name.as_ptr())
                                },
                            };
                            return self.push_val(r);
                        }
                        "simd_neg" => {
                            let vty = unsafe { (sym.type_of)(vals[0]) };
                            let elem = unsafe { (sym.get_element_type)(vty) };
                            let is_f = is_float_kind(unsafe { (sym.get_type_kind)(elem) });
                            let r = if is_f {
                                unsafe { (sym.build_fneg)(builder, vals[0], c_name.as_ptr()) }
                            } else {
                                unsafe { (sym.build_neg)(builder, vals[0], c_name.as_ptr()) }
                            };
                            return self.push_val(r);
                        }
                        "simd_abs" => {
                            let vty = unsafe { (sym.type_of)(vals[0]) };
                            let elem = unsafe { (sym.get_element_type)(vty) };
                            let is_f = is_float_kind(unsafe { (sym.get_type_kind)(elem) });
                            let r = if is_f {
                                let mut ov = [vty];
                                let mut ca = [vals[0]];
                                call_llvm_intr("llvm.fabs", &mut ov, &mut ca, false)
                            } else if u0 {
                                vals[0]
                            } else {
                                let z = unsafe { (sym.const_int)(i1_ty, 0, 0) };
                                let mut ov = [vty];
                                let mut ca = [vals[0], z];
                                call_llvm_intr("llvm.abs", &mut ov, &mut ca, false)
                            };
                            return self.push_val(r);
                        }
                        "simd_min" | "simd_max" => {
                            let vty = unsafe { (sym.type_of)(vals[0]) };
                            let elem = unsafe { (sym.get_element_type)(vty) };
                            let is_f = is_float_kind(unsafe { (sym.get_type_kind)(elem) });
                            let intr = match (op, is_f, u0) {
                                ("simd_min", true, _) => "llvm.minnum",
                                ("simd_max", true, _) => "llvm.maxnum",
                                ("simd_min", false, true) => "llvm.umin",
                                ("simd_max", false, true) => "llvm.umax",
                                ("simd_min", false, false) => "llvm.smin",
                                _ => "llvm.smax",
                            };
                            let mut ov = [vty];
                            let mut ca = [vals[0], vals[1]];
                            let r = call_llvm_intr(intr, &mut ov, &mut ca, false);
                            return self.push_val(r);
                        }
                        "simd_sat_add" | "simd_sat_sub" => {
                            let vty = unsafe { (sym.type_of)(vals[0]) };
                            let intr = match (op, u0) {
                                ("simd_sat_add", true) => "llvm.uadd.sat",
                                ("simd_sat_add", false) => "llvm.sadd.sat",
                                ("simd_sat_sub", true) => "llvm.usub.sat",
                                _ => "llvm.ssub.sat",
                            };
                            let mut ov = [vty];
                            let mut ca = [vals[0], vals[1]];
                            let r = call_llvm_intr(intr, &mut ov, &mut ca, false);
                            return self.push_val(r);
                        }
                        "simd_fma" => {
                            let vty = unsafe { (sym.type_of)(vals[0]) };
                            let mut ov = [vty];
                            let mut ca = [vals[0], vals[1], vals[2]];
                            let r = call_llvm_intr("llvm.fma", &mut ov, &mut ca, false);
                            return self.push_val(r);
                        }
                        "simd_sqrt" | "simd_floor" | "simd_ceil" | "simd_trunc" | "simd_round" => {
                            let vty = unsafe { (sym.type_of)(vals[0]) };
                            let intr = match op {
                                "simd_sqrt" => "llvm.sqrt",
                                "simd_floor" => "llvm.floor",
                                "simd_ceil" => "llvm.ceil",
                                "simd_trunc" => "llvm.trunc",
                                _ => "llvm.roundeven",
                            };
                            let mut ov = [vty];
                            let mut ca = [vals[0]];
                            let r = call_llvm_intr(intr, &mut ov, &mut ca, false);
                            return self.push_val(r);
                        }
                        "simd_and" | "simd_or" | "simd_xor" | "simd_not" | "simd_andnot"
                        | "simd_shl" | "simd_shr" => {
                            let r = match op {
                                "simd_and" => unsafe {
                                    (sym.build_and)(builder, vals[0], vals[1], c_name.as_ptr())
                                },
                                "simd_or" => unsafe {
                                    (sym.build_or)(builder, vals[0], vals[1], c_name.as_ptr())
                                },
                                "simd_xor" => unsafe {
                                    (sym.build_xor)(builder, vals[0], vals[1], c_name.as_ptr())
                                },
                                "simd_not" => unsafe {
                                    (sym.build_not)(builder, vals[0], c_name.as_ptr())
                                },
                                "simd_andnot" => {
                                    let na = unsafe {
                                        (sym.build_not)(builder, vals[0], c"san_n".as_ptr())
                                    };
                                    unsafe {
                                        (sym.build_and)(builder, na, vals[1], c_name.as_ptr())
                                    }
                                }
                                "simd_shl" | "simd_shr" => {
                                    // Issue 0067: mask lane shift counts modulo lane bit width
                                    // (`w - 1`) so `shift >= w` never produces LLVM `poison` UB
                                    // or O0-vs-O2 divergence.
                                    let vty = unsafe { (sym.type_of)(vals[0]) };
                                    let elem = unsafe { (sym.get_element_type)(vty) };
                                    let lanes = unsafe { (sym.get_vector_size)(vty) }.max(1);
                                    let w = unsafe { (sym.get_int_type_width)(elem) }.max(1);
                                    let mask_s =
                                        unsafe { (sym.const_int)(elem, (w - 1) as c_ulonglong, 0) };
                                    let mut mask_elems = vec![mask_s; lanes as usize];
                                    let mask_vec = unsafe {
                                        (sym.const_vector)(mask_elems.as_mut_ptr(), lanes)
                                    };
                                    let masked_sh = unsafe {
                                        (sym.build_and)(
                                            builder,
                                            vals[1],
                                            mask_vec,
                                            c"simd_sh_m".as_ptr(),
                                        )
                                    };
                                    if op == "simd_shl" {
                                        unsafe {
                                            (sym.build_shl)(
                                                builder,
                                                vals[0],
                                                masked_sh,
                                                c_name.as_ptr(),
                                            )
                                        }
                                    } else if u0 {
                                        unsafe {
                                            (sym.build_lshr)(
                                                builder,
                                                vals[0],
                                                masked_sh,
                                                c_name.as_ptr(),
                                            )
                                        }
                                    } else {
                                        unsafe {
                                            (sym.build_ashr)(
                                                builder,
                                                vals[0],
                                                masked_sh,
                                                c_name.as_ptr(),
                                            )
                                        }
                                    }
                                }
                                _ => vals[0],
                            };
                            return self.push_val(r);
                        }
                        "simd_rotl" | "simd_rotr" => {
                            let vty = unsafe { (sym.type_of)(vals[0]) };
                            let intr = if op == "simd_rotl" {
                                "llvm.fshl"
                            } else {
                                "llvm.fshr"
                            };
                            let mut ov = [vty];
                            let mut ca = [vals[0], vals[0], vals[1]];
                            let r = call_llvm_intr(intr, &mut ov, &mut ca, false);
                            return self.push_val(r);
                        }
                        "simd_ctpop" | "simd_bswap" => {
                            let vty = unsafe { (sym.type_of)(vals[0]) };
                            if op == "simd_bswap" {
                                // A single byte is already in reverse byte order.
                                // LLVM bswap requires an even number of bytes per lane.
                                let elem = unsafe { (sym.get_element_type)(vty) };
                                if unsafe { (sym.get_int_type_width)(elem) } == 8 {
                                    return self.push_val(vals[0]);
                                }
                            }
                            let intr = if op == "simd_ctpop" {
                                "llvm.ctpop"
                            } else {
                                "llvm.bswap"
                            };
                            let mut ov = [vty];
                            let mut ca = [vals[0]];
                            let r = call_llvm_intr(intr, &mut ov, &mut ca, false);
                            return self.push_val(r);
                        }
                        "simd_ctlz" | "simd_cttz" => {
                            let vty = unsafe { (sym.type_of)(vals[0]) };
                            let intr = if op == "simd_ctlz" {
                                "llvm.ctlz"
                            } else {
                                "llvm.cttz"
                            };
                            let z = unsafe { (sym.const_int)(i1_ty, 0, 0) };
                            let mut ov = [vty];
                            let mut ca = [vals[0], z];
                            let r = call_llvm_intr(intr, &mut ov, &mut ca, false);
                            return self.push_val(r);
                        }
                        "simd_eq" | "simd_ne" | "simd_lt" | "simd_le" | "simd_gt" | "simd_ge" => {
                            let vty = unsafe { (sym.type_of)(vals[0]) };
                            let lanes = unsafe { (sym.get_vector_size)(vty) }.max(1);
                            let elem = unsafe { (sym.get_element_type)(vty) };
                            let is_f = is_float_kind(unsafe { (sym.get_type_kind)(elem) });
                            let cmp = if is_f {
                                let pred = match op {
                                    "simd_eq" => LLVM_REAL_OEQ,
                                    "simd_ne" => LLVM_REAL_UNE,
                                    "simd_lt" => LLVM_REAL_OLT,
                                    "simd_le" => LLVM_REAL_OLE,
                                    "simd_gt" => LLVM_REAL_OGT,
                                    _ => LLVM_REAL_OGE,
                                };
                                unsafe {
                                    (sym.build_fcmp)(
                                        builder,
                                        pred,
                                        vals[0],
                                        vals[1],
                                        c"sc".as_ptr(),
                                    )
                                }
                            } else {
                                let pred = match (op, u0) {
                                    ("simd_eq", _) => LLVM_INT_EQ,
                                    ("simd_ne", _) => LLVM_INT_NE,
                                    ("simd_lt", true) => LLVM_INT_ULT,
                                    ("simd_lt", false) => LLVM_INT_SLT,
                                    ("simd_le", true) => LLVM_INT_ULE,
                                    ("simd_le", false) => LLVM_INT_SLE,
                                    ("simd_gt", true) => LLVM_INT_UGT,
                                    ("simd_gt", false) => LLVM_INT_SGT,
                                    ("simd_ge", true) => LLVM_INT_UGE,
                                    _ => LLVM_INT_SGE,
                                };
                                unsafe {
                                    (sym.build_icmp)(
                                        builder,
                                        pred,
                                        vals[0],
                                        vals[1],
                                        c"sc".as_ptr(),
                                    )
                                }
                            };
                            let in_ty = unsafe { (sym.int_type_in_context)(ctx, lanes) };
                            let m_int = unsafe {
                                (sym.build_bit_cast)(builder, cmp, in_ty, c"sm_i".as_ptr())
                            };
                            let r = if lanes < 64 {
                                unsafe { (sym.build_zext)(builder, m_int, i64_ty, c_name.as_ptr()) }
                            } else {
                                m_int
                            };
                            return self.push_val(r);
                        }
                        "simd_msb_mask" => {
                            let vty = unsafe { (sym.type_of)(vals[0]) };
                            let lanes = unsafe { (sym.get_vector_size)(vty) }.max(1);
                            let zv = unsafe { (sym.const_null)(vty) };
                            let cmp = unsafe {
                                (sym.build_icmp)(
                                    builder,
                                    LLVM_INT_SLT,
                                    vals[0],
                                    zv,
                                    c"smsb".as_ptr(),
                                )
                            };
                            let in_ty = unsafe { (sym.int_type_in_context)(ctx, lanes) };
                            let m_int = unsafe {
                                (sym.build_bit_cast)(builder, cmp, in_ty, c"smsb_i".as_ptr())
                            };
                            let r = if lanes < 64 {
                                unsafe { (sym.build_zext)(builder, m_int, i64_ty, c_name.as_ptr()) }
                            } else {
                                m_int
                            };
                            return self.push_val(r);
                        }
                        "simd_select" => {
                            let vty = unsafe { (sym.type_of)(vals[1]) };
                            let lanes = unsafe { (sym.get_vector_size)(vty) }.max(1);
                            let in_ty = unsafe { (sym.int_type_in_context)(ctx, lanes) };
                            let m_int = if lanes < 64 {
                                unsafe {
                                    (sym.build_trunc)(builder, vals[0], in_ty, c"ssel_t".as_ptr())
                                }
                            } else {
                                vals[0]
                            };
                            let mask_vty = unsafe { (sym.vector_type)(i1_ty, lanes) };
                            let mask_v = unsafe {
                                (sym.build_bit_cast)(builder, m_int, mask_vty, c"ssel_m".as_ptr())
                            };
                            let r = unsafe {
                                (sym.build_select)(
                                    builder,
                                    mask_v,
                                    vals[1],
                                    vals[2],
                                    c_name.as_ptr(),
                                )
                            };
                            return self.push_val(r);
                        }
                        "simd_reduce_add" | "simd_reduce_mul" | "simd_reduce_min"
                        | "simd_reduce_max" | "simd_reduce_and" | "simd_reduce_or"
                        | "simd_reduce_xor" => {
                            let vty = unsafe { (sym.type_of)(vals[0]) };
                            let elem = unsafe { (sym.get_element_type)(vty) };
                            let is_f = is_float_kind(unsafe { (sym.get_type_kind)(elem) });
                            let r = match (op, is_f, u0) {
                                ("simd_reduce_add", true, _) => {
                                    let z = unsafe { (sym.const_real)(elem, -0.0) };
                                    let mut ov = [vty];
                                    let mut ca = [z, vals[0]];
                                    call_llvm_intr(
                                        "llvm.vector.reduce.fadd",
                                        &mut ov,
                                        &mut ca,
                                        false,
                                    )
                                }
                                ("simd_reduce_mul", true, _) => {
                                    let one = unsafe { (sym.const_real)(elem, 1.0) };
                                    let mut ov = [vty];
                                    let mut ca = [one, vals[0]];
                                    call_llvm_intr(
                                        "llvm.vector.reduce.fmul",
                                        &mut ov,
                                        &mut ca,
                                        false,
                                    )
                                }
                                _ => {
                                    let intr = match (op, is_f, u0) {
                                        ("simd_reduce_add", false, _) => "llvm.vector.reduce.add",
                                        ("simd_reduce_mul", false, _) => "llvm.vector.reduce.mul",
                                        ("simd_reduce_min", true, _) => "llvm.vector.reduce.fmin",
                                        ("simd_reduce_max", true, _) => "llvm.vector.reduce.fmax",
                                        ("simd_reduce_min", false, true) => {
                                            "llvm.vector.reduce.umin"
                                        }
                                        ("simd_reduce_max", false, true) => {
                                            "llvm.vector.reduce.umax"
                                        }
                                        ("simd_reduce_min", false, false) => {
                                            "llvm.vector.reduce.smin"
                                        }
                                        ("simd_reduce_max", false, false) => {
                                            "llvm.vector.reduce.smax"
                                        }
                                        ("simd_reduce_and", _, _) => "llvm.vector.reduce.and",
                                        ("simd_reduce_or", _, _) => "llvm.vector.reduce.or",
                                        _ => "llvm.vector.reduce.xor",
                                    };
                                    let mut ov = [vty];
                                    let mut ca = [vals[0]];
                                    call_llvm_intr(intr, &mut ov, &mut ca, false)
                                }
                            };
                            return self.push_val(r);
                        }
                        "simd_reverse" | "simd_interleave_lo" | "simd_interleave_hi" => {
                            let vty = unsafe { (sym.type_of)(vals[0]) };
                            let lanes = unsafe { (sym.get_vector_size)(vty) }.max(1);
                            let mut idxs = Vec::with_capacity(lanes as usize);
                            let (lhs, rhs) = if op == "simd_reverse" {
                                for i in 0..lanes {
                                    idxs.push(unsafe {
                                        (sym.const_int)(i32_ty, (lanes - 1 - i) as u64, 0)
                                    });
                                }
                                (vals[0], unsafe { (sym.get_undef)(vty) })
                            } else if op == "simd_interleave_lo" {
                                for i in 0..lanes {
                                    let src = if i % 2 == 0 { i / 2 } else { lanes + (i / 2) };
                                    idxs.push(unsafe { (sym.const_int)(i32_ty, src as u64, 0) });
                                }
                                (vals[0], vals[1])
                            } else {
                                let half = lanes / 2;
                                for i in 0..lanes {
                                    let src = if i % 2 == 0 {
                                        half + (i / 2)
                                    } else {
                                        lanes + half + (i / 2)
                                    };
                                    idxs.push(unsafe { (sym.const_int)(i32_ty, src as u64, 0) });
                                }
                                (vals[0], vals[1])
                            };
                            let mask = unsafe { (sym.const_vector)(idxs.as_mut_ptr(), lanes) };
                            let r = unsafe {
                                (sym.build_shuffle_vector)(builder, lhs, rhs, mask, c_name.as_ptr())
                            };
                            return self.push_val(r);
                        }
                        "simd_swizzle_dyn" => {
                            let vty = unsafe { (sym.type_of)(vals[0]) };
                            let lanes = unsafe { (sym.get_vector_size)(vty) }.max(1);
                            let elem = unsafe { (sym.get_element_type)(vty) };
                            let is_i8 = unsafe { (sym.get_type_kind)(elem) }
                                == LLVM_INTEGER_TYPE_KIND
                                && unsafe { (sym.get_int_type_width)(elem) } == 8;
                            let idx_vty = unsafe { (sym.type_of)(vals[1]) };
                            let idx_elem = unsafe { (sym.get_element_type)(idx_vty) };
                            let idx_is_i8 = unsafe { (sym.get_type_kind)(idx_elem) }
                                == LLVM_INTEGER_TYPE_KIND
                                && unsafe { (sym.get_int_type_width)(idx_elem) } == 8;

                            if is_i8 && idx_is_i8 && matches!(lanes, 16 | 32 | 64) {
                                let triple_lower = self
                                    .active
                                    .as_ref()
                                    .map_or("", |a| a.effective_triple.as_str())
                                    .to_ascii_lowercase();
                                let attrs_str = self.options.attrs.as_deref().unwrap_or("");
                                let cpu_lower = self
                                    .options
                                    .cpu
                                    .as_deref()
                                    .unwrap_or("")
                                    .to_ascii_lowercase();

                                let is_x86 = triple_lower.starts_with("x86_64")
                                    || triple_lower.starts_with("amd64")
                                    || triple_lower.starts_with("i686")
                                    || triple_lower.starts_with("i386");
                                let is_aarch64 = triple_lower.starts_with("aarch64")
                                    || triple_lower.starts_with("arm64");

                                // Parse comma-separated LLVM feature tokens (`+feat`/`-feat`),
                                // honoring last-writer-wins override semantics.
                                let feat_override = |name: &str| -> Option<bool> {
                                    let mut state = None;
                                    for tok in attrs_str.split(',').map(str::trim) {
                                        if let Some(rest) = tok.strip_prefix('+') {
                                            if rest.eq_ignore_ascii_case(name) {
                                                state = Some(true);
                                            }
                                        } else if let Some(rest) = tok.strip_prefix('-')
                                            && rest.eq_ignore_ascii_case(name)
                                        {
                                            state = Some(false);
                                        }
                                    }
                                    state
                                };

                                let cpu_v4 = matches!(
                                    cpu_lower.as_str(),
                                    "x86-64-v4"
                                        | "skylake-avx512"
                                        | "icelake-client"
                                        | "icelake-server"
                                        | "sapphirerapids"
                                        | "znver4"
                                        | "znver5"
                                );
                                let cpu_v3 = cpu_v4
                                    || matches!(
                                        cpu_lower.as_str(),
                                        "x86-64-v3"
                                            | "haswell"
                                            | "broadwell"
                                            | "skylake"
                                            | "znver1"
                                            | "znver2"
                                            | "znver3"
                                    );
                                let cpu_v2 = cpu_v3 || cpu_lower == "x86-64-v2";

                                let has_avx512bw = is_x86
                                    && feat_override("avx512bw") != Some(false)
                                    && feat_override("avx512f") != Some(false)
                                    && feat_override("avx2") != Some(false)
                                    && feat_override("avx") != Some(false)
                                    && (feat_override("avx512bw") == Some(true) || cpu_v4);
                                let has_avx2 = is_x86
                                    && feat_override("avx2") != Some(false)
                                    && feat_override("avx") != Some(false)
                                    && (has_avx512bw
                                        || feat_override("avx2") == Some(true)
                                        || feat_override("avx512f") == Some(true)
                                        || cpu_v3);
                                let has_ssse3 = is_x86
                                    && feat_override("ssse3") != Some(false)
                                    && (has_avx2
                                        || feat_override("ssse3") == Some(true)
                                        || feat_override("sse4.1") == Some(true)
                                        || feat_override("sse4.2") == Some(true)
                                        || feat_override("avx") == Some(true)
                                        || cpu_v2);
                                let has_neon = is_aarch64 && feat_override("neon") != Some(false);

                                let splat_i8 = |n: u32, val: u8| -> LLVMValueRef {
                                    let c = unsafe { (sym.const_int)(i8_ty, val as u64, 0) };
                                    let mut elems = vec![c; n as usize];
                                    unsafe { (sym.const_vector)(elems.as_mut_ptr(), n) }
                                };
                                let shuffle_v = |lhs: LLVMValueRef,
                                                 rhs: LLVMValueRef,
                                                 mask_indices: &[u32]|
                                 -> LLVMValueRef {
                                    let mut idxs: Vec<LLVMValueRef> = mask_indices
                                        .iter()
                                        .map(|&m| unsafe { (sym.const_int)(i32_ty, m as u64, 0) })
                                        .collect();
                                    let mask = unsafe {
                                        (sym.const_vector)(idxs.as_mut_ptr(), idxs.len() as c_uint)
                                    };
                                    unsafe {
                                        (sym.build_shuffle_vector)(
                                            builder,
                                            lhs,
                                            rhs,
                                            mask,
                                            c"sw_shuf".as_ptr(),
                                        )
                                    }
                                };
                                let has_intr = |intr_name: &str| -> bool {
                                    let c_intr = Self::to_cstring(intr_name);
                                    unsafe {
                                        (sym.lookup_intrinsic_id)(c_intr.as_ptr(), intr_name.len())
                                            != 0
                                    }
                                };
                                let call_pshufb_clamped =
                                    |intr_name: &str,
                                     n: u32,
                                     tbl_v: LLVMValueRef,
                                     idx_v: LLVMValueRef|
                                     -> LLVMValueRef {
                                        // `pshufb` zeros only when bit 7 is set (`>= 128`) and
                                        // wraps `16..127` mod 16; clamp any `idx >= 16` to `0x80`
                                        // so all out-of-range indices produce `0`.
                                        let c16 = splat_i8(n, 16);
                                        let c80 = splat_i8(n, 0x80);
                                        let in_lo = unsafe {
                                            (sym.build_icmp)(
                                                builder,
                                                LLVM_INT_ULT,
                                                idx_v,
                                                c16,
                                                c"sw_in16".as_ptr(),
                                            )
                                        };
                                        let ctrl = unsafe {
                                            (sym.build_select)(
                                                builder,
                                                in_lo,
                                                idx_v,
                                                c80,
                                                c"sw_ctrl".as_ptr(),
                                            )
                                        };
                                        let mut ca = [tbl_v, ctrl];
                                        call_llvm_intr(intr_name, &mut [], &mut ca, false)
                                    };

                                if lanes == 16 {
                                    if has_ssse3 && has_intr("llvm.x86.ssse3.pshuf.b.128") {
                                        let r = call_pshufb_clamped(
                                            "llvm.x86.ssse3.pshuf.b.128",
                                            16,
                                            vals[0],
                                            vals[1],
                                        );
                                        return self.push_val(r);
                                    }
                                    if has_neon && has_intr("llvm.aarch64.neon.tbl1") {
                                        // AArch64 NEON `TBL` natively returns 0 for all `idx >= 16`.
                                        let mut ov = [vty];
                                        let mut ca = [vals[0], vals[1]];
                                        let r = call_llvm_intr(
                                            "llvm.aarch64.neon.tbl1",
                                            &mut ov,
                                            &mut ca,
                                            false,
                                        );
                                        return self.push_val(r);
                                    }
                                } else if lanes == 32 {
                                    if has_avx2 && has_intr("llvm.x86.avx2.pshuf.b") {
                                        // Cross-lane 32B swizzle: broadcast each 16B half across
                                        // both 128-bit AVX2 lanes, run clamped `vpshufb`, and OR.
                                        let undef32 = unsafe { (sym.get_undef)(vty) };
                                        let lo_mask: Vec<u32> = (0..16).chain(0..16).collect();
                                        let hi_mask: Vec<u32> = (16..32).chain(16..32).collect();
                                        let tbl_lo = shuffle_v(vals[0], undef32, &lo_mask);
                                        let tbl_hi = shuffle_v(vals[0], undef32, &hi_mask);
                                        let res_lo = call_pshufb_clamped(
                                            "llvm.x86.avx2.pshuf.b",
                                            32,
                                            tbl_lo,
                                            vals[1],
                                        );
                                        let idx_sub16 = unsafe {
                                            (sym.build_sub)(
                                                builder,
                                                vals[1],
                                                splat_i8(32, 16),
                                                c"sw_s16".as_ptr(),
                                            )
                                        };
                                        let res_hi = call_pshufb_clamped(
                                            "llvm.x86.avx2.pshuf.b",
                                            32,
                                            tbl_hi,
                                            idx_sub16,
                                        );
                                        let r = unsafe {
                                            (sym.build_or)(builder, res_lo, res_hi, c_name.as_ptr())
                                        };
                                        return self.push_val(r);
                                    }
                                    if has_ssse3 && has_intr("llvm.x86.ssse3.pshuf.b.128") {
                                        let undef32 = unsafe { (sym.get_undef)(vty) };
                                        let lo16: Vec<u32> = (0..16).collect();
                                        let hi16: Vec<u32> = (16..32).collect();
                                        let t0 = shuffle_v(vals[0], undef32, &lo16);
                                        let t1 = shuffle_v(vals[0], undef32, &hi16);
                                        let i0 = shuffle_v(vals[1], undef32, &lo16);
                                        let i1 = shuffle_v(vals[1], undef32, &hi16);
                                        let c16 = splat_i8(16, 16);
                                        let mut out_halves = [null_mut(); 2];
                                        for (h, &ik) in [i0, i1].iter().enumerate() {
                                            let p0 = call_pshufb_clamped(
                                                "llvm.x86.ssse3.pshuf.b.128",
                                                16,
                                                t0,
                                                ik,
                                            );
                                            let sub16 = unsafe {
                                                (sym.build_sub)(
                                                    builder,
                                                    ik,
                                                    c16,
                                                    c"sw_s16".as_ptr(),
                                                )
                                            };
                                            let p1 = call_pshufb_clamped(
                                                "llvm.x86.ssse3.pshuf.b.128",
                                                16,
                                                t1,
                                                sub16,
                                            );
                                            out_halves[h] = unsafe {
                                                (sym.build_or)(builder, p0, p1, c"sw_h".as_ptr())
                                            };
                                        }
                                        let concat32: Vec<u32> = (0..32).collect();
                                        let r = shuffle_v(out_halves[0], out_halves[1], &concat32);
                                        return self.push_val(r);
                                    }
                                    if has_neon && has_intr("llvm.aarch64.neon.tbl2") {
                                        let undef32 = unsafe { (sym.get_undef)(vty) };
                                        let lo16: Vec<u32> = (0..16).collect();
                                        let hi16: Vec<u32> = (16..32).collect();
                                        let v16i8_ty = unsafe { (sym.vector_type)(i8_ty, 16) };
                                        let t0 = shuffle_v(vals[0], undef32, &lo16);
                                        let t1 = shuffle_v(vals[0], undef32, &hi16);
                                        let i0 = shuffle_v(vals[1], undef32, &lo16);
                                        let i1 = shuffle_v(vals[1], undef32, &hi16);
                                        let mut ov0 = [v16i8_ty];
                                        let mut ca0 = [t0, t1, i0];
                                        let o0 = call_llvm_intr(
                                            "llvm.aarch64.neon.tbl2",
                                            &mut ov0,
                                            &mut ca0,
                                            false,
                                        );
                                        let mut ov1 = [v16i8_ty];
                                        let mut ca1 = [t0, t1, i1];
                                        let o1 = call_llvm_intr(
                                            "llvm.aarch64.neon.tbl2",
                                            &mut ov1,
                                            &mut ca1,
                                            false,
                                        );
                                        let concat32: Vec<u32> = (0..32).collect();
                                        let r = shuffle_v(o0, o1, &concat32);
                                        return self.push_val(r);
                                    }
                                } else if lanes == 64 {
                                    if has_avx512bw && has_intr("llvm.x86.avx512.pshuf.b.512") {
                                        // Cross-lane 64B swizzle: broadcast each 16B chunk across
                                        // all four 128-bit lanes, run clamped `vpshufb`, and OR.
                                        let undef64 = unsafe { (sym.get_undef)(vty) };
                                        let mut acc = null_mut();
                                        for chunk in 0..4u32 {
                                            let base = chunk * 16;
                                            let mask: Vec<u32> =
                                                (0..4).flat_map(|_| base..(base + 16)).collect();
                                            let tbl_c = shuffle_v(vals[0], undef64, &mask);
                                            let shifted = if chunk == 0 {
                                                vals[1]
                                            } else {
                                                unsafe {
                                                    (sym.build_sub)(
                                                        builder,
                                                        vals[1],
                                                        splat_i8(64, base as u8),
                                                        c"sw_s".as_ptr(),
                                                    )
                                                }
                                            };
                                            let part = call_pshufb_clamped(
                                                "llvm.x86.avx512.pshuf.b.512",
                                                64,
                                                tbl_c,
                                                shifted,
                                            );
                                            acc = if chunk == 0 {
                                                part
                                            } else {
                                                unsafe {
                                                    (sym.build_or)(
                                                        builder,
                                                        acc,
                                                        part,
                                                        c"sw_or".as_ptr(),
                                                    )
                                                }
                                            };
                                        }
                                        return self.push_val(acc);
                                    }
                                    if has_avx2 && has_intr("llvm.x86.avx2.pshuf.b") {
                                        // Cross-lane 64B swizzle lowered to two 32B AVX2 halves.
                                        let undef64 = unsafe { (sym.get_undef)(vty) };
                                        let lo32: Vec<u32> = (0..32).collect();
                                        let hi32: Vec<u32> = (32..64).collect();
                                        let idx_halves = [
                                            shuffle_v(vals[1], undef64, &lo32),
                                            shuffle_v(vals[1], undef64, &hi32),
                                        ];
                                        let mut out_halves = [null_mut(); 2];
                                        for chunk in 0..4u32 {
                                            let base = chunk * 16;
                                            let mask32: Vec<u32> =
                                                (0..2).flat_map(|_| base..(base + 16)).collect();
                                            let tbl_c = shuffle_v(vals[0], undef64, &mask32);
                                            for h in 0..2 {
                                                let shifted = if chunk == 0 {
                                                    idx_halves[h]
                                                } else {
                                                    unsafe {
                                                        (sym.build_sub)(
                                                            builder,
                                                            idx_halves[h],
                                                            splat_i8(32, base as u8),
                                                            c"sw_s".as_ptr(),
                                                        )
                                                    }
                                                };
                                                let part = call_pshufb_clamped(
                                                    "llvm.x86.avx2.pshuf.b",
                                                    32,
                                                    tbl_c,
                                                    shifted,
                                                );
                                                out_halves[h] = if chunk == 0 {
                                                    part
                                                } else {
                                                    unsafe {
                                                        (sym.build_or)(
                                                            builder,
                                                            out_halves[h],
                                                            part,
                                                            c"sw_or".as_ptr(),
                                                        )
                                                    }
                                                };
                                            }
                                        }
                                        let concat64: Vec<u32> = (0..64).collect();
                                        let r = shuffle_v(out_halves[0], out_halves[1], &concat64);
                                        return self.push_val(r);
                                    }
                                    if has_neon && has_intr("llvm.aarch64.neon.tbl4") {
                                        let undef64 = unsafe { (sym.get_undef)(vty) };
                                        let v16i8_ty = unsafe { (sym.vector_type)(i8_ty, 16) };
                                        let mut t = [null_mut(); 4];
                                        let mut idx_q = [null_mut(); 4];
                                        for k in 0..4u32 {
                                            let m: Vec<u32> = (k * 16..((k + 1) * 16)).collect();
                                            t[k as usize] = shuffle_v(vals[0], undef64, &m);
                                            idx_q[k as usize] = shuffle_v(vals[1], undef64, &m);
                                        }
                                        let mut o = [null_mut(); 4];
                                        for k in 0..4 {
                                            let mut ov = [v16i8_ty];
                                            let mut ca = [t[0], t[1], t[2], t[3], idx_q[k]];
                                            o[k] = call_llvm_intr(
                                                "llvm.aarch64.neon.tbl4",
                                                &mut ov,
                                                &mut ca,
                                                false,
                                            );
                                        }
                                        let concat32: Vec<u32> = (0..32).collect();
                                        let concat64: Vec<u32> = (0..64).collect();
                                        let o01 = shuffle_v(o[0], o[1], &concat32);
                                        let o23 = shuffle_v(o[2], o[3], &concat32);
                                        let r = shuffle_v(o01, o23, &concat64);
                                        return self.push_val(r);
                                    }
                                }
                            }
                            let zero_e = unsafe { (sym.const_null)(elem) };
                            let mut acc = unsafe { (sym.get_undef)(vty) };
                            let max_c = unsafe { (sym.const_int)(i32_ty, lanes as u64, 0) };
                            for i in 0..lanes {
                                let ic = unsafe { (sym.const_int)(i32_ty, i as u64, 0) };
                                let raw_idx = unsafe {
                                    (sym.build_extract_element)(
                                        builder,
                                        vals[1],
                                        ic,
                                        c"sw_i".as_ptr(),
                                    )
                                };
                                let idx32 = unsafe {
                                    let iw = (sym.get_int_type_width)((sym.type_of)(raw_idx));
                                    if iw < 32 {
                                        (sym.build_zext)(builder, raw_idx, i32_ty, c"sw_z".as_ptr())
                                    } else if iw > 32 {
                                        (sym.build_trunc)(
                                            builder,
                                            raw_idx,
                                            i32_ty,
                                            c"sw_t".as_ptr(),
                                        )
                                    } else {
                                        raw_idx
                                    }
                                };
                                let in_b = unsafe {
                                    (sym.build_icmp)(
                                        builder,
                                        LLVM_INT_ULT,
                                        idx32,
                                        max_c,
                                        c"sw_b".as_ptr(),
                                    )
                                };
                                let safe_idx = unsafe {
                                    (sym.build_select)(
                                        builder,
                                        in_b,
                                        idx32,
                                        (sym.const_int)(i32_ty, 0, 0),
                                        c"sw_si".as_ptr(),
                                    )
                                };
                                let val_e = unsafe {
                                    (sym.build_extract_element)(
                                        builder,
                                        vals[0],
                                        safe_idx,
                                        c"sw_v".as_ptr(),
                                    )
                                };
                                let chosen = unsafe {
                                    (sym.build_select)(
                                        builder,
                                        in_b,
                                        val_e,
                                        zero_e,
                                        c"sw_c".as_ptr(),
                                    )
                                };
                                acc = unsafe {
                                    (sym.build_insert_element)(
                                        builder,
                                        acc,
                                        chosen,
                                        ic,
                                        c"sw_a".as_ptr(),
                                    )
                                };
                            }
                            return self.push_val(acc);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }

            // Fallback: report clear compile-time error instead of silently linking broken `_FL_intrinsic_*`!
            let _ = ret_raw;
            self.record_error(format!(
                "unsupported runtime intrinsic `{canonical_name}` (op `{op_short}`, family={:#x}, variant={:#x}, op_id={}, {} args)",
                _family.0,
                _variant,
                _op_id,
                vals.len()
            ));
            self.const_undef(ret_ty)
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
                None
            } else {
                Some(Self::to_cstring(name))
            };
            let c_name_ptr = c_name.as_ref().map_or(c"".as_ptr(), |s| s.as_ptr());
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
                    c_name_ptr,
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
                    // Release any single-thread LLVM lock before invoking external `opt`.
                    drop(_lock);
                    validate_artifact_bytes(&bytes, "CGU LLVM bitcode", ArtifactKind::LlvmBitcode)?;
                    if self.options.lto_mode == LtoMode::ThinLto {
                        return self
                            .engine
                            .emit_thinlto_bitcode_with_summary(&bytes, self.options.verify_module);
                    }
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

#[cfg(not(any(unix, windows)))]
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
            Err(
                "direct dynamic LLVM-C IRBuilder is only supported on Unix and Windows hosts"
                    .into(),
            )
        }

        pub fn discover_default() -> Result<&'static Self, String> {
            Err(
                "direct dynamic LLVM-C IRBuilder is only supported on Unix and Windows hosts"
                    .into(),
            )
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

        pub fn resolve_opt_binary(&self) -> Result<&Path, String> {
            Err("direct dlopen LLVM-C IRBuilder is only supported on Unix and Windows hosts".into())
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

        pub fn for_cgu_shared(
            _engine: &'static LlvmBuilderEngine,
            _options: LlvmBuilderOptions,
            _fcu: &Fcu,
            _cgu: &CguDescriptor,
            _all_units: &[IirUnit],
            _shared: Arc<SharedUnitSymbolIndex>,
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

        pub fn emit_assembly_text(&mut self) -> Result<String, String> {
            Err("direct dlopen LLVM-C IRBuilder is only supported on Unix hosts".into())
        }
    }

    impl LlvmBuilderSink for LlvmCapiBuilderSink {
        fn set_available_externally(&mut self, _func: LlvmFnId) {}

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

        fn build_xor(&mut self, _lhs: LlvmValId, _rhs: LlvmValId, _name: &str) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_shl(&mut self, _lhs: LlvmValId, _rhs: LlvmValId, _name: &str) -> LlvmValId {
            LlvmValId(0)
        }

        fn build_lshr(&mut self, _lhs: LlvmValId, _rhs: LlvmValId, _name: &str) -> LlvmValId {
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

        fn build_switch(
            &mut self,
            _val: LlvmValId,
            _default_bb: LlvmBlockId,
            _cases: &[(LlvmValId, LlvmBlockId)],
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

#[cfg(test)]
mod target_feature_tests {
    use super::merge_llvm_target_features;

    #[test]
    fn merges_and_normalizes_global_and_per_function_target_features() {
        assert_eq!(merge_llvm_target_features(None, None), None);
        assert_eq!(
            merge_llvm_target_features(None, Some("+avx2, fma, -sse3")),
            Some("+avx2,+fma,-sse3".to_owned())
        );
        assert_eq!(
            merge_llvm_target_features(Some("+sse2"), Some("+avx2,+fma")),
            Some("+sse2,+avx2,+fma".to_owned())
        );
        assert_eq!(merge_llvm_target_features(Some("  "), Some(" , ")), None);
    }

    #[test]
    fn target_feature_inline_compatibility_respects_baseline_and_superset() {
        let baseline = vec![("sse2".to_owned(), true)];
        assert!(!fcu_iir::has_extra_target_features(&baseline, None));
        assert!(!fcu_iir::has_extra_target_features(
            &baseline,
            Some("+sse2")
        ));
        assert!(fcu_iir::has_extra_target_features(&baseline, Some("+avx2")));
        assert!(fcu_iir::has_extra_target_features(&baseline, Some("-sse2")));

        // Baseline caller cannot inline callee requiring extra +avx2.
        assert!(!fcu_iir::target_features_inline_compatible(
            &baseline,
            None,
            Some("+avx2")
        ));
        // Caller with +avx2,+fma can inline callee requiring +avx2.
        assert!(fcu_iir::target_features_inline_compatible(
            &baseline,
            Some("+avx2,+fma"),
            Some("+avx2")
        ));
        // Baseline caller can inline callee requiring only baseline +sse2.
        assert!(fcu_iir::target_features_inline_compatible(
            &baseline,
            None,
            Some("+sse2")
        ));
        // Caller with baseline +sse2 cannot inline callee that explicitly disables -sse2.
        assert!(!fcu_iir::target_features_inline_compatible(
            &baseline,
            None,
            Some("-sse2")
        ));
        // Caller that disables -sse2 cannot inline a baseline (+sse2) callee.
        assert!(!fcu_iir::target_features_inline_compatible(
            &baseline,
            Some("-sse2"),
            None
        ));
    }
}

#[cfg(test)]
mod thinlto_summary_tests {
    use super::*;
    use std::process::Command;

    fn emit_simple_bitcode(
        engine: &'static LlvmBuilderEngine,
        opt_level: FcuOptLevel,
        lto_mode: LtoMode,
        empty_module: bool,
    ) -> Vec<u8> {
        let triple = engine.default_target_triple().expect("default triple");
        let layout = engine.probe_layout(&triple).expect("target layout");
        let opts = LlvmBuilderOptions::new(layout, opt_level, lto_mode);
        let mut sink = LlvmCapiBuilderSink::new(engine, opts);
        sink.begin_module("thinlto_unit_test", &triple);
        if !empty_module {
            let i32_ty = sink.define_type(LlvmTypeDesc::Int(32));
            let f = sink.define_fn("flurry_thinlto_probe", CallConv::C, &[i32_ty], i32_ty);
            let entry = sink.append_block(f, "entry");
            sink.position_at_end(entry);
            let p0 = sink.fn_param(f, 0);
            let one = sink.const_int(i32_ty, 1, false);
            let sum = sink.build_int_binop(IntegerOp::Add, p0, one, "sum");
            sink.build_ret(sum);
        }
        sink.end_module();
        sink.emit_artifact(CguArtifactKind::Flbc)
            .expect("emit .flbc bitcode artifact")
    }

    fn find_bcanalyzer(engine: &LlvmBuilderEngine) -> Option<PathBuf> {
        if let Ok(opt_path) = engine.resolve_opt_binary()
            && let Some(bin_dir) = opt_path.parent()
        {
            let sibling = bin_dir.join("llvm-bcanalyzer");
            if sibling.is_file() {
                return Some(sibling);
            }
        }
        let path_env = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path_env) {
            let p = dir.join("llvm-bcanalyzer");
            if p.is_file() {
                return Some(p);
            }
        }
        None
    }

    #[test]
    fn thinlto_flbc_emits_globalval_summary_block_and_module_hash_deterministically() {
        let engine =
            LlvmBuilderEngine::discover_default().expect("host libLLVM must load via dlopen");

        // Plain non-LTO bitcode has NO GLOBALVAL_SUMMARY_BLOCK or MODULE_CODE_HASH.
        let plain_bc = emit_simple_bitcode(engine, FcuOptLevel::O2, LtoMode::None, false);
        assert!(plain_bc.starts_with(b"BC\xc0\xde"));
        assert!(
            !bitcode_has_thinlto_summary_and_hash(&plain_bc),
            "plain bitcode without ThinLTO must not claim to carry GLOBALVAL_SUMMARY_BLOCK"
        );

        // ThinLTO -O2 and -O3 `.flbc` MUST carry GLOBALVAL_SUMMARY_BLOCK + HASH and be deterministic.
        for opt_level in [FcuOptLevel::O2, FcuOptLevel::O3] {
            let bc1 = emit_simple_bitcode(engine, opt_level, LtoMode::ThinLto, false);
            let bc2 = emit_simple_bitcode(engine, opt_level, LtoMode::ThinLto, false);
            assert!(bc1.starts_with(b"BC\xc0\xde"));
            assert_eq!(
                bc1, bc2,
                "ThinLTO bitcode emission must be byte-deterministic at {opt_level:?}"
            );
            assert!(
                bitcode_has_thinlto_summary_and_hash(&bc1),
                "ThinLTO bitcode at {opt_level:?} must contain GLOBALVAL_SUMMARY_BLOCK and HASH"
            );

            // Cross-check against real `llvm-bcanalyzer -dump` when available on host.
            if let Some(bcanalyzer) = find_bcanalyzer(engine) {
                let mut child = Command::new(&bcanalyzer)
                    .arg("-dump")
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .expect("spawn llvm-bcanalyzer");
                use std::io::Write;
                child
                    .stdin
                    .as_mut()
                    .unwrap()
                    .write_all(&bc1)
                    .expect("write bitcode to llvm-bcanalyzer");
                let out = child.wait_with_output().expect("wait for llvm-bcanalyzer");
                assert!(
                    out.status.success(),
                    "llvm-bcanalyzer failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                let dump = String::from_utf8_lossy(&out.stdout);
                assert!(
                    dump.contains("<GLOBALVAL_SUMMARY_BLOCK "),
                    "llvm-bcanalyzer dump must contain GLOBALVAL_SUMMARY_BLOCK"
                );
                assert!(
                    dump.contains("<HASH op0="),
                    "llvm-bcanalyzer dump must contain MODULE_CODE_HASH"
                );
            }
        }

        // Empty module under ThinLTO also emits GLOBALVAL_SUMMARY_BLOCK + HASH cleanly.
        let empty_bc = emit_simple_bitcode(engine, FcuOptLevel::O2, LtoMode::ThinLto, true);
        assert!(
            bitcode_has_thinlto_summary_and_hash(&empty_bc),
            "empty ThinLTO module must still carry GLOBALVAL_SUMMARY_BLOCK and HASH"
        );
    }

    #[test]
    fn bitstream_summary_validator_handles_invalid_inputs_without_panicking() {
        assert!(!bitcode_has_thinlto_summary_and_hash(b""));
        assert!(!bitcode_has_thinlto_summary_and_hash(b"ELF\x7f"));
        assert!(!bitcode_has_thinlto_summary_and_hash(b"BC\xc0\xde"));
        assert!(!bitcode_has_thinlto_summary_and_hash(
            b"BC\xc0\xde\xff\xff\xff\xff\xff"
        ));
        assert!(!bitcode_has_thinlto_summary_and_hash(&[
            0xDE, 0xC0, 0x17, 0x0B, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0,
            0, 0, 0
        ]));
    }
}

//! `NSBC`-style fixed 32-bit register bytecode [`ComptimeBc`] and concurrent per-`DeclId`
//! [`BytecodeCache`] (`03-body-ir-and-comptime.md` §三.4).
//!
//! Instruction word layout (32-bit fixed width, ZERO `WIDE_OP` / ZERO `EVAL_EXPR_NODE`!):
//! ```text
//!  31       24 23  22 21                                                     0
//! +-----------+------+--------------------------------------------------------+
//! |  op (8b)  |mode2 |                    payload (22 bits)                   |
//! +-----------+------+--------------------------------------------------------+
//! ```
//! - **Format R (`op = 0x00..=0x3F`)**: `[dst:5 (21:17) | src1:5 (16:12) | src2:5 (11:7) | sub:7 (6:0)]`
//! - **Format A (`op = 0x40..=0x7F`)**: `[dst:5 (21:17) | base:5 (16:12) | imm12:12 (11:0)]` + `mode(2b)`
//! - **Format J (`op = 0x80..=0x87`)**: `[cond:5 (21:17) | offset17:17 (16:0, signed)]` (`JMP_FAR`: 22-bit signed)
//! - **Format C (`op = 0x88..=0xBF`)**: `[dst:5 (21:17) | arg:5 (16:12) | imm12:12 (11:0)]` + `mode(2b)`
//! - **Format E (`op = 0xC0..=0xFF`)**: `[dst:5 (21:17) | aux:5 (16:12) | imm12:12 (11:0)]` + `mode(2b)`
//!
//! Registers: 32 GP registers (`r0..r31`, 64-bit [`ComptimeVal`]) + unbounded `local_slots` (`u16`).
//! Pre-encoded 64-bit `consts: Box<[ComptimeVal]>` allows Tier-2 `x86_64` JIT to load constants
//! directly via `[consts_ptr + idx * 8]` with zero runtime conversion.

use std::sync::atomic::{AtomicU32, AtomicU64};
use std::sync::{Arc, OnceLock};

use body_ir::{BodyIr, ExprId, ExprView, FieldOwner, FloatOp, IntegerOp, LocalIdx, PlaceField};
use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use semantic_pool::{BigIntData, DeclId, SemanticPool, TermId, TermKey, ThreadId};

use crate::error::{VmError, VmResult};
use crate::jit::CompiledNativeFn;
use crate::val_ops::{FloatDomain, IntDomain};
use crate::value::ComptimeVal;

/// 2-bit addressing mode packed in bits `[23:22]` of every 32-bit instruction word.
pub mod bc_mode {
    pub const IMM: u8 = 0b00;

    pub const CONST: u8 = 0b01;

    pub const SLOT: u8 = 0b10;

    pub const WIDE_DESC: u8 = 0b11;
}

/// Fixed 32-bit `ComptimeBc` opcodes (`03-body-ir-and-comptime.md` §三.4.2).
///
/// High 2 bits `op[7:6]` uniquely determine the instruction format family:
/// - `0x00..=0x3F`: Format R
/// - `0x40..=0x7F`: Format A
/// - `0x80..=0x87`: Format J
/// - `0x88..=0xBF`: Format C
/// - `0xC0..=0xFF`: Format E
pub mod bc_op {
    // ── Format R (0x00..=0x3F): [dst:5 | src1:5 | src2:5 | sub:7] ───────────
    pub const INT_ADD: u8 = 0x00;

    pub const INT_SUB: u8 = 0x01;

    pub const INT_MUL: u8 = 0x02;

    pub const INT_DIV: u8 = 0x03;

    pub const INT_REM: u8 = 0x04;

    pub const INT_NEG: u8 = 0x05;

    pub const INT_WRAPPING_ADD: u8 = 0x06;

    pub const INT_WRAPPING_SUB: u8 = 0x07;

    pub const INT_WRAPPING_MUL: u8 = 0x08;

    pub const INT_WRAPPING_DIV: u8 = 0x09;

    pub const FLOAT_ADD: u8 = 0x10;

    pub const FLOAT_SUB: u8 = 0x11;

    pub const FLOAT_MUL: u8 = 0x12;

    pub const FLOAT_DIV: u8 = 0x13;

    pub const FLOAT_REM: u8 = 0x14;

    pub const FLOAT_NEG: u8 = 0x15;

    pub const CMP_EQ: u8 = 0x18;

    pub const CMP_NE: u8 = 0x19;

    pub const CMP_LT: u8 = 0x1A;

    pub const CMP_LE: u8 = 0x1B;

    pub const CMP_GT: u8 = 0x1C;

    pub const CMP_GE: u8 = 0x1D;

    pub const TEMPLATE_EQ: u8 = 0x1E;

    pub const BIT_EQ: u8 = 0x1F;

    pub const TYPE_EQUAL: u8 = 0x20;

    pub const NOT: u8 = 0x21;

    pub const MOV: u8 = 0x22;

    pub const SWAP: u8 = 0x23;

    pub const BIT_INDEX: u8 = 0x24;

    pub const BIT_CONCAT: u8 = 0x25;

    pub const LIST_INDEX: u8 = 0x26;

    pub const BIT_AND: u8 = 0x28;

    pub const BIT_OR: u8 = 0x29;

    // ── Format A (0x40..=0x7F): [dst:5 | base:5 | imm12:12] + mode(2b) ──────
    pub const LOAD: u8 = 0x40;

    pub const LOAD_UNIT: u8 = 0x41;

    pub const LOAD_TRUE: u8 = 0x42;

    pub const LOAD_FALSE: u8 = 0x43;

    pub const LOAD_NULL: u8 = 0x44;

    pub const LOAD_SLOT: u8 = 0x45;

    pub const STORE_SLOT: u8 = 0x46;

    pub const ASSIGN_SLOT: u8 = 0x47;

    pub const ASSIGN_PLACE: u8 = 0x48;

    pub const UNARY_CONV: u8 = 0x4E;

    pub const LOAD_FIELD: u8 = 0x50;

    pub const LOAD_NAMED_FIELD: u8 = 0x51;

    pub const LIST_CONCAT: u8 = 0x52;

    pub const BIT_SLICE: u8 = 0x55;

    pub const BIT_WINDOW: u8 = 0x56;

    pub const BIT_ASSIGN: u8 = 0x57;

    pub const BIT_UPDATE: u8 = 0x58;

    pub const MATCH_TEST_PAT: u8 = 0x5A;

    pub const NEW_TUPLE: u8 = 0x60;

    pub const NEW_LIST: u8 = 0x61;

    pub const NEW_RECORD: u8 = 0x62;

    pub const NEW_ANON_RECORD: u8 = 0x63;

    pub const NEW_OBJECT: u8 = 0x64;

    pub const NEW_VARIANT: u8 = 0x65;

    pub const NEW_CLOSURE: u8 = 0x66;

    pub const OPT_PRESENT: u8 = 0x68;

    pub const OPT_ABSENT: u8 = 0x69;

    pub const ERR_CONVERT: u8 = 0x6A;

    pub const TYPE_CTOR: u8 = 0x6C;

    pub const NORMAL_FORM_CTOR: u8 = 0x6D;

    pub const REFLECT: u8 = 0x70;

    pub const BUILD_NOMINAL: u8 = 0x71;

    pub const PUBLISH_LOCAL_DEF: u8 = 0x72;

    pub const PENDING_NUM: u8 = 0x73;

    pub const CONSTRUCT_AGG: u8 = 0x74;

    pub const FIELD_VALUE: u8 = 0x75;

    pub const PREDICATE: u8 = 0x76;

    pub const MEM_SPEC: u8 = 0x77;

    // ── Format J (0x80..=0x87): [cond:5 | offset17:17] (JMP_FAR: 22b signed) ─
    pub const JMP: u8 = 0x80;

    pub const JMP_IF: u8 = 0x81;

    pub const JMP_IF_NOT: u8 = 0x82;

    pub const JMP_IF_NULL: u8 = 0x83;

    pub const JMP_IF_NOT_NULL: u8 = 0x84;

    pub const JMP_FAR: u8 = 0x85;

    pub const JMP_BACK: u8 = 0x86;

    // ── Format C (0x88..=0xBF): Calls & Returns ─────────────────────────────
    pub const CALL_DIRECT: u8 = 0x88;

    pub const CALL_FULL: u8 = 0x89;

    pub const CALL_INTRINSIC: u8 = 0x8C;

    pub const DYN_OP: u8 = 0x8D;

    pub const RETURN: u8 = 0x90;

    pub const RETURN_UNIT: u8 = 0x91;

    // ── Format E (0xC0..=0xFF): Effects, HostObserve, Safepoint, CMTT, Traps ─
    pub const EFFECT_OP: u8 = 0xC0;

    pub const HOST_OBSERVE: u8 = 0xC8;

    pub const SAFEPOINT: u8 = 0xC9;

    pub const MATCH_FAIL: u8 = 0xCB;

    pub const REJECT_PTR: u8 = 0xCC;

    pub const COMPILE_ERROR: u8 = 0xCD;

    pub const EMIT_DIAGNOSTIC: u8 = 0xCE;

    pub const QUOTE_CODE: u8 = 0xD0;

    pub const SPLICE_CODE: u8 = 0xD1;

    pub const NOP: u8 = 0xDE;

    pub const UNREACHABLE: u8 = 0xDF;
}

/// Sub-opcodes for `bc_op::REFLECT` (encoded in `wide_descs[desc_idx]`).
pub mod reflect_sub {
    pub const REFLECT_UNARY: u32 = 1;

    pub const IMPLICIT_QUERY: u32 = 2;

    pub const ENUM_STRUCTURE: u32 = 3;

    pub const TYPE_KIND: u32 = 4;

    pub const TYPE_QUALIFIED: u32 = 5;

    pub const TYPE_LAYOUT: u32 = 6;

    pub const OBJECT_EDIT: u32 = 7;

    pub const OBJECT_QUERY: u32 = 8;

    pub const TEXT_QUERY: u32 = 9;

    pub const TYPE_HAS_FIELD: u32 = 10;

    pub const TYPE_FIELD_TYPE: u32 = 11;

    pub const STRUCT_FIELD_TYPE: u32 = 12;

    pub const VARIANT_FIELD_TYPE: u32 = 13;

    pub const BUILD_METADATA: u32 = 14;
}

/// Sub-opcodes for `bc_op::TYPE_CTOR` (encoded in `wide_descs[desc_idx]`).
pub mod type_ctor_sub {
    pub const TYPE_UNARY: u32 = 1;

    pub const TRAIT_OBJECT_TYPE: u32 = 2;

    pub const CLOSURE_TYPE: u32 = 3;

    pub const FUNCTION_TYPE: u32 = 4;

    pub const FUNCTION_RESULT_TYPE: u32 = 5;

    pub const NOMINAL_TYPE: u32 = 6;

    pub const WITH_TYPE_INPUTS: u32 = 7;

    pub const CHECK_TYPE_ALIAS: u32 = 8;
}

/// Sub-opcodes for `bc_op::NORMAL_FORM_CTOR`.
pub mod nf_ctor_sub {
    pub const NORMAL_FORM_TYPE: u32 = 1;

    pub const APPLY_NORMAL_FORM: u32 = 2;

    pub const FUNCTION_INSTANCE: u32 = 3;

    pub const TRAIT_METHOD: u32 = 4;

    pub const ASSOCIATED_VALUE: u32 = 5;

    pub const COMPTIME_FN_INSTANCE: u32 = 6;

    pub const PLANNED_FN_INSTANCE: u32 = 7;
}

/// Sub-opcodes for `bc_op::CONSTRUCT_AGG`.
pub mod construct_agg_sub {
    pub const CONSTRUCT_STRUCT: u32 = 1;

    pub const CONSTRUCT_ENUM: u32 = 2;

    pub const COMPTIME_FIELD_ENTRY: u32 = 3;
}

/// Sub-opcodes for `bc_op::EFFECT_OP`.
pub mod effect_sub {
    pub const RESUME: u32 = 1;

    pub const COMPUTATION: u32 = 2;

    pub const RUN: u32 = 3;

    pub const REQUEST: u32 = 4;

    pub const HANDLE: u32 = 5;
}

// ============================================================================
// 32-bit Instruction Encoding / Decoding Helpers
// ============================================================================

#[inline(always)]
pub const fn pack_r(op: u8, dst: u8, src1: u8, src2: u8, sub: u8) -> u32 {
    debug_assert!(dst < 32 && src1 < 32 && src2 < 32 && sub < 128);
    ((op as u32) << 24)
        | (((dst & 0x1F) as u32) << 17)
        | (((src1 & 0x1F) as u32) << 12)
        | (((src2 & 0x1F) as u32) << 7)
        | ((sub & 0x7F) as u32)
}

#[inline(always)]
pub const fn pack_a(op: u8, mode: u8, dst: u8, base: u8, imm12: u16) -> u32 {
    debug_assert!(mode < 4 && dst < 32 && base < 32 && imm12 < 4096);
    ((op as u32) << 24)
        | (((mode & 0x3) as u32) << 22)
        | (((dst & 0x1F) as u32) << 17)
        | (((base & 0x1F) as u32) << 12)
        | ((imm12 & 0x0FFF) as u32)
}

#[inline(always)]
pub const fn pack_j(op: u8, cond: u8, offset17: i32) -> u32 {
    debug_assert!(cond < 32 && offset17 >= -65536 && offset17 <= 65535);
    ((op as u32) << 24) | (((cond & 0x1F) as u32) << 17) | ((offset17 as u32) & 0x1_FFFF)
}

#[inline(always)]
pub const fn pack_j_far(offset22: i32) -> u32 {
    debug_assert!(offset22 >= -(1 << 21) && offset22 < (1 << 21));
    ((bc_op::JMP_FAR as u32) << 24) | ((offset22 as u32) & 0x3F_FFFF)
}

#[inline(always)]
pub const fn decode_op(word: u32) -> u8 {
    (word >> 24) as u8
}

#[inline(always)]
pub const fn decode_mode(word: u32) -> u8 {
    ((word >> 22) & 0x3) as u8
}

#[inline(always)]
pub const fn decode_dst(word: u32) -> u8 {
    ((word >> 17) & 0x1F) as u8
}

#[inline(always)]
pub const fn decode_src1(word: u32) -> u8 {
    ((word >> 12) & 0x1F) as u8
}

#[inline(always)]
pub const fn decode_src2(word: u32) -> u8 {
    ((word >> 7) & 0x1F) as u8
}

#[inline(always)]
pub const fn decode_sub(word: u32) -> u8 {
    (word & 0x7F) as u8
}

#[inline(always)]
pub const fn decode_imm12(word: u32) -> u16 {
    (word & 0x0FFF) as u16
}

#[inline(always)]
pub const fn sext_imm12(imm12: u16) -> i32 {
    ((imm12 as i32) << 20) >> 20
}

#[inline(always)]
pub const fn decode_offset17(word: u32) -> i32 {
    let raw = word & 0x1_FFFF;
    if (raw & 0x1_0000) != 0 {
        (raw | 0xFFFE_0000) as i32
    } else {
        raw as i32
    }
}

#[inline(always)]
pub const fn decode_offset22(word: u32) -> i32 {
    let raw = word & 0x3F_FFFF;
    if (raw & 0x20_0000) != 0 {
        (raw | 0xFFC0_0000) as i32
    } else {
        raw as i32
    }
}

/// Pre-identified natural loop metadata for Tier-2 Loop-OSR planning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoopHeaderMeta {
    pub label: LocalIdx,
    pub header_pc: u32,
    pub exit_pc: u32,
    pub backedge_pc: u32,
}

/// Immutable Tier-1 fixed-32-bit register bytecode compiled from a single [`BodyIr`]
/// (`03-body-ir-and-comptime.md` §三.4.3).
///
/// Compiled at most once per `DeclId` and shared across all worker threads via `Arc<ComptimeBc>`.
#[derive(Debug)]
pub struct ComptimeBc {
    /// Fixed 32-bit instruction stream (`[op:8 | mode:2 | payload:22]`).
    pub code: Box<[u32]>,
    /// Pre-encoded 64-bit [`ComptimeVal`] constant pool (directly readable by Tier-2 JIT).
    pub consts: Box<[ComptimeVal]>,
    /// Variable-length operand descriptor pool (`u32` words).
    pub wide_descs: Box<[u32]>,
    /// Pre-identified natural loop headers for Tier-2 Loop-OSR.
    pub loop_headers: Box<[LoopHeaderMeta]>,
    /// Total `local_slots` needed per frame (`body.locals.len() + temp_spill_slots`).
    pub slot_count: u16,
    /// Number of declared `BodyIr` locals (`0..body_local_count` correspond to `LocalIdx`).
    pub body_local_count: u16,
    pub param_count: u16,
    pub max_reg: u8,
    /// Cold PC -> `ExprId` source map (touched only on diagnostics / reflection / traps).
    pub source_map: Box<[ExprId]>,
    /// Original `BodyIr` retained ONLY for cold metadata (`patterns`, `locals`, `quote_fragments`,
    /// `match_plans`, `spans`) — NEVER interpreted via `EVAL_EXPR_NODE`!
    pub source_body: Arc<BodyIr>,
    /// Cross-thread hotness counter (`+16` on entry, `+1` per taken loop back-edge).
    pub hotness: AtomicU64,
    /// Cross-thread Tier-2 deoptimization counter (capped at `MAX_DEOPTS = 8`).
    pub deopt_count: AtomicU32,
    /// Lock-free published Stage 2A Baseline native code (`OnceLock<Option<...>>`).
    pub native: OnceLock<Option<Arc<CompiledNativeFn>>>,
    /// Lock-free published Stage 2B Natural-Loop OSR native code (`OnceLock<Option<...>>`).
    pub native_osr: OnceLock<Option<Arc<CompiledNativeFn>>>,
}

/// Backwards-compatible alias for [`ComptimeBc`].
pub type ComptimeBytecode = ComptimeBc;

impl ComptimeBc {
    /// Approximate heap bytes of compiled instructions & pools (excluding shared `source_body`).
    pub fn approx_bytes(&self) -> usize {
        self.code.len() * 4
            + self.consts.len() * 8
            + self.wide_descs.len() * 4
            + self.source_map.len() * 4
            + self.loop_headers.len() * std::mem::size_of::<LoopHeaderMeta>()
    }

    /// Resolve a `wide_descs` index from an instruction's `(mode, imm12)`.
    /// When `mode == WIDE_DESC`, returns `imm12 as usize` directly; when `mode == CONST`
    /// (functions with >= 4096 `wide_descs` words), loads the full offset from `consts[imm12]`.
    #[inline(always)]
    pub fn desc_index(&self, word: u32) -> usize {
        let imm12 = decode_imm12(word) as usize;
        if decode_mode(word) == bc_mode::CONST {
            self.consts[imm12].as_u64_small().unwrap_or(0) as usize
        } else {
            imm12
        }
    }
}

/// Thread-safe per-`DeclId` Tier-1 bytecode cache (`Send + Sync`, validated against the immutable body snapshot).
pub struct BytecodeCache {
    entries: RwLock<FxHashMap<DeclId, Arc<ComptimeBc>>>,
}

impl Default for BytecodeCache {
    fn default() -> Self {
        Self::new()
    }
}

impl BytecodeCache {
    pub fn new() -> Self {
        Self {
            entries: RwLock::new(FxHashMap::default()),
        }
    }

    pub fn get(&self, decl: DeclId) -> Option<Arc<ComptimeBc>> {
        self.entries.read().get(&decl).cloned()
    }

    pub fn get_or_compile(
        &self,
        decl: DeclId,
        body: &Arc<BodyIr>,
        pool: &SemanticPool,
        tid: ThreadId,
    ) -> VmResult<Arc<ComptimeBc>> {
        if let Some(existing) = self.entries.read().get(&decl)
            && Arc::ptr_eq(body, &existing.source_body)
        {
            return Ok(Arc::clone(existing));
        }
        let compiled = Arc::new(compile_body_ir(Arc::clone(body), pool, tid)?);
        let mut guard = self.entries.write();
        // Another worker may have published a different generation of the
        // same declaration while we compiled. Always return our generation.
        if let Some(existing) = guard.get(&decl)
            && Arc::ptr_eq(body, &existing.source_body)
        {
            return Ok(Arc::clone(existing));
        }
        guard.insert(decl, Arc::clone(&compiled));
        Ok(compiled)
    }

    pub fn len(&self) -> usize {
        self.entries.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.read().is_empty()
    }
}

/// Compile a single [`BodyIr`] into complete fixed-32-bit [`ComptimeBc`] in O(N) time
/// with **ZERO `EVAL_EXPR_NODE` fallback**!
pub fn compile_body_ir(
    body: Arc<BodyIr>,
    pool: &SemanticPool,
    tid: ThreadId,
) -> VmResult<ComptimeBc> {
    let body_local_count = u16::try_from(body.locals.len())
        .map_err(|_| VmError::InvalidOperation("BodyIr local count exceeds u16::MAX".into()))?;
    let mut c = BcCompiler::new(&body, pool, tid, body_local_count);

    let root_reg = if body.root.is_none() {
        c.emit_a(bc_op::LOAD_UNIT, bc_mode::IMM, 0, 0, 0, ExprId::NONE);
        0
    } else {
        c.compile_expr(body.root, 0)?
    };
    c.emit_a(bc_op::RETURN, bc_mode::IMM, root_reg, 0, 0, body.root);

    Ok(ComptimeBc {
        code: c.code.into_boxed_slice(),
        consts: c.consts.into_boxed_slice(),
        wide_descs: c.wide_descs.into_boxed_slice(),
        loop_headers: c.loop_headers.into_boxed_slice(),
        slot_count: c.next_slot,
        body_local_count,
        param_count: body.header.param_count,
        max_reg: c.max_reg.min(31) + 1,
        source_map: c.source_map.into_boxed_slice(),
        source_body: body,
        hotness: AtomicU64::new(0),
        deopt_count: AtomicU32::new(0),
        native: OnceLock::new(),
        native_osr: OnceLock::new(),
    })
}

/// Maximum live temporary GP register before spilling to a temp `local_slot` (`r0..=r27`).
/// Registers `r28..=r31` are reserved for compiler spill reloads and scratch values.
const MAX_TEMP_REG: u8 = 27;

const SCRATCH_REG_A: u8 = 28;

const SCRATCH_REG_B: u8 = 29;

const SCRATCH_REG_C: u8 = 30;

struct LoopPatchCtx {
    label: LocalIdx,
    header_pc: usize,
    break_pcs: Vec<usize>,
}

struct BcCompiler<'a> {
    body: &'a BodyIr,
    pool: &'a SemanticPool,
    tid: ThreadId,
    code: Vec<u32>,
    consts: Vec<ComptimeVal>,
    const_dedup: FxHashMap<u64, u32>,
    wide_descs: Vec<u32>,
    /// Reserved indirection slots in `wide_descs[0..]` are NOT preallocated; instead we allocate
    /// small indirect headers lazily ONLY if a function has >= 4096 `wide_descs` words.
    source_map: Vec<ExprId>,
    next_slot: u16,
    max_reg: u8,
    loops: Vec<LoopPatchCtx>,
    loop_headers: Vec<LoopHeaderMeta>,
}

impl<'a> BcCompiler<'a> {
    fn new(body: &'a BodyIr, pool: &'a SemanticPool, tid: ThreadId, body_local_count: u16) -> Self {
        Self {
            body,
            pool,
            tid,
            code: Vec::with_capacity(body.node_count() * 2),
            consts: Vec::new(),
            const_dedup: FxHashMap::default(),
            wide_descs: Vec::new(),
            source_map: Vec::with_capacity(body.node_count() * 2),
            next_slot: body_local_count,
            max_reg: 0,
            loops: Vec::new(),
            loop_headers: Vec::new(),
        }
    }

    #[inline]
    fn touch_reg(&mut self, r: u8) {
        if r > self.max_reg {
            self.max_reg = r;
        }
    }

    fn alloc_temp_slot(&mut self) -> VmResult<u16> {
        let s = self.next_slot;
        self.next_slot = self.next_slot.checked_add(1).ok_or_else(|| {
            VmError::InvalidOperation("ComptimeBc slot limit (65535) exceeded".into())
        })?;
        Ok(s)
    }

    fn alloc_temp_slots(&mut self, count: usize) -> VmResult<u16> {
        let start = self.next_slot;
        let add = u16::try_from(count).map_err(|_| {
            VmError::InvalidOperation("ComptimeBc slot limit (65535) exceeded".into())
        })?;
        self.next_slot = self.next_slot.checked_add(add).ok_or_else(|| {
            VmError::InvalidOperation("ComptimeBc slot limit (65535) exceeded".into())
        })?;
        Ok(start)
    }

    fn intern_const_val(&mut self, val: ComptimeVal) -> u32 {
        if let Some(&idx) = self.const_dedup.get(&val.raw()) {
            return idx;
        }
        let idx = self.consts.len() as u32;
        self.consts.push(val);
        self.const_dedup.insert(val.raw(), idx);
        idx
    }

    fn push_desc(&mut self, words: &[u32]) -> VmResult<(u8, u16)> {
        let start = self.wide_descs.len();
        self.wide_descs.extend_from_slice(words);
        if start < 4096 {
            Ok((bc_mode::WIDE_DESC, start as u16))
        } else {
            // Very large function (>4096 wide_desc words): store an indirection entry if needed.
            // We reserve low indices? Even simpler: emit an error only if > 4096 descriptors
            // cannot be indexed; wait — let's support arbitrary size by putting the offset in `consts`!
            // If `mode == CONST`, `consts[imm12]` holds the 32-bit desc offset as `IMM_U64_SMALL`!
            let cidx = self.intern_const_val(ComptimeVal::from_u64_small_unchecked(start as u64));
            if cidx >= 4096 {
                return Err(VmError::InvalidOperation(
                    "ComptimeBc descriptor/const pool exceeded 4096 indirection limit".into(),
                ));
            }
            Ok((bc_mode::CONST, cidx as u16))
        }
    }

    #[inline]
    fn emit_r(&mut self, op: u8, dst: u8, src1: u8, src2: u8, sub: u8, expr: ExprId) {
        self.touch_reg(dst);
        self.touch_reg(src1);
        self.touch_reg(src2);
        self.code.push(pack_r(op, dst, src1, src2, sub));
        self.source_map.push(expr);
    }

    #[inline]
    fn emit_a(&mut self, op: u8, mode: u8, dst: u8, base: u8, imm12: u16, expr: ExprId) {
        self.touch_reg(dst);
        self.touch_reg(base);
        self.code.push(pack_a(op, mode, dst, base, imm12));
        self.source_map.push(expr);
    }

    fn emit_load_const(&mut self, dst: u8, val: ComptimeVal, expr: ExprId) -> VmResult<()> {
        if val == ComptimeVal::UNIT {
            self.emit_a(bc_op::LOAD_UNIT, bc_mode::IMM, dst, 0, 0, expr);
            return Ok(());
        }
        if val == ComptimeVal::TRUE {
            self.emit_a(bc_op::LOAD_TRUE, bc_mode::IMM, dst, 0, 0, expr);
            return Ok(());
        }
        if val == ComptimeVal::FALSE {
            self.emit_a(bc_op::LOAD_FALSE, bc_mode::IMM, dst, 0, 0, expr);
            return Ok(());
        }
        if val == ComptimeVal::NULL {
            self.emit_a(bc_op::LOAD_NULL, bc_mode::IMM, dst, 0, 0, expr);
            return Ok(());
        }
        let cidx = self.intern_const_val(val);
        if cidx < 4096 {
            self.emit_a(bc_op::LOAD, bc_mode::CONST, dst, 0, cidx as u16, expr);
        } else {
            let (mode, imm) = self.push_desc(&[cidx])?;
            self.emit_a(bc_op::LOAD, mode, dst, 0, imm, expr);
        }
        Ok(())
    }

    fn emit_load_slot(&mut self, dst: u8, slot: u16, expr: ExprId) -> VmResult<()> {
        if slot < 4096 {
            self.emit_a(bc_op::LOAD_SLOT, bc_mode::SLOT, dst, 0, slot, expr);
        } else {
            let (mode, imm) = self.push_desc(&[u32::from(slot)])?;
            self.emit_a(bc_op::LOAD_SLOT, mode, dst, 0, imm, expr);
        }
        Ok(())
    }

    fn emit_store_slot(&mut self, op: u8, src: u8, slot: u16, expr: ExprId) -> VmResult<()> {
        if slot < 4096 {
            self.emit_a(op, bc_mode::SLOT, src, 0, slot, expr);
        } else {
            let (mode, imm) = self.push_desc(&[u32::from(slot)])?;
            self.emit_a(op, mode, src, 0, imm, expr);
        }
        Ok(())
    }

    fn emit_jump_placeholder(&mut self, op: u8, cond: u8, expr: ExprId) -> usize {
        self.touch_reg(cond);
        let pc = self.code.len();
        self.code.push(pack_j(op, cond, 0));
        self.source_map.push(expr);
        pc
    }

    fn patch_jump(&mut self, jump_pc: usize, target_pc: usize) -> VmResult<()> {
        let word = self.code[jump_pc];
        let op = decode_op(word);
        let cond = decode_dst(word);
        let rel = (target_pc as isize) - (jump_pc as isize);
        if op == bc_op::JMP && !(-65536..=65535).contains(&rel) {
            let rel_i32 = i32::try_from(rel).map_err(|_| {
                VmError::InvalidOperation("ComptimeBc jump offset exceeds 22-bit range".into())
            })?;
            self.code[jump_pc] = pack_j_far(rel_i32);
            return Ok(());
        }
        if !(-65536..=65535).contains(&rel) {
            return Err(VmError::InvalidOperation(
                "ComptimeBc conditional jump offset exceeds 17-bit range".into(),
            ));
        }
        self.code[jump_pc] = pack_j(op, cond, rel as i32);
        Ok(())
    }

    fn emit_jump_back(&mut self, target_pc: usize, expr: ExprId) -> VmResult<usize> {
        let pc = self.code.len();
        let rel = (target_pc as isize) - (pc as isize);
        if !(-65536..=65535).contains(&rel) {
            return Err(VmError::InvalidOperation(
                "ComptimeBc loop back-edge offset exceeds 17-bit range".into(),
            ));
        }
        self.code.push(pack_j(bc_op::JMP_BACK, 0, rel as i32));
        self.source_map.push(expr);
        Ok(pc)
    }

    /// Compile two operands cleanly into GP registers `(lreg, rreg)` without clobbering `lhs`
    /// even when `next_reg` is near `MAX_TEMP_REG` (automatic spill to a temp `local_slot`).
    fn compile_pair(
        &mut self,
        lhs: ExprId,
        rhs: ExprId,
        next_reg: u8,
        expr: ExprId,
    ) -> VmResult<(u8, u8)> {
        if next_reg + 1 <= MAX_TEMP_REG {
            let lr = self.compile_expr(lhs, next_reg)?;
            let rr = self.compile_expr(rhs, next_reg + 1)?;
            Ok((lr, rr))
        } else {
            let spill = self.alloc_temp_slot()?;
            let lr = self.compile_expr(lhs, next_reg.min(MAX_TEMP_REG))?;
            self.emit_store_slot(bc_op::STORE_SLOT, lr, spill, expr)?;
            let rr = self.compile_expr(rhs, next_reg.min(MAX_TEMP_REG))?;
            if rr != SCRATCH_REG_B {
                self.emit_r(bc_op::MOV, SCRATCH_REG_B, rr, 0, 0, expr);
            }
            self.emit_load_slot(SCRATCH_REG_A, spill, expr)?;
            Ok((SCRATCH_REG_A, SCRATCH_REG_B))
        }
    }

    /// Compile a slice of expressions into a contiguous range of temp `local_slots[base..base+len]`.
    fn compile_exprs_to_slots(
        &mut self,
        exprs: impl IntoIterator<Item = ExprId>,
        next_reg: u8,
        span_expr: ExprId,
    ) -> VmResult<(u16, u16)> {
        let items: Vec<ExprId> = exprs.into_iter().collect();
        if items.is_empty() {
            return Ok((0, 0));
        }
        let base = self.alloc_temp_slots(items.len())?;
        let eval_reg = next_reg.min(MAX_TEMP_REG);
        for (i, e) in items.iter().copied().enumerate() {
            let r = self.compile_expr(e, eval_reg)?;
            self.emit_store_slot(bc_op::STORE_SLOT, r, base + (i as u16), span_expr)?;
        }
        Ok((base, items.len() as u16))
    }

    /// Compile `expr` placing its result in `dst_reg` (always `<= MAX_TEMP_REG`) and return `dst_reg`.
    fn compile_expr(&mut self, expr: ExprId, target_reg: u8) -> VmResult<u8> {
        let dst = target_reg.min(MAX_TEMP_REG);
        let raw_op = self.body.op(expr);
        if raw_op.is_runtime_pointer_op() {
            self.emit_a(
                bc_op::REJECT_PTR,
                bc_mode::IMM,
                dst,
                0,
                u16::from(raw_op.0),
                expr,
            );
            return Ok(dst);
        }

        let ty = self.body.ty(expr).core;
        match self.body.expr_view(expr) {
            // ── A. Literals, locals, functions, frozen/staged values ─────────
            ExprView::Unit => {
                self.emit_a(bc_op::LOAD_UNIT, bc_mode::IMM, dst, 0, 0, expr);
            }
            ExprView::LitBool(b) => {
                let op = if b {
                    bc_op::LOAD_TRUE
                } else {
                    bc_op::LOAD_FALSE
                };
                self.emit_a(op, bc_mode::IMM, dst, 0, 0, expr);
            }
            ExprView::LitChar(ch) => {
                self.emit_load_const(dst, ComptimeVal::from_char(ch), expr)?;
            }
            ExprView::LitF16(bits) => {
                self.emit_load_const(dst, ComptimeVal::from_f16_bits(bits), expr)?;
            }
            ExprView::LitBf16(bits) => {
                self.emit_load_const(dst, ComptimeVal::from_bf16_bits(bits), expr)?;
            }
            ExprView::LitF32(bits) => {
                self.emit_load_const(dst, ComptimeVal::from_f32_bits(bits), expr)?;
            }
            ExprView::LitF64(bits) => {
                let val = if let Some(inline) = ComptimeVal::from_f64_bits_inline(bits) {
                    inline
                } else {
                    ComptimeVal::term(self.pool.intern_term(self.tid, &TermKey::ValFloat64(bits)))
                };
                self.emit_load_const(dst, val, expr)?;
            }
            ExprView::LitI64(v) => {
                let val = encode_lit_i64_for_ty(self.pool, self.tid, v, ty)?;
                self.emit_load_const(dst, val, expr)?;
            }
            ExprView::LitU64(v) => {
                let val = encode_lit_u64_for_ty(self.pool, self.tid, v, ty)?;
                self.emit_load_const(dst, val, expr)?;
            }
            ExprView::LitStr(s) => {
                let t = self.pool.intern_term(self.tid, &TermKey::ValString(s));
                self.emit_load_const(dst, ComptimeVal::term(t), expr)?;
            }
            ExprView::LitSym(s) => {
                let t = self.pool.intern_term(self.tid, &TermKey::ValSymbol(s));
                self.emit_load_const(dst, ComptimeVal::term(t), expr)?;
            }
            ExprView::LitTerm(t) => {
                self.emit_load_const(dst, ComptimeVal::term(t), expr)?;
            }
            ExprView::LitPendingNum {
                is_float,
                negative,
                spelling,
            } => {
                let flags = (u32::from(is_float) << 1) | u32::from(negative);
                let (mode, imm) = self.push_desc(&[flags, spelling.0, ty.0])?;
                self.emit_a(bc_op::PENDING_NUM, mode, dst, 0, imm, expr);
            }
            ExprView::Local(local) => {
                let slot = u16::try_from(local.0).map_err(|_| {
                    VmError::InvalidOperation("local index exceeds u16::MAX".into())
                })?;
                self.emit_load_slot(dst, slot, expr)?;
            }
            ExprView::Function(decl) => {
                let t = self
                    .pool
                    .intern_term(self.tid, &TermKey::ValFunction { decl, args: &[] });
                self.emit_load_const(dst, ComptimeVal::term(t), expr)?;
            }
            ExprView::TypeValue(tr) | ExprView::ComptimeValue(tr) | ExprView::StagedValue(tr) => {
                self.emit_load_const(dst, ComptimeVal::term(tr.core), expr)?;
            }

            // ── B. Optional, error results & algebraic effects ──────────────
            ExprView::OptionalPresent(inner) => {
                let src = self.compile_expr(inner, dst)?;
                let (mode, imm) = self.push_desc(&[ty.0])?;
                self.emit_a(bc_op::OPT_PRESENT, mode, dst, src, imm, expr);
            }
            ExprView::OptionalAbsent => {
                let (mode, imm) = self.push_desc(&[ty.0])?;
                self.emit_a(bc_op::OPT_ABSENT, mode, dst, 0, imm, expr);
            }
            ExprView::ErrorConvert { conversion, value } => {
                let src = self.compile_expr(value, dst)?;
                let (mode, imm) = self.push_desc(&[u32::from(conversion as u8), ty.0])?;
                self.emit_a(bc_op::ERR_CONVERT, mode, dst, src, imm, expr);
            }
            ExprView::EffectResume(val) => {
                let src = self.compile_expr(val, dst)?;
                let (mode, imm) = self.push_desc(&[effect_sub::RESUME])?;
                self.emit_a(bc_op::EFFECT_OP, mode, dst, src, imm, expr);
            }
            ExprView::EffectComputation { body, .. } => {
                let r = self.compile_expr(body, dst)?;
                if r != dst {
                    self.emit_r(bc_op::MOV, dst, r, 0, 0, expr);
                }
            }
            ExprView::EffectRun { computation, .. } => {
                let r = self.compile_expr(computation, dst)?;
                if r != dst {
                    self.emit_r(bc_op::MOV, dst, r, 0, 0, expr);
                }
            }
            ExprView::EffectRequest {
                operation,
                arguments,
                ..
            } => {
                let (arg_base, arg_len) =
                    self.compile_exprs_to_slots(arguments.iter(), dst, expr)?;
                let (mode, imm) = self.push_desc(&[
                    effect_sub::REQUEST,
                    operation.declaration.0,
                    u32::from(arg_base),
                    u32::from(arg_len),
                ])?;
                self.emit_a(bc_op::EFFECT_OP, mode, dst, 0, imm, expr);
            }
            ExprView::EffectHandle { .. } => {
                // EffectHandle installs enclosing handlers around `computation` via `EFFECT_OP::HANDLE`.
                let (mode, imm) = self.push_desc(&[effect_sub::HANDLE, expr.0])?;
                self.emit_a(bc_op::EFFECT_OP, mode, dst, 0, imm, expr);
            }

            // ── C. Bindings, assignment, control flow, match & calls ────────
            ExprView::Block { statements, result } | ExprView::CallPrep { statements, result } => {
                for stmt in statements.iter() {
                    let _ = self.compile_expr(stmt, dst)?;
                }
                if result.is_none() {
                    self.emit_a(bc_op::LOAD_UNIT, bc_mode::IMM, dst, 0, 0, expr);
                } else {
                    let r = self.compile_expr(result, dst)?;
                    if r != dst {
                        self.emit_r(bc_op::MOV, dst, r, 0, 0, expr);
                    }
                }
            }
            ExprView::Let { binding, value } => {
                let src = self.compile_expr(value, dst)?;
                let slot = u16::try_from(binding.0).map_err(|_| {
                    VmError::InvalidOperation("local index exceeds u16::MAX".into())
                })?;
                self.emit_store_slot(bc_op::STORE_SLOT, src, slot, expr)?;
                self.emit_a(bc_op::LOAD_UNIT, bc_mode::IMM, dst, 0, 0, expr);
            }
            ExprView::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
            } => {
                let scrut_slot = self.alloc_temp_slot()?;
                let vr = self.compile_expr(value, dst)?;
                self.emit_store_slot(bc_op::STORE_SLOT, vr, scrut_slot, expr)?;

                let (mode, imm) = self.push_desc(&[pattern.0, u32::from(scrut_slot)])?;
                self.emit_a(bc_op::MATCH_TEST_PAT, mode, dst, 0, imm, expr);
                let j_fail_pat = self.emit_jump_placeholder(bc_op::JMP_IF_NOT, dst, expr);

                let j_fail_guard = if guard.is_some() {
                    let gr = self.compile_expr(guard, dst)?;
                    Some(self.emit_jump_placeholder(bc_op::JMP_IF_NOT, gr, expr))
                } else {
                    None
                };

                self.emit_a(bc_op::LOAD_UNIT, bc_mode::IMM, dst, 0, 0, expr);
                let j_end = self.emit_jump_placeholder(bc_op::JMP, 0, expr);

                let fail_pc = self.code.len();
                self.patch_jump(j_fail_pat, fail_pc)?;
                if let Some(jg) = j_fail_guard {
                    self.patch_jump(jg, fail_pc)?;
                }
                if otherwise.is_some() {
                    let owr = self.compile_expr(otherwise, dst)?;
                    if owr != dst {
                        self.emit_r(bc_op::MOV, dst, owr, 0, 0, otherwise);
                    }
                } else {
                    self.emit_a(bc_op::MATCH_FAIL, bc_mode::IMM, 0, 0, 0, expr);
                }
                let end_pc = self.code.len();
                self.patch_jump(j_end, end_pc)?;
            }
            ExprView::AssignLocal { root, value } => {
                let src = self.compile_expr(value, dst)?;
                let slot = u16::try_from(root.0).map_err(|_| {
                    VmError::InvalidOperation("local index exceeds u16::MAX".into())
                })?;
                self.emit_store_slot(bc_op::ASSIGN_SLOT, src, slot, expr)?;
                self.emit_a(bc_op::LOAD_UNIT, bc_mode::IMM, dst, 0, 0, expr);
            }
            ExprView::AssignPlace { place, value } => {
                let src = self.compile_expr(value, dst)?;
                let fields: Vec<_> = place.fields().collect();
                let mut desc = Vec::with_capacity(2 + fields.len() * 2);
                desc.push(place.root.0);
                desc.push(fields.len() as u32);
                for pf in fields {
                    push_place_field_desc(&mut desc, pf);
                }
                let (mode, imm) = self.push_desc(&desc)?;
                self.emit_a(bc_op::ASSIGN_PLACE, mode, dst, src, imm, expr);
                self.emit_a(bc_op::LOAD_UNIT, bc_mode::IMM, dst, 0, 0, expr);
            }
            ExprView::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let cond_reg = self.compile_expr(condition, dst)?;
                let j_else = self.emit_jump_placeholder(bc_op::JMP_IF_NOT, cond_reg, expr);
                let then_reg = self.compile_expr(then_branch, dst)?;
                if then_reg != dst {
                    self.emit_r(bc_op::MOV, dst, then_reg, 0, 0, then_branch);
                }
                let j_end = self.emit_jump_placeholder(bc_op::JMP, 0, expr);
                let else_pc = self.code.len();
                self.patch_jump(j_else, else_pc)?;
                if else_branch.is_none() {
                    self.emit_a(bc_op::LOAD_UNIT, bc_mode::IMM, dst, 0, 0, expr);
                } else {
                    let else_reg = self.compile_expr(else_branch, dst)?;
                    if else_reg != dst {
                        self.emit_r(bc_op::MOV, dst, else_reg, 0, 0, else_branch);
                    }
                }
                let end_pc = self.code.len();
                self.patch_jump(j_end, end_pc)?;
            }
            ExprView::Match {
                value, arms_raw, ..
            } => {
                let scrut_slot = self.alloc_temp_slot()?;
                let res_slot = self.alloc_temp_slot()?;
                let vr = self.compile_expr(value, dst)?;
                self.emit_store_slot(bc_op::STORE_SLOT, vr, scrut_slot, expr)?;

                let mut end_jumps = Vec::new();
                for arm_chunk in arms_raw.chunks_exact(3) {
                    let pat_id = arm_chunk[0];
                    let guard_expr = ExprId(arm_chunk[1]);
                    let body_expr = ExprId(arm_chunk[2]);

                    let (mode, imm) = self.push_desc(&[pat_id, u32::from(scrut_slot)])?;
                    self.emit_a(bc_op::MATCH_TEST_PAT, mode, dst, 0, imm, expr);
                    let j_next_pat = self.emit_jump_placeholder(bc_op::JMP_IF_NOT, dst, expr);

                    let j_next_guard = if guard_expr.is_some() {
                        let gr = self.compile_expr(guard_expr, dst)?;
                        Some(self.emit_jump_placeholder(bc_op::JMP_IF_NOT, gr, guard_expr))
                    } else {
                        None
                    };

                    let br = self.compile_expr(body_expr, dst)?;
                    self.emit_store_slot(bc_op::STORE_SLOT, br, res_slot, body_expr)?;
                    end_jumps.push(self.emit_jump_placeholder(bc_op::JMP, 0, body_expr));

                    let next_pc = self.code.len();
                    self.patch_jump(j_next_pat, next_pc)?;
                    if let Some(jg) = j_next_guard {
                        self.patch_jump(jg, next_pc)?;
                    }
                }

                self.emit_a(bc_op::MATCH_FAIL, bc_mode::IMM, 0, 0, 0, expr);
                let end_pc = self.code.len();
                for j in end_jumps {
                    self.patch_jump(j, end_pc)?;
                }
                self.emit_load_slot(dst, res_slot, expr)?;
            }
            ExprView::Loop { identity, body } => {
                let header_pc = self.code.len();
                self.loops.push(LoopPatchCtx {
                    label: identity,
                    header_pc,
                    break_pcs: Vec::new(),
                });
                let _ = self.compile_expr(body, dst)?;
                let backedge_pc = self.emit_jump_back(header_pc, expr)?;
                let exit_pc = self.code.len();
                let ctx = self.loops.pop().expect("balanced loop stack");
                for bpc in ctx.break_pcs {
                    self.patch_jump(bpc, exit_pc)?;
                }
                self.loop_headers.push(LoopHeaderMeta {
                    label: ctx.label,
                    header_pc: ctx.header_pc as u32,
                    exit_pc: exit_pc as u32,
                    backedge_pc: backedge_pc as u32,
                });
                self.emit_a(bc_op::LOAD_UNIT, bc_mode::IMM, dst, 0, 0, expr);
            }
            ExprView::Break(label) => {
                let jpc = self.emit_jump_placeholder(bc_op::JMP, 0, expr);
                let target_loop = self
                    .loops
                    .iter_mut()
                    .rev()
                    .find(|l| label.is_none() || l.label == label)
                    .ok_or(VmError::InvalidControlFlow("break outside matching loop"))?;
                target_loop.break_pcs.push(jpc);
                self.emit_a(bc_op::LOAD_UNIT, bc_mode::IMM, dst, 0, 0, expr);
            }
            ExprView::Continue(label) => {
                let header_pc = self
                    .loops
                    .iter()
                    .rev()
                    .find(|l| label.is_none() || l.label == label)
                    .map(|l| l.header_pc)
                    .ok_or(VmError::InvalidControlFlow(
                        "continue outside matching loop",
                    ))?;
                let _ = self.emit_jump_back(header_pc, expr)?;
                self.emit_a(bc_op::LOAD_UNIT, bc_mode::IMM, dst, 0, 0, expr);
            }
            ExprView::Return(opt_val) => {
                if opt_val.is_none() {
                    self.emit_a(bc_op::RETURN_UNIT, bc_mode::IMM, 0, 0, 0, expr);
                } else {
                    let v = self.compile_expr(opt_val, dst)?;
                    self.emit_a(bc_op::RETURN, bc_mode::IMM, v, 0, 0, expr);
                }
            }
            ExprView::Discard(inner) => {
                let _ = self.compile_expr(inner, dst)?;
                self.emit_a(bc_op::LOAD_UNIT, bc_mode::IMM, dst, 0, 0, expr);
            }
            ExprView::UnsafeScope(inner) => {
                let r = self.compile_expr(inner, dst)?;
                if r != dst {
                    self.emit_r(bc_op::MOV, dst, r, 0, 0, expr);
                }
            }
            ExprView::CallSimple { callee, arguments } => {
                let callee_slot = self.alloc_temp_slot()?;
                let cr = self.compile_expr(callee, dst)?;
                self.emit_store_slot(bc_op::STORE_SLOT, cr, callee_slot, callee)?;
                let (arg_base, arg_len) =
                    self.compile_exprs_to_slots(arguments.iter(), dst, expr)?;
                let (mode, imm) = self.push_desc(&[
                    u32::from(callee_slot),
                    u32::from(arg_base),
                    u32::from(arg_len),
                ])?;
                self.emit_a(bc_op::CALL_DIRECT, mode, dst, 0, imm, expr);
            }
            ExprView::Call {
                callee,
                arguments,
                env_arguments,
                ..
            } => {
                let callee_slot = self.alloc_temp_slot()?;
                let cr = self.compile_expr(callee, dst)?;
                self.emit_store_slot(bc_op::STORE_SLOT, cr, callee_slot, callee)?;

                // Evaluate non-reference arguments in strict source order into temp slots;
                // `ComptimeReference*` arguments are resolved via their source `ExprId` at call time.
                let args: Vec<_> = arguments.iter().collect();
                let arg_slots_base = self.alloc_temp_slots(args.len())?;
                let mut desc = Vec::with_capacity(4 + args.len() * 3 + env_arguments.len());
                desc.push(u32::from(callee_slot));
                desc.push(u32::from(arg_slots_base));
                desc.push(args.len() as u32);
                desc.push(expr.0);
                for (i, arg) in args.iter().enumerate() {
                    let passing_u32 = arg.passing as u32;
                    let is_ref = matches!(
                        arg.passing,
                        body_ir::ArgumentPassing::ComptimeReference
                            | body_ir::ArgumentPassing::ComptimeReferenceNoRebind
                    );
                    if !is_ref {
                        let r = self.compile_expr(arg.value, dst)?;
                        self.emit_store_slot(
                            bc_op::STORE_SLOT,
                            r,
                            arg_slots_base + (i as u16),
                            arg.value,
                        )?;
                    }
                    desc.push(passing_u32 | ((arg.parameter as u32) << 8));
                    desc.push(arg.value.0);
                }
                let (env_base, env_len) =
                    self.compile_exprs_to_slots(env_arguments.iter(), dst, expr)?;
                desc.push(u32::from(env_base));
                desc.push(u32::from(env_len));
                let (mode, imm) = self.push_desc(&desc)?;
                self.emit_a(bc_op::CALL_FULL, mode, dst, 0, imm, expr);
            }
            ExprView::Intrinsic {
                family,
                variant,
                binding,
                inputs,
                ..
            } => {
                let is_target_tag =
                    binding.is_some_and(|b| b.sig_kind == body_ir::IntrinsicSigKind::TargetTag);
                let op_id = if family == DeclId(0x4249_4C54)
                    || family == DeclId(0x494E_5452)
                    || is_target_tag
                {
                    variant
                } else {
                    binding.map_or(variant, |b| b.operation_id)
                };
                let is_host_obs = family != DeclId(0x4249_4C54)
                    && family != DeclId(0x494E_5452)
                    && family != DeclId(0xFFFF_FFFE)
                    && !is_target_tag
                    && crate::vm::comptime_intrinsic::is_host_observe(op_id);
                if is_host_obs {
                    let (arg_base, arg_len) =
                        self.compile_exprs_to_slots(inputs.iter(), dst, expr)?;
                    let (mode, imm) =
                        self.push_desc(&[op_id, u32::from(arg_base), u32::from(arg_len)])?;
                    self.emit_a(bc_op::HOST_OBSERVE, mode, dst, 0, imm, expr);
                } else {
                    // For list_push/pop/len/set intrinsics, input 0 may be a place/ref expr,
                    // so evaluate non-place inputs or pass input ExprIds alongside evaluated slots.
                    let in_exprs: Vec<ExprId> = inputs.iter().collect();
                    let is_slot_mut_op = family != DeclId(0x4249_4C54)
                        && family != DeclId(0x494E_5452)
                        && family != DeclId(0xFFFF_FFFE)
                        && !is_target_tag
                        && matches!(
                            op_id,
                            crate::vm::comptime_intrinsic::LIST_PUSH
                                | crate::vm::comptime_intrinsic::LIST_POP
                                | crate::vm::comptime_intrinsic::LIST_LEN
                                | crate::vm::comptime_intrinsic::LIST_SET
                        );
                    let slots_base = self.alloc_temp_slots(in_exprs.len())?;
                    for (i, &ie) in in_exprs.iter().enumerate() {
                        if is_slot_mut_op && i == 0 {
                            continue;
                        }
                        let r = self.compile_expr(ie, dst)?;
                        self.emit_store_slot(bc_op::STORE_SLOT, r, slots_base + (i as u16), ie)?;
                    }
                    let (mode, imm) = self.push_desc(&[
                        expr.0,
                        u32::from(slots_base),
                        in_exprs.len() as u32,
                        u32::from(is_slot_mut_op),
                    ])?;
                    self.emit_a(bc_op::CALL_INTRINSIC, mode, dst, 0, imm, expr);
                }
            }
            ExprView::DynCast { value, .. } => {
                let src = self.compile_expr(value, dst)?;
                let (mode, imm) = self.push_desc(&[0, expr.0])?;
                self.emit_a(bc_op::DYN_OP, mode, dst, src, imm, expr);
            }
            ExprView::DynCall {
                receiver,
                arguments,
                ..
            } => {
                let recv_slot = self.alloc_temp_slot()?;
                let rr = self.compile_expr(receiver, dst)?;
                self.emit_store_slot(bc_op::STORE_SLOT, rr, recv_slot, receiver)?;
                let (arg_base, arg_len) =
                    self.compile_exprs_to_slots(arguments.iter().map(|a| a.value), dst, expr)?;
                let (mode, imm) = self.push_desc(&[
                    1,
                    expr.0,
                    u32::from(recv_slot),
                    u32::from(arg_base),
                    u32::from(arg_len),
                ])?;
                self.emit_a(bc_op::DYN_OP, mode, dst, 0, imm, expr);
            }

            // ── D. Aggregates, field projection, closures & callable instances ─
            ExprView::Tuple(items) => {
                let (base, len) = self.compile_exprs_to_slots(items.iter(), dst, expr)?;
                let (mode, imm) = self.push_desc(&[u32::from(base), u32::from(len)])?;
                self.emit_a(bc_op::NEW_TUPLE, mode, dst, 0, imm, expr);
            }
            ExprView::Array(items) | ExprView::TypeList(items) => {
                let (base, len) = self.compile_exprs_to_slots(items.iter(), dst, expr)?;
                let (mode, imm) = self.push_desc(&[ty.0, u32::from(base), u32::from(len)])?;
                self.emit_a(bc_op::NEW_LIST, mode, dst, 0, imm, expr);
            }
            ExprView::Record { fields, .. } => {
                let (base, len) = self.compile_exprs_to_slots(fields.iter(), dst, expr)?;
                let (mode, imm) = self.push_desc(&[ty.0, u32::from(base), u32::from(len)])?;
                self.emit_a(bc_op::NEW_RECORD, mode, dst, 0, imm, expr);
            }
            ExprView::AnonRecord(fields) => {
                let (base, len) = self.compile_exprs_to_slots(fields.iter(), dst, expr)?;
                let (mode, imm) = self.push_desc(&[ty.0, u32::from(base), u32::from(len)])?;
                self.emit_a(bc_op::NEW_ANON_RECORD, mode, dst, 0, imm, expr);
            }
            ExprView::Object(entries) => {
                let items: Vec<_> = entries.iter().collect();
                let (base, len) =
                    self.compile_exprs_to_slots(items.iter().map(|e| e.value), dst, expr)?;
                let mut desc = Vec::with_capacity(2 + items.len() * 2);
                desc.push(u32::from(base));
                desc.push(u32::from(len));
                for e in &items {
                    desc.push(e.name.0);
                    desc.push(self.body.ty(e.value).core.0);
                }
                let (mode, imm) = self.push_desc(&desc)?;
                self.emit_a(bc_op::NEW_OBJECT, mode, dst, 0, imm, expr);
            }
            ExprView::VariantUnit { index, .. } => {
                let (mode, imm) = self.push_desc(&[ty.0, index, 0, 0])?;
                self.emit_a(bc_op::NEW_VARIANT, mode, dst, 0, imm, expr);
            }
            ExprView::Variant { index, fields, .. } => {
                let (base, len) = self.compile_exprs_to_slots(fields.iter(), dst, expr)?;
                let (mode, imm) =
                    self.push_desc(&[ty.0, index, u32::from(base), u32::from(len)])?;
                self.emit_a(bc_op::NEW_VARIANT, mode, dst, 0, imm, expr);
            }
            ExprView::Field {
                value,
                declaration,
                index,
            } => {
                let src = self.compile_expr(value, dst)?;
                let (mode, imm) = self.push_desc(&[index, declaration.0])?;
                self.emit_a(bc_op::LOAD_FIELD, mode, dst, src, imm, expr);
            }
            ExprView::AnonField { value, index, .. } => {
                let src = self.compile_expr(value, dst)?;
                let (mode, imm) = self.push_desc(&[index, semantic_pool::OptDeclId::NONE.0])?;
                self.emit_a(bc_op::LOAD_FIELD, mode, dst, src, imm, expr);
            }
            ExprView::NamedField { value, name } => {
                let src = self.compile_expr(value, dst)?;
                let (mode, imm) = self.push_desc(&[name.0])?;
                self.emit_a(bc_op::LOAD_NAMED_FIELD, mode, dst, src, imm, expr);
            }
            ExprView::Closure { captures, .. } => {
                let cap_list: Vec<_> = captures.iter().collect();
                let base = self.alloc_temp_slots(cap_list.len())?;
                for (i, cap) in cap_list.iter().enumerate() {
                    if cap.initializer.is_some() {
                        let r = self.compile_expr(cap.initializer, dst)?;
                        self.emit_store_slot(
                            bc_op::STORE_SLOT,
                            r,
                            base + (i as u16),
                            cap.initializer,
                        )?;
                    } else {
                        let slot = u16::try_from(cap.binding.0).map_err(|_| {
                            VmError::InvalidOperation("capture local exceeds u16::MAX".into())
                        })?;
                        self.emit_load_slot(dst, slot, expr)?;
                        self.emit_store_slot(bc_op::STORE_SLOT, dst, base + (i as u16), expr)?;
                    }
                }
                let (mode, imm) =
                    self.push_desc(&[expr.0, u32::from(base), cap_list.len() as u32])?;
                self.emit_a(bc_op::NEW_CLOSURE, mode, dst, 0, imm, expr);
            }
            ExprView::FunctionInstance { .. } => {
                let (mode, imm) = self.push_desc(&[nf_ctor_sub::FUNCTION_INSTANCE, expr.0])?;
                self.emit_a(bc_op::NORMAL_FORM_CTOR, mode, dst, 0, imm, expr);
            }
            ExprView::TraitMethod { .. } => {
                let (mode, imm) = self.push_desc(&[nf_ctor_sub::TRAIT_METHOD, expr.0])?;
                self.emit_a(bc_op::NORMAL_FORM_CTOR, mode, dst, 0, imm, expr);
            }
            ExprView::AssociatedValue { .. } => {
                let (mode, imm) = self.push_desc(&[nf_ctor_sub::ASSOCIATED_VALUE, expr.0])?;
                self.emit_a(bc_op::NORMAL_FORM_CTOR, mode, dst, 0, imm, expr);
            }
            ExprView::ComptimeFnInstance { .. } => {
                let (mode, imm) = self.push_desc(&[nf_ctor_sub::COMPTIME_FN_INSTANCE, expr.0])?;
                self.emit_a(bc_op::NORMAL_FORM_CTOR, mode, dst, 0, imm, expr);
            }
            ExprView::PlannedFnInstance { .. } => {
                let (mode, imm) = self.push_desc(&[nf_ctor_sub::PLANNED_FN_INSTANCE, expr.0])?;
                self.emit_a(bc_op::NORMAL_FORM_CTOR, mode, dst, 0, imm, expr);
            }
            ExprView::BuildMetadata { selector, .. } => {
                let sel = self.compile_expr(selector, dst)?;
                let (mode, imm) = self.push_desc(&[reflect_sub::BUILD_METADATA, expr.0])?;
                self.emit_a(bc_op::REFLECT, mode, dst, sel, imm, expr);
            }

            // ── E. Scalar arithmetic, comparisons, logic & bit vectors ───────
            ExprView::IntNeg(inner) => {
                let src = self.compile_expr(inner, dst)?;
                let dom = IntDomain::from_type_term(self.pool, ty).bytecode_sub();
                self.emit_r(bc_op::INT_NEG, dst, src, 0, dom, expr);
            }
            ExprView::IntBinary { op, left, right } => {
                let (lr, rr) = self.compile_pair(left, right, dst, expr)?;
                let dom = IntDomain::from_type_term(self.pool, ty).bytecode_sub();
                let bc = match op {
                    IntegerOp::Add => bc_op::INT_ADD,
                    IntegerOp::Subtract => bc_op::INT_SUB,
                    IntegerOp::Multiply => bc_op::INT_MUL,
                    IntegerOp::DivideTrunc => bc_op::INT_DIV,
                    IntegerOp::RemainderTrunc => bc_op::INT_REM,
                    IntegerOp::WrappingAdd => bc_op::INT_WRAPPING_ADD,
                    IntegerOp::WrappingSubtract => bc_op::INT_WRAPPING_SUB,
                    IntegerOp::WrappingMultiply => bc_op::INT_WRAPPING_MUL,
                    IntegerOp::WrappingDivideTrunc => bc_op::INT_WRAPPING_DIV,
                    IntegerOp::Equal => bc_op::CMP_EQ,
                    IntegerOp::NotEqual => bc_op::CMP_NE,
                    IntegerOp::Less => bc_op::CMP_LT,
                    IntegerOp::LessEqual => bc_op::CMP_LE,
                    IntegerOp::Greater => bc_op::CMP_GT,
                    IntegerOp::GreaterEqual => bc_op::CMP_GE,
                };
                self.emit_r(bc, dst, lr, rr, dom, expr);
            }
            ExprView::FloatNeg(inner) => {
                let src = self.compile_expr(inner, dst)?;
                let dom = FloatDomain::from_type_term(self.pool, ty) as u8;
                self.emit_r(bc_op::FLOAT_NEG, dst, src, 0, dom, expr);
            }
            ExprView::FloatBinary { op, left, right } => {
                let (lr, rr) = self.compile_pair(left, right, dst, expr)?;
                let dom = FloatDomain::from_type_term(self.pool, ty) as u8;
                let bc = match op {
                    FloatOp::Add => bc_op::FLOAT_ADD,
                    FloatOp::Subtract => bc_op::FLOAT_SUB,
                    FloatOp::Multiply => bc_op::FLOAT_MUL,
                    FloatOp::Divide => bc_op::FLOAT_DIV,
                    FloatOp::Remainder => bc_op::FLOAT_REM,
                };
                self.emit_r(bc, dst, lr, rr, dom, expr);
            }
            ExprView::ScalarEq(l, r) => {
                let (lr, rr) = self.compile_pair(l, r, dst, expr)?;
                self.emit_r(bc_op::CMP_EQ, dst, lr, rr, 1, expr);
            }
            ExprView::TemplateEq(l, r) => {
                let (lr, rr) = self.compile_pair(l, r, dst, expr)?;
                self.emit_r(bc_op::TEMPLATE_EQ, dst, lr, rr, 0, expr);
            }
            ExprView::ScalarLe(l, r) => {
                let (lr, rr) = self.compile_pair(l, r, dst, expr)?;
                self.emit_r(bc_op::CMP_LE, dst, lr, rr, 1, expr);
            }
            ExprView::ScalarLt(l, r) => {
                let (lr, rr) = self.compile_pair(l, r, dst, expr)?;
                self.emit_r(bc_op::CMP_LT, dst, lr, rr, 1, expr);
            }
            ExprView::ScalarGt(l, r) => {
                let (lr, rr) = self.compile_pair(l, r, dst, expr)?;
                self.emit_r(bc_op::CMP_GT, dst, lr, rr, 1, expr);
            }
            ExprView::ScalarGe(l, r) => {
                let (lr, rr) = self.compile_pair(l, r, dst, expr)?;
                self.emit_r(bc_op::CMP_GE, dst, lr, rr, 1, expr);
            }
            ExprView::BitEq(l, r) => {
                let (lr, rr) = self.compile_pair(l, r, dst, expr)?;
                self.emit_r(bc_op::BIT_EQ, dst, lr, rr, 0, expr);
            }
            ExprView::Not(inner) => {
                let src = self.compile_expr(inner, dst)?;
                self.emit_r(bc_op::NOT, dst, src, 0, 0, expr);
            }
            ExprView::And(l, r) => {
                if matches!(
                    self.pool.view(ty),
                    semantic_pool::TermData::Primitive(semantic_pool::Primitive::BitVec(_))
                ) {
                    let (lr, rr) = self.compile_pair(l, r, dst, expr)?;
                    self.emit_r(bc_op::BIT_AND, dst, lr, rr, 0, expr);
                } else {
                    let lr = self.compile_expr(l, dst)?;
                    if lr != dst {
                        self.emit_r(bc_op::MOV, dst, lr, 0, 0, l);
                    }
                    let j_short = self.emit_jump_placeholder(bc_op::JMP_IF_NOT, dst, expr);
                    let rr = self.compile_expr(r, dst)?;
                    if rr != dst {
                        self.emit_r(bc_op::MOV, dst, rr, 0, 0, r);
                    }
                    let end_pc = self.code.len();
                    self.patch_jump(j_short, end_pc)?;
                }
            }
            ExprView::Or(l, r) => {
                if matches!(
                    self.pool.view(ty),
                    semantic_pool::TermData::Primitive(semantic_pool::Primitive::BitVec(_))
                ) {
                    let (lr, rr) = self.compile_pair(l, r, dst, expr)?;
                    self.emit_r(bc_op::BIT_OR, dst, lr, rr, 0, expr);
                } else {
                    let lr = self.compile_expr(l, dst)?;
                    if lr != dst {
                        self.emit_r(bc_op::MOV, dst, lr, 0, 0, l);
                    }
                    let j_short = self.emit_jump_placeholder(bc_op::JMP_IF, dst, expr);
                    let rr = self.compile_expr(r, dst)?;
                    if rr != dst {
                        self.emit_r(bc_op::MOV, dst, rr, 0, 0, r);
                    }
                    let end_pc = self.code.len();
                    self.patch_jump(j_short, end_pc)?;
                }
            }
            ExprView::UnaryConv { op, operand } => {
                let src = self.compile_expr(operand, dst)?;
                let (mode, imm) = self.push_desc(&[u32::from(op as u8), ty.0])?;
                self.emit_a(bc_op::UNARY_CONV, mode, dst, src, imm, expr);
            }
            ExprView::BitIndex(v, i) => {
                let (vr, ir) = self.compile_pair(v, i, dst, expr)?;
                self.emit_r(
                    bc_op::BIT_INDEX,
                    dst,
                    vr,
                    ir,
                    u8::from(ty == TermId::BOOL),
                    expr,
                );
            }
            ExprView::BitConcat(l, r) => {
                let (lr, rr) = self.compile_pair(l, r, dst, expr)?;
                self.emit_r(bc_op::BIT_CONCAT, dst, lr, rr, 0, expr);
            }
            ExprView::BitSlice { value, start, end } => {
                let src = self.compile_expr(value, dst)?;
                let (mode, imm) = self.push_desc(&[start, end])?;
                self.emit_a(bc_op::BIT_SLICE, mode, dst, src, imm, expr);
            }
            ExprView::BitWindow { value, start, end } => {
                let (base, _) = self.compile_exprs_to_slots([value, start, end], dst, expr)?;
                let (mode, imm) = self.push_desc(&[u32::from(base), self.body.ty(expr).core.0])?;
                self.emit_a(bc_op::BIT_WINDOW, mode, dst, 0, imm, expr);
            }
            ExprView::BitAssign {
                place,
                start,
                end,
                value,
                ..
            } => {
                let vr = self.compile_expr(value, dst)?;
                let fields: Vec<_> = place.fields().collect();
                let mut desc = Vec::with_capacity(4 + fields.len() * 2);
                desc.push(place.root.0);
                desc.push(start);
                desc.push(end);
                desc.push(fields.len() as u32);
                for pf in fields {
                    push_place_field_desc(&mut desc, pf);
                }
                let (mode, imm) = self.push_desc(&desc)?;
                self.emit_a(bc_op::BIT_ASSIGN, mode, dst, vr, imm, expr);
                self.emit_a(bc_op::LOAD_UNIT, bc_mode::IMM, dst, 0, 0, expr);
            }
            ExprView::BitUpdate {
                value, selections, ..
            } => {
                let inputs = std::iter::once(value).chain(selections.operands());
                let (base, count) = self.compile_exprs_to_slots(inputs, dst, expr)?;
                let (mode, imm) = self.push_desc(&[expr.0, u32::from(base), u32::from(count)])?;
                self.emit_a(bc_op::BIT_UPDATE, mode, dst, 0, imm, expr);
                self.emit_a(bc_op::LOAD_UNIT, bc_mode::IMM, dst, 0, 0, expr);
            }

            // ── F. Runtime pointers (already rejected above by `is_runtime_pointer_op`) ─
            ExprView::AddressOf(_)
            | ExprView::ConstAddress { .. }
            | ExprView::StaticAddress(_)
            | ExprView::ReadPtr(_)
            | ExprView::WritePtr { .. }
            | ExprView::PtrField { .. }
            | ExprView::PtrAnonField { .. }
            | ExprView::BitWritePtr { .. } => {
                self.emit_a(
                    bc_op::REJECT_PTR,
                    bc_mode::IMM,
                    dst,
                    0,
                    u16::from(raw_op.0),
                    expr,
                );
            }

            // ── G. Type constructors & generic normal forms ─────────────────
            ExprView::TypeUnary { op, operand } => {
                let src = self.compile_expr(operand, dst)?;
                let (mode, imm) =
                    self.push_desc(&[type_ctor_sub::TYPE_UNARY, u32::from(op as u8)])?;
                self.emit_a(bc_op::TYPE_CTOR, mode, dst, src, imm, expr);
            }
            ExprView::TraitObjectType {
                interface,
                arguments,
            } => {
                let (base, len) = self.compile_exprs_to_slots(arguments.iter(), dst, expr)?;
                let (mode, imm) = self.push_desc(&[
                    type_ctor_sub::TRAIT_OBJECT_TYPE,
                    interface.0,
                    u32::from(base),
                    u32::from(len),
                ])?;
                self.emit_a(bc_op::TYPE_CTOR, mode, dst, 0, imm, expr);
            }
            ExprView::ClosureType {
                environment,
                signature,
            } => {
                let (base, len) = self.compile_exprs_to_slots(environment.iter(), dst, expr)?;
                let sr = self.compile_expr(signature, dst)?;
                let (mode, imm) = self.push_desc(&[
                    type_ctor_sub::CLOSURE_TYPE,
                    u32::from(base),
                    u32::from(len),
                ])?;
                self.emit_a(bc_op::TYPE_CTOR, mode, dst, sr, imm, expr);
            }
            ExprView::FunctionType { parameters, .. } => {
                let (base, len) = self.compile_exprs_to_slots(parameters.iter(), dst, expr)?;
                let (mode, imm) = self.push_desc(&[
                    type_ctor_sub::FUNCTION_TYPE,
                    expr.0,
                    u32::from(base),
                    u32::from(len),
                ])?;
                self.emit_a(bc_op::TYPE_CTOR, mode, dst, 0, imm, expr);
            }
            ExprView::FunctionResultType { signature, result } => {
                let (sr, rr) = self.compile_pair(signature, result, dst, expr)?;
                let (mode, imm) =
                    self.push_desc(&[type_ctor_sub::FUNCTION_RESULT_TYPE, u32::from(rr)])?;
                self.emit_a(bc_op::TYPE_CTOR, mode, dst, sr, imm, expr);
            }
            ExprView::NominalType { .. } => {
                let (mode, imm) = self.push_desc(&[type_ctor_sub::NOMINAL_TYPE, expr.0])?;
                self.emit_a(bc_op::TYPE_CTOR, mode, dst, 0, imm, expr);
            }
            ExprView::WithTypeInputs { .. } => {
                let (mode, imm) = self.push_desc(&[type_ctor_sub::WITH_TYPE_INPUTS, expr.0])?;
                self.emit_a(bc_op::TYPE_CTOR, mode, dst, 0, imm, expr);
            }
            ExprView::CheckTypeAlias { .. } => {
                let (mode, imm) = self.push_desc(&[type_ctor_sub::CHECK_TYPE_ALIAS, expr.0])?;
                self.emit_a(bc_op::TYPE_CTOR, mode, dst, 0, imm, expr);
            }
            ExprView::NormalFormType { .. } => {
                let (mode, imm) = self.push_desc(&[nf_ctor_sub::NORMAL_FORM_TYPE, expr.0])?;
                self.emit_a(bc_op::NORMAL_FORM_CTOR, mode, dst, 0, imm, expr);
            }
            ExprView::ApplyNormalForm { callee, .. } => {
                let cr = self.compile_expr(callee, dst)?;
                let (mode, imm) = self.push_desc(&[nf_ctor_sub::APPLY_NORMAL_FORM, expr.0])?;
                self.emit_a(bc_op::NORMAL_FORM_CTOR, mode, dst, cr, imm, expr);
            }
            ExprView::TypeEqual(l, r) => {
                let (lr, rr) = self.compile_pair(l, r, dst, expr)?;
                self.emit_r(bc_op::TYPE_EQUAL, dst, lr, rr, 0, expr);
            }

            // ── H. Reflection, diagnostics, synthesis & list/object/text ─────
            ExprView::ReflectUnary { op, operand } => {
                let src = self.compile_expr(operand, dst)?;
                let (mode, imm) =
                    self.push_desc(&[reflect_sub::REFLECT_UNARY, u32::from(op as u8)])?;
                self.emit_a(bc_op::REFLECT, mode, dst, src, imm, expr);
            }
            ExprView::ImplicitQuery { kind, operand } => {
                let src = if operand.is_some() {
                    self.compile_expr(operand, dst)?
                } else {
                    self.emit_a(bc_op::LOAD_UNIT, bc_mode::IMM, dst, 0, 0, expr);
                    dst
                };
                let (mode, imm) =
                    self.push_desc(&[reflect_sub::IMPLICIT_QUERY, u32::from(kind as u8)])?;
                self.emit_a(bc_op::REFLECT, mode, dst, src, imm, expr);
            }
            ExprView::EnumStructure { subject, query } => {
                let src = self.compile_expr(subject, dst)?;
                let (mode, imm) =
                    self.push_desc(&[reflect_sub::ENUM_STRUCTURE, u32::from(query as u8)])?;
                self.emit_a(bc_op::REFLECT, mode, dst, src, imm, expr);
            }
            ExprView::TypeKind { kind, operand } => {
                let src = self.compile_expr(operand, dst)?;
                let (mode, imm) =
                    self.push_desc(&[reflect_sub::TYPE_KIND, u32::from(kind as u8)])?;
                self.emit_a(bc_op::REFLECT, mode, dst, src, imm, expr);
            }
            ExprView::TypeQualified { qualifier, operand } => {
                let src = self.compile_expr(operand, dst)?;
                let (mode, imm) =
                    self.push_desc(&[reflect_sub::TYPE_QUALIFIED, u32::from(qualifier as u8)])?;
                self.emit_a(bc_op::REFLECT, mode, dst, src, imm, expr);
            }
            ExprView::TypeLayout { query, operand } => {
                let src = self.compile_expr(operand, dst)?;
                let (mode, imm) =
                    self.push_desc(&[reflect_sub::TYPE_LAYOUT, u32::from(query as u8)])?;
                self.emit_a(bc_op::REFLECT, mode, dst, src, imm, expr);
            }
            ExprView::ObjectEdit { subject, operation } => {
                let src = self.compile_expr(subject, dst)?;
                let (mode, imm) =
                    self.push_desc(&[reflect_sub::OBJECT_EDIT, u32::from(operation as u8)])?;
                self.emit_a(bc_op::REFLECT, mode, dst, src, imm, expr);
            }
            ExprView::ObjectQuery { subject, query } => {
                let src = self.compile_expr(subject, dst)?;
                let (mode, imm) =
                    self.push_desc(&[reflect_sub::OBJECT_QUERY, u32::from(query as u8)])?;
                self.emit_a(bc_op::REFLECT, mode, dst, src, imm, expr);
            }
            ExprView::TextQuery { subject, query } => {
                let src = self.compile_expr(subject, dst)?;
                let (mode, imm) =
                    self.push_desc(&[reflect_sub::TEXT_QUERY, u32::from(query as u8)])?;
                self.emit_a(bc_op::REFLECT, mode, dst, src, imm, expr);
            }
            ExprView::TypeListIndex(l, i) => {
                let (lr, ir) = self.compile_pair(l, i, dst, expr)?;
                self.emit_r(bc_op::LIST_INDEX, dst, lr, ir, 0, expr);
            }
            ExprView::ListConcat(l, r) => {
                let (lr, rr) = self.compile_pair(l, r, dst, expr)?;
                let (mode, imm) = self.push_desc(&[u32::from(rr), ty.0])?;
                self.emit_a(bc_op::LIST_CONCAT, mode, dst, lr, imm, expr);
            }
            ExprView::TypeHasField { subject, field } => {
                let (sr, fr) = self.compile_pair(subject, field, dst, expr)?;
                let (mode, imm) = self.push_desc(&[reflect_sub::TYPE_HAS_FIELD, u32::from(fr)])?;
                self.emit_a(bc_op::REFLECT, mode, dst, sr, imm, expr);
            }
            ExprView::TypeFieldType { subject, field } => {
                let (sr, fr) = self.compile_pair(subject, field, dst, expr)?;
                let (mode, imm) = self.push_desc(&[reflect_sub::TYPE_FIELD_TYPE, u32::from(fr)])?;
                self.emit_a(bc_op::REFLECT, mode, dst, sr, imm, expr);
            }
            ExprView::StructFieldType { subject, field } => {
                let (sr, fr) = self.compile_pair(subject, field, dst, expr)?;
                let (mode, imm) =
                    self.push_desc(&[reflect_sub::STRUCT_FIELD_TYPE, u32::from(fr)])?;
                self.emit_a(bc_op::REFLECT, mode, dst, sr, imm, expr);
            }
            ExprView::FieldPtr { .. } | ExprView::EnumVariantFieldPtr { .. } => {
                self.emit_a(
                    bc_op::REJECT_PTR,
                    bc_mode::IMM,
                    dst,
                    0,
                    u16::from(raw_op.0),
                    expr,
                );
            }
            ExprView::FieldValue { value, field } => {
                let (vr, fr) = self.compile_pair(value, field, dst, expr)?;
                let (mode, imm) = self.push_desc(&[u32::from(fr)])?;
                self.emit_a(bc_op::FIELD_VALUE, mode, dst, vr, imm, expr);
            }
            ExprView::ConstructStruct { fields } => {
                let fr = self.compile_expr(fields, dst)?;
                let (mode, imm) = self.push_desc(&[construct_agg_sub::CONSTRUCT_STRUCT, ty.0])?;
                self.emit_a(bc_op::CONSTRUCT_AGG, mode, dst, fr, imm, expr);
            }
            ExprView::ConstructEnum { variant, fields } => {
                let (vr, fr) = self.compile_pair(variant, fields, dst, expr)?;
                let (mode, imm) =
                    self.push_desc(&[construct_agg_sub::CONSTRUCT_ENUM, u32::from(fr), ty.0])?;
                self.emit_a(bc_op::CONSTRUCT_AGG, mode, dst, vr, imm, expr);
            }
            ExprView::VariantFieldType {
                subject,
                variant,
                field,
            } => {
                let (base, _) =
                    self.compile_exprs_to_slots([subject, variant, field], dst, expr)?;
                let (mode, imm) =
                    self.push_desc(&[reflect_sub::VARIANT_FIELD_TYPE, u32::from(base)])?;
                self.emit_a(bc_op::REFLECT, mode, dst, 0, imm, expr);
            }
            ExprView::ComptimeFieldEntry {
                value,
                field,
                ty: fty,
            } => {
                let (base, _) = self.compile_exprs_to_slots([value, field, fty], dst, expr)?;
                let (mode, imm) =
                    self.push_desc(&[construct_agg_sub::COMPTIME_FIELD_ENTRY, u32::from(base)])?;
                self.emit_a(bc_op::CONSTRUCT_AGG, mode, dst, 0, imm, expr);
            }
            ExprView::CompileError(msg) => {
                let mr = self.compile_expr(msg, dst)?;
                self.emit_a(bc_op::COMPILE_ERROR, bc_mode::IMM, dst, mr, 0, expr);
            }
            ExprView::EmitDiagnostic(pkt) => {
                let pr = self.compile_expr(pkt, dst)?;
                self.emit_a(bc_op::EMIT_DIAGNOSTIC, bc_mode::IMM, dst, pr, 0, expr);
            }
            ExprView::BuildNominal { kind, packet } => {
                let pr = self.compile_expr(packet, dst)?;
                self.emit_a(
                    bc_op::BUILD_NOMINAL,
                    bc_mode::IMM,
                    dst,
                    pr,
                    u16::from(kind as u8),
                    expr,
                );
            }
            ExprView::PublishLocalDef { template, captures } => {
                let cap_list: Vec<_> = captures.iter().collect();
                let (base, len) = self.compile_exprs_to_slots(
                    cap_list.iter().map(|&(_, val_e)| val_e),
                    dst,
                    expr,
                )?;
                let mut desc = Vec::with_capacity(3 + cap_list.len());
                desc.push(template.0);
                desc.push(u32::from(base));
                desc.push(u32::from(len));
                for &(loc, _) in &cap_list {
                    desc.push(loc.0);
                }
                let (mode, imm) = self.push_desc(&desc)?;
                self.emit_a(bc_op::PUBLISH_LOCAL_DEF, mode, dst, 0, imm, expr);
            }

            // ── I. Verification predicates, memory spec & CMTT ──────────────
            ExprView::Predicate {
                kind, condition, ..
            } => {
                let cr = self.compile_expr(condition, dst)?;
                self.emit_a(
                    bc_op::PREDICATE,
                    bc_mode::IMM,
                    dst,
                    cr,
                    u16::from(kind as u8),
                    expr,
                );
            }
            ExprView::MemoryViewRoot(_)
            | ExprView::MemoryViewEmpty
            | ExprView::MemSpecUnary { .. }
            | ExprView::MemRefCellView { .. }
            | ExprView::MemViewUnion(_)
            | ExprView::MemEffectAtomic { .. }
            | ExprView::MemEffectJoin(_, _)
            | ExprView::MemSeparated(_, _)
            | ExprView::MemSubView(_, _) => {
                let (mode, imm) = self.push_desc(&[expr.0])?;
                self.emit_a(bc_op::MEM_SPEC, mode, dst, 0, imm, expr);
            }
            ExprView::AssertReachability { value, .. } => {
                let r = self.compile_expr(value, dst)?;
                if r != dst {
                    self.emit_r(bc_op::MOV, dst, r, 0, 0, expr);
                }
            }
            ExprView::QuoteExpr { fragment, .. } => {
                let (mode, imm) = self.push_desc(&[fragment.0, expr.0])?;
                self.emit_a(bc_op::QUOTE_CODE, mode, dst, 0, imm, expr);
            }
            ExprView::SpliceExpr { code, .. } => {
                let cr = self.compile_expr(code, dst)?;
                let (mode, imm) = self.push_desc(&[expr.0])?;
                self.emit_a(bc_op::SPLICE_CODE, mode, dst, cr, imm, expr);
            }
            ExprView::Unknown(op, _) => {
                return Err(VmError::UnsupportedOp(op));
            }
        }
        let _ = SCRATCH_REG_C;
        Ok(dst)
    }
}

fn push_place_field_desc(desc: &mut Vec<u32>, pf: PlaceField) {
    match pf.owner {
        FieldOwner::Nominal(d) => desc.push(d.0),
        FieldOwner::Anonymous => desc.push(DeclId::NONE_RAW),
    }
    desc.push(pf.index);
}

fn encode_bitvec_u64_term(
    pool: &SemanticPool,
    tid: ThreadId,
    width: u32,
    v: u64,
) -> VmResult<ComptimeVal> {
    let w = width as usize;
    if (w == 0 && v != 0) || (w > 0 && w < 64 && (v >> w) != 0) {
        return Err(VmError::InvalidOperation(format!(
            "literal {v} does not fit in BitVec<{width}>"
        )));
    }
    let word_count = w / 32 + usize::from(w % 32 != 0);
    let mut words = vec![0u32; word_count];
    if word_count >= 1 {
        words[0] = v as u32;
    }
    if word_count >= 2 {
        words[1] = (v >> 32) as u32;
    }
    Ok(ComptimeVal::term(pool.intern_term(
        tid,
        &TermKey::ValBitVec {
            width,
            words: &words,
        },
    )))
}

fn encode_lit_i64_for_ty(
    pool: &SemanticPool,
    tid: ThreadId,
    v: i64,
    ty: TermId,
) -> VmResult<ComptimeVal> {
    if let semantic_pool::TermData::Primitive(semantic_pool::Primitive::BitVec(w)) = pool.view(ty) {
        if v < 0 {
            return Err(VmError::InvalidOperation(format!(
                "negative literal {v} cannot be represented as BitVec<{w}>"
            )));
        }
        return encode_bitvec_u64_term(pool, tid, w, v as u64);
    }
    Ok(match IntDomain::from_type_term(pool, ty) {
        IntDomain::I8 if i8::try_from(v).is_ok() => ComptimeVal::from_i8(v as i8),
        IntDomain::I16 if i16::try_from(v).is_ok() => ComptimeVal::from_i16(v as i16),
        IntDomain::I32 if i32::try_from(v).is_ok() => ComptimeVal::from_i32(v as i32),
        IntDomain::U8 if u8::try_from(v).is_ok() => ComptimeVal::from_u8(v as u8),
        IntDomain::U16 if u16::try_from(v).is_ok() => ComptimeVal::from_u16(v as u16),
        IntDomain::U32 if u32::try_from(v).is_ok() => ComptimeVal::from_u32(v as u32),
        IntDomain::U64 if v >= 0 => ComptimeVal::from_u64_small(v as u64).unwrap_or_else(|| {
            let big = BigIntData::from_u128(v as u128);
            ComptimeVal::term(pool.intern_term(
                tid,
                &TermKey::ValIntBig {
                    negative: false,
                    limbs: &big.limbs,
                },
            ))
        }),
        IntDomain::Usize if usize::try_from(v).is_ok() => ComptimeVal::from_usize_small(v as usize)
            .unwrap_or_else(|| {
                let big = BigIntData::from_u128(v as u128);
                ComptimeVal::term(pool.intern_term(
                    tid,
                    &TermKey::ValIntBig {
                        negative: false,
                        limbs: &big.limbs,
                    },
                ))
            }),
        IntDomain::Isize if isize::try_from(v).is_ok() => ComptimeVal::from_isize_small(v as isize)
            .unwrap_or_else(|| {
                let big = BigIntData::from_i128(i128::from(v));
                ComptimeVal::term(pool.intern_term(
                    tid,
                    &TermKey::ValIntBig {
                        negative: big.negative,
                        limbs: &big.limbs,
                    },
                ))
            }),
        _ => ComptimeVal::from_i64_small(v).unwrap_or_else(|| {
            let big = BigIntData::from_i128(i128::from(v));
            ComptimeVal::term(pool.intern_term(
                tid,
                &TermKey::ValIntBig {
                    negative: big.negative,
                    limbs: &big.limbs,
                },
            ))
        }),
    })
}

fn encode_lit_u64_for_ty(
    pool: &SemanticPool,
    tid: ThreadId,
    v: u64,
    ty: TermId,
) -> VmResult<ComptimeVal> {
    if let semantic_pool::TermData::Primitive(semantic_pool::Primitive::BitVec(w)) = pool.view(ty) {
        return encode_bitvec_u64_term(pool, tid, w, v);
    }
    Ok(match IntDomain::from_type_term(pool, ty) {
        IntDomain::U8 if u8::try_from(v).is_ok() => ComptimeVal::from_u8(v as u8),
        IntDomain::U16 if u16::try_from(v).is_ok() => ComptimeVal::from_u16(v as u16),
        IntDomain::U32 if u32::try_from(v).is_ok() => ComptimeVal::from_u32(v as u32),
        IntDomain::Usize if usize::try_from(v).is_ok() => ComptimeVal::from_usize_small(v as usize)
            .unwrap_or_else(|| {
                let big = BigIntData::from_u128(u128::from(v));
                ComptimeVal::term(pool.intern_term(
                    tid,
                    &TermKey::ValIntBig {
                        negative: false,
                        limbs: &big.limbs,
                    },
                ))
            }),
        IntDomain::I8 if i8::try_from(v).is_ok() => ComptimeVal::from_i8(v as i8),
        IntDomain::I16 if i16::try_from(v).is_ok() => ComptimeVal::from_i16(v as i16),
        IntDomain::I32 if i32::try_from(v).is_ok() => ComptimeVal::from_i32(v as i32),
        IntDomain::I64 if i64::try_from(v).is_ok() => ComptimeVal::from_i64_small(v as i64)
            .unwrap_or_else(|| {
                let big = BigIntData::from_u128(u128::from(v));
                ComptimeVal::term(pool.intern_term(
                    tid,
                    &TermKey::ValIntBig {
                        negative: false,
                        limbs: &big.limbs,
                    },
                ))
            }),
        _ => ComptimeVal::from_u64_small(v).unwrap_or_else(|| {
            let big = BigIntData::from_u128(u128::from(v));
            ComptimeVal::term(pool.intern_term(
                tid,
                &TermKey::ValIntBig {
                    negative: false,
                    limbs: &big.limbs,
                },
            ))
        }),
    })
}

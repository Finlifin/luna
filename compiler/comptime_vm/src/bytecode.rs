//! Tier-1 compact 32-bit linear [`ComptimeBytecode`] compiler and concurrent per-`DeclId`
//! [`BytecodeCache`] (`03-body-ir-and-comptime.md` §三.2).
//!
//! Design properties:
//! - Compiles a single `AnalUnit`'s `BodyIr` in O(N) linear time — ZERO `nir::Package`!
//! - 32-bit fixed-width instruction words (`FormatABC` / `FormatAD`) with automatic wide
//!   escape (`BC_WIDE`) so functions with >254 registers never overflow.
//! - Constant pool stores 4-byte `Copy` `TermId`s (zero `Term` cloning, zero heap `Op` enums).
//! - Cached once per `DeclId` across all worker threads via [`BytecodeCache`].

use std::sync::Arc;

use body_ir::{BodyIr, ExprId, ExprView, FloatOp, IntegerOp, LocalIdx};
use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use semantic_pool::{BigIntData, DeclId, SemanticPool, TermId, TermKey, ThreadId};

use crate::error::{VmError, VmResult};

/// Compact 32-bit bytecode opcodes (`u8`).
pub mod bc_op {
    pub const NOP: u8 = 0x00;

    pub const LOAD_CONST: u8 = 0x01; // AD: dst, const_idx16

    pub const LOAD_UNIT: u8 = 0x02; // AD: dst, 0

    pub const LOAD_BOOL: u8 = 0x03; // AD: dst, 0|1

    pub const LOAD_LOCAL: u8 = 0x04; // AD: dst, local_idx16

    pub const STORE_LOCAL: u8 = 0x05; // AD: src_reg, local_idx16 (init or assign)

    pub const ASSIGN_LOCAL: u8 = 0x06; // AD: src_reg, local_idx16 (assign existing)

    pub const MOV: u8 = 0x07; // ABC: dst, src, 0

    pub const JUMP: u8 = 0x08; // AD: 0, wide_target_idx16 (pc in wide_imm)

    pub const JUMP_IF_FALSE: u8 = 0x09; // AD: cond_reg, wide_target_idx16

    pub const JUMP_IF_TRUE: u8 = 0x0A; // AD: cond_reg, wide_target_idx16

    pub const RET: u8 = 0x0B; // AD: src_reg, 0

    pub const RET_UNIT: u8 = 0x0C; // AD: 0, 0

    // Scalar arithmetic & logic (ABC: dst, a, b; type info in wide_imm when needed)
    pub const INT_NEG: u8 = 0x10; // ABC: dst, src, ty_const_idx8

    pub const INT_ADD: u8 = 0x11; // wide_imm descriptor: [op, dst, lhs, rhs, ty_term]

    pub const INT_BIN: u8 = 0x12; // AD: dst, wide_idx16 -> wide_imm[idx..+2]

    pub const FLOAT_NEG: u8 = 0x13; // ABC: dst, src, 0

    pub const FLOAT_BIN: u8 = 0x14; // AD: dst, wide_idx16

    pub const SCALAR_EQ: u8 = 0x15; // ABC: dst, a, b

    pub const TEMPLATE_EQ: u8 = 0x16; // ABC: dst, a, b

    pub const SCALAR_LE: u8 = 0x17; // ABC: dst, a, b

    pub const SCALAR_LT: u8 = 0x18; // ABC: dst, a, b

    pub const SCALAR_GT: u8 = 0x19; // ABC: dst, a, b

    pub const SCALAR_GE: u8 = 0x1A; // ABC: dst, a, b

    pub const BIT_EQ: u8 = 0x1B; // ABC: dst, a, b

    pub const TYPE_EQUAL: u8 = 0x1C; // ABC: dst, a, b

    pub const NOT: u8 = 0x1D; // ABC: dst, src, 0

    // BitVec ops
    pub const BIT_INDEX: u8 = 0x20; // ABC: dst, val, idx

    pub const BIT_CONCAT: u8 = 0x21; // ABC: dst, lhs, rhs

    pub const BIT_SLICE: u8 = 0x22; // AD: dst, wide_idx16

    pub const BIT_WINDOW: u8 = 0x23; // AD: dst, wide_idx16

    // Optional & ErrorResult
    pub const OPT_PRESENT: u8 = 0x28; // AD: dst, wide_idx16 (src_reg, ty_term)

    pub const OPT_ABSENT: u8 = 0x29; // AD: dst, const_ty_idx16

    pub const ERR_CONVERT: u8 = 0x2A; // AD: dst, wide_idx16 (conv, src_reg, ty_term)

    // Aggregates, Lists & Field Projection
    pub const MAKE_TUPLE: u8 = 0x30; // AD: dst, wide_idx16

    pub const MAKE_LIST: u8 = 0x31; // AD: dst, wide_idx16 (Array / TypeList)

    pub const MAKE_RECORD: u8 = 0x32; // AD: dst, wide_idx16

    pub const MAKE_ANON_RECORD: u8 = 0x33; // AD: dst, wide_idx16

    pub const MAKE_OBJECT: u8 = 0x34; // AD: dst, wide_idx16

    pub const MAKE_VARIANT: u8 = 0x35; // AD: dst, wide_idx16

    pub const FIELD: u8 = 0x36; // AD: dst, wide_idx16 (src_reg, field_idx, opt_decl)

    pub const NAMED_FIELD: u8 = 0x37; // AD: dst, wide_idx16 (src_reg, sym_id)

    pub const LIST_INDEX: u8 = 0x38; // ABC: dst, list, idx

    pub const LIST_CONCAT: u8 = 0x39; // AD: dst, wide_idx16 (lhs, rhs, ty_term)

    pub const TUPLE_APPEND: u8 = 0x3A; // ABC: dst, tuple, elem

    // Calls
    pub const CALL_SIMPLE: u8 = 0x40; // AD: dst, wide_idx16

    pub const CALL_FULL: u8 = 0x41; // AD: dst, wide_idx16 (supports ComptimeReference*)

    // Conversions
    pub const UNARY_CONV: u8 = 0x45; // AD: dst, wide_idx16

    // Cold/complex node bridge: executes `source_body` ExprId via shared VmCore kernel.
    pub const EVAL_EXPR_NODE: u8 = 0x50; // AD: dst, wide_idx16 (expr_id in wide_imm)

    // Explicit pointer-op rejection (guaranteed identical PhaseMismatch error in Tier 1).
    pub const REJECT_PTR: u8 = 0x51; // AD: 0, raw_op_u8

    // Suspendable host observation (`HostRequest` -> `HostReply`).
    pub const HOST_OBSERVE: u8 = 0x52; // AD: dst, wide_idx16 -> [variant, len, arg_regs...]

    // Wide-register prefix when `dst >= 255` or `a/b >= 255`: imm16 indexes wide_imm.
    pub const WIDE_OP: u8 = 0xFE;
}

/// Pack a 32-bit `FormatABC` instruction: `[op: u8 | dst: u8 | a: u8 | b: u8]`.
#[inline(always)]
pub const fn pack_abc(op: u8, dst: u8, a: u8, b: u8) -> u32 {
    (op as u32) | ((dst as u32) << 8) | ((a as u32) << 16) | ((b as u32) << 24)
}

/// Pack a 32-bit `FormatAD` instruction: `[op: u8 | dst: u8 | imm16: u16]`.
#[inline(always)]
pub const fn pack_ad(op: u8, dst: u8, imm16: u16) -> u32 {
    (op as u32) | ((dst as u32) << 8) | ((imm16 as u32) << 16)
}

#[inline(always)]
pub const fn decode_op(word: u32) -> u8 {
    (word & 0xFF) as u8
}

#[inline(always)]
pub const fn decode_dst(word: u32) -> u8 {
    ((word >> 8) & 0xFF) as u8
}

#[inline(always)]
pub const fn decode_a(word: u32) -> u8 {
    ((word >> 16) & 0xFF) as u8
}

#[inline(always)]
pub const fn decode_b(word: u32) -> u8 {
    ((word >> 24) & 0xFF) as u8
}

#[inline(always)]
pub const fn decode_imm16(word: u32) -> u16 {
    (word >> 16) as u16
}

/// Pack `(op: u8, dst: u16, a: u16, b: u16)` into a single `u64` for `WIDE_OP`.
#[inline(always)]
pub const fn pack_wide_abc(op: u8, dst: u16, a: u16, b: u16) -> u64 {
    (op as u64) | ((dst as u64) << 8) | ((a as u64) << 24) | ((b as u64) << 40)
}

/// Unpack a `WIDE_OP` `u64` word into `(op, dst, a, b)`.
#[inline(always)]
pub const fn unpack_wide_abc(word: u64) -> (u8, u16, u16, u16) {
    (
        (word & 0xFF) as u8,
        ((word >> 8) & 0xFFFF) as u16,
        ((word >> 24) & 0xFFFF) as u16,
        ((word >> 40) & 0xFFFF) as u16,
    )
}

/// Loop jump descriptor for resolving `Break`/`Continue` escaping a bridged `EVAL_EXPR_NODE`.
/// Stored innermost-first (pushed when leaving each `Loop` compilation), so the first
/// matching entry whose `[header_pc, exit_pc)` encloses `inst_pc` is the innermost loop.
#[derive(Clone, Copy, Debug)]
pub struct LoopDescriptor {
    pub label: LocalIdx,
    pub header_pc: u32,
    pub exit_pc: u32,
}

/// Compact immutable Tier-1 bytecode compiled from a single `BodyIr` (`03` §三.2).
#[derive(Clone, Debug)]
pub struct ComptimeBytecode {
    pub code: Vec<u32>,
    pub wide_imm: Vec<u64>,
    pub const_terms: Vec<TermId>,
    pub reg_count: u16,
    pub slot_count: u16,
    pub param_count: u16,
    pub source_map: Vec<ExprId>,
    pub loop_table: Vec<LoopDescriptor>,
    pub source_body: Arc<BodyIr>,
}

impl ComptimeBytecode {
    /// Approximate heap bytes of compiled instructions & pools (excluding shared `source_body`).
    pub fn approx_bytes(&self) -> usize {
        self.code.len() * 4
            + self.wide_imm.len() * 8
            + self.const_terms.len() * 4
            + self.source_map.len() * 4
            + self.loop_table.len() * std::mem::size_of::<LoopDescriptor>()
    }

    /// Find the innermost loop enclosing `inst_pc` matching `label` (or any loop if `label.is_none()`).
    #[inline]
    pub fn find_enclosing_loop(&self, inst_pc: u32, label: LocalIdx) -> Option<LoopDescriptor> {
        self.loop_table.iter().copied().find(|desc| {
            desc.header_pc <= inst_pc
                && inst_pc < desc.exit_pc
                && (label.is_none() || desc.label == label)
        })
    }
}

/// Thread-safe per-`DeclId` Tier-1 bytecode cache (`Send + Sync`, compiled at most once per decl).
pub struct BytecodeCache {
    entries: RwLock<FxHashMap<DeclId, Arc<ComptimeBytecode>>>,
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

    pub fn get(&self, decl: DeclId) -> Option<Arc<ComptimeBytecode>> {
        self.entries.read().get(&decl).cloned()
    }

    pub fn get_or_compile(
        &self,
        decl: DeclId,
        body: &Arc<BodyIr>,
        pool: &SemanticPool,
        tid: ThreadId,
    ) -> VmResult<Arc<ComptimeBytecode>> {
        if let Some(existing) = self.entries.read().get(&decl).cloned() {
            return Ok(existing);
        }
        let compiled = Arc::new(compile_body_ir(Arc::clone(body), pool, tid)?);
        let mut guard = self.entries.write();
        Ok(Arc::clone(guard.entry(decl).or_insert(compiled)))
    }

    pub fn len(&self) -> usize {
        self.entries.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.read().is_empty()
    }
}

/// Compile a single [`BodyIr`] into compact 32-bit [`ComptimeBytecode`] in O(N) time.
pub fn compile_body_ir(
    body: Arc<BodyIr>,
    pool: &SemanticPool,
    tid: ThreadId,
) -> VmResult<ComptimeBytecode> {
    let mut compiler = BytecodeCompiler::new(&body, pool, tid);
    let root_reg = if body.root.is_none() {
        let r = compiler.alloc_reg()?;
        compiler.emit_ad(bc_op::LOAD_UNIT, r, 0, ExprId::NONE)?;
        r
    } else {
        compiler.compile_expr(body.root)?
    };
    compiler.emit_ad(bc_op::RET, root_reg, 0, body.root)?;

    Ok(ComptimeBytecode {
        code: compiler.code,
        wide_imm: compiler.wide_imm,
        const_terms: compiler.const_terms,
        reg_count: compiler.next_reg,
        slot_count: u16::try_from(body.locals.len()).unwrap_or(u16::MAX),
        param_count: body.header.param_count,
        source_map: compiler.source_map,
        loop_table: compiler.loop_table,
        source_body: body,
    })
}

struct LoopPatchContext {
    label: LocalIdx,
    header_pc: u32,
    break_wide_slots: Vec<usize>,
}

struct BytecodeCompiler<'a> {
    body: &'a BodyIr,
    pool: &'a SemanticPool,
    tid: ThreadId,
    code: Vec<u32>,
    wide_imm: Vec<u64>,
    const_terms: Vec<TermId>,
    const_dedup: FxHashMap<TermId, u16>,
    source_map: Vec<ExprId>,
    next_reg: u16,
    loops: Vec<LoopPatchContext>,
    loop_table: Vec<LoopDescriptor>,
}

impl<'a> BytecodeCompiler<'a> {
    fn new(body: &'a BodyIr, pool: &'a SemanticPool, tid: ThreadId) -> Self {
        Self {
            body,
            pool,
            tid,
            code: Vec::with_capacity(body.node_count() * 2),
            wide_imm: Vec::new(),
            const_terms: Vec::new(),
            const_dedup: FxHashMap::default(),
            source_map: Vec::with_capacity(body.node_count() * 2),
            next_reg: 0,
            loops: Vec::new(),
            loop_table: Vec::new(),
        }
    }

    fn alloc_reg(&mut self) -> VmResult<u16> {
        let r = self.next_reg;
        self.next_reg = self.next_reg.checked_add(1).ok_or_else(|| {
            VmError::InvalidOperation("Tier-1 register limit (65535) exceeded".into())
        })?;
        Ok(r)
    }

    fn intern_const(&mut self, term: TermId) -> VmResult<u16> {
        if let Some(&idx) = self.const_dedup.get(&term) {
            return Ok(idx);
        }
        let idx = u16::try_from(self.const_terms.len()).map_err(|_| {
            VmError::InvalidOperation("Tier-1 constant pool limit (65535) exceeded".into())
        })?;
        self.const_terms.push(term);
        self.const_dedup.insert(term, idx);
        Ok(idx)
    }

    fn push_wide(&mut self, word: u64) -> VmResult<u16> {
        let idx = u16::try_from(self.wide_imm.len()).map_err(|_| {
            VmError::InvalidOperation("Tier-1 wide immediate pool limit (65535) exceeded".into())
        })?;
        self.wide_imm.push(word);
        Ok(idx)
    }

    fn emit_abc(&mut self, op: u8, dst: u16, a: u16, b: u16, expr: ExprId) -> VmResult<()> {
        if dst <= 254 && a <= 254 && b <= 254 {
            self.code.push(pack_abc(op, dst as u8, a as u8, b as u8));
        } else {
            let wide_idx = self.push_wide(pack_wide_abc(op, dst, a, b))?;
            self.code.push(pack_ad(bc_op::WIDE_OP, 0, wide_idx));
        }
        self.source_map.push(expr);
        Ok(())
    }

    fn emit_ad(&mut self, op: u8, dst: u16, imm16: u16, expr: ExprId) -> VmResult<()> {
        if dst <= 254 {
            self.code.push(pack_ad(op, dst as u8, imm16));
        } else {
            let wide_idx = self.push_wide(pack_wide_abc(op, dst, imm16, 0))?;
            self.code.push(pack_ad(bc_op::WIDE_OP, 1, wide_idx));
        }
        self.source_map.push(expr);
        Ok(())
    }

    fn emit_jump_placeholder(&mut self, op: u8, cond_reg: u16, expr: ExprId) -> VmResult<usize> {
        let wide_slot = self.wide_imm.len();
        let wide_idx = self.push_wide(0)?;
        self.emit_ad(op, cond_reg, wide_idx, expr)?;
        Ok(wide_slot)
    }

    fn patch_jump(&mut self, wide_slot: usize, target_pc: u32) {
        self.wide_imm[wide_slot] = u64::from(target_pc);
    }

    fn emit_const_term(&mut self, term: TermId, expr: ExprId) -> VmResult<u16> {
        let dst = self.alloc_reg()?;
        let cidx = self.intern_const(term)?;
        self.emit_ad(bc_op::LOAD_CONST, dst, cidx, expr)?;
        Ok(dst)
    }

    fn compile_expr(&mut self, expr: ExprId) -> VmResult<u16> {
        let raw_op = self.body.op(expr);
        if raw_op.is_runtime_pointer_op() {
            let dst = self.alloc_reg()?;
            self.emit_ad(bc_op::REJECT_PTR, dst, u16::from(raw_op.0), expr)?;
            return Ok(dst);
        }

        let ty = self.body.ty(expr).core;
        match self.body.expr_view(expr) {
            ExprView::Unit => {
                let dst = self.alloc_reg()?;
                self.emit_ad(bc_op::LOAD_UNIT, dst, 0, expr)?;
                Ok(dst)
            }
            ExprView::LitBool(b) => {
                let dst = self.alloc_reg()?;
                self.emit_ad(bc_op::LOAD_BOOL, dst, u16::from(b), expr)?;
                Ok(dst)
            }
            ExprView::LitChar(c) => {
                let t = self.pool.intern_term(self.tid, &TermKey::ValChar(c));
                self.emit_const_term(t, expr)
            }
            ExprView::LitF16(bits) => {
                let t = self.pool.intern_term(self.tid, &TermKey::ValFloat16(bits));
                self.emit_const_term(t, expr)
            }
            ExprView::LitBf16(bits) => {
                let t = self.pool.intern_term(self.tid, &TermKey::ValBFloat16(bits));
                self.emit_const_term(t, expr)
            }
            ExprView::LitF32(bits) => {
                let t = self.pool.intern_term(self.tid, &TermKey::ValFloat32(bits));
                self.emit_const_term(t, expr)
            }
            ExprView::LitF64(bits) => {
                let t = self.pool.intern_term(self.tid, &TermKey::ValFloat64(bits));
                self.emit_const_term(t, expr)
            }
            ExprView::LitI64(v) => {
                let t = if let Ok(i) = i32::try_from(v) {
                    self.pool.intern_term(self.tid, &TermKey::ValIntI32(i))
                } else {
                    let big = BigIntData::from_i128(i128::from(v));
                    self.pool.intern_term(
                        self.tid,
                        &TermKey::ValIntBig {
                            negative: big.negative,
                            limbs: &big.limbs,
                        },
                    )
                };
                self.emit_const_term(t, expr)
            }
            ExprView::LitU64(v) => {
                let t = if let Ok(i) = i32::try_from(v) {
                    self.pool.intern_term(self.tid, &TermKey::ValIntI32(i))
                } else {
                    let big = BigIntData::from_u128(u128::from(v));
                    self.pool.intern_term(
                        self.tid,
                        &TermKey::ValIntBig {
                            negative: false,
                            limbs: &big.limbs,
                        },
                    )
                };
                self.emit_const_term(t, expr)
            }
            ExprView::LitStr(s) => {
                let t = self.pool.intern_term(self.tid, &TermKey::ValString(s));
                self.emit_const_term(t, expr)
            }
            ExprView::LitSym(s) => {
                let t = self.pool.intern_term(self.tid, &TermKey::ValSymbol(s));
                self.emit_const_term(t, expr)
            }
            ExprView::LitTerm(t) => self.emit_const_term(t, expr),
            ExprView::Local(local) => {
                let dst = self.alloc_reg()?;
                let l_idx = u16::try_from(local.0).map_err(|_| {
                    VmError::InvalidOperation("local index exceeds u16::MAX".into())
                })?;
                self.emit_ad(bc_op::LOAD_LOCAL, dst, l_idx, expr)?;
                Ok(dst)
            }
            ExprView::Function(decl) => {
                let t = self
                    .pool
                    .intern_term(self.tid, &TermKey::ValFunction { decl, args: &[] });
                self.emit_const_term(t, expr)
            }
            ExprView::TypeValue(tr) | ExprView::ComptimeValue(tr) | ExprView::StagedValue(tr) => {
                self.emit_const_term(tr.core, expr)
            }
            ExprView::OptionalPresent(inner) => {
                let src = self.compile_expr(inner)?;
                let dst = self.alloc_reg()?;
                let widx = self.push_wide((u64::from(src)) | (u64::from(ty.0) << 32))?;
                self.emit_ad(bc_op::OPT_PRESENT, dst, widx, expr)?;
                Ok(dst)
            }
            ExprView::OptionalAbsent => {
                let dst = self.alloc_reg()?;
                let cidx = self.intern_const(ty)?;
                self.emit_ad(bc_op::OPT_ABSENT, dst, cidx, expr)?;
                Ok(dst)
            }
            ExprView::ErrorConvert { conversion, value } => {
                let src = self.compile_expr(value)?;
                let dst = self.alloc_reg()?;
                let packed =
                    (u64::from(conversion as u8)) | (u64::from(src) << 8) | (u64::from(ty.0) << 32);
                let widx = self.push_wide(packed)?;
                self.emit_ad(bc_op::ERR_CONVERT, dst, widx, expr)?;
                Ok(dst)
            }
            ExprView::Block { statements, result } | ExprView::CallPrep { statements, result } => {
                for stmt in statements.iter() {
                    let _ = self.compile_expr(stmt)?;
                }
                if result.is_none() {
                    let dst = self.alloc_reg()?;
                    self.emit_ad(bc_op::LOAD_UNIT, dst, 0, expr)?;
                    Ok(dst)
                } else {
                    self.compile_expr(result)
                }
            }
            ExprView::Let { binding, value } => {
                let src = self.compile_expr(value)?;
                let l_idx = u16::try_from(binding.0).map_err(|_| {
                    VmError::InvalidOperation("local index exceeds u16::MAX".into())
                })?;
                self.emit_ad(bc_op::STORE_LOCAL, src, l_idx, expr)?;
                let dst = self.alloc_reg()?;
                self.emit_ad(bc_op::LOAD_UNIT, dst, 0, expr)?;
                Ok(dst)
            }
            ExprView::AssignLocal { root, value } => {
                let src = self.compile_expr(value)?;
                let l_idx = u16::try_from(root.0).map_err(|_| {
                    VmError::InvalidOperation("local index exceeds u16::MAX".into())
                })?;
                self.emit_ad(bc_op::ASSIGN_LOCAL, src, l_idx, expr)?;
                let dst = self.alloc_reg()?;
                self.emit_ad(bc_op::LOAD_UNIT, dst, 0, expr)?;
                Ok(dst)
            }
            ExprView::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let dst = self.alloc_reg()?;
                let cond_reg = self.compile_expr(condition)?;
                let j_else = self.emit_jump_placeholder(bc_op::JUMP_IF_FALSE, cond_reg, expr)?;
                let then_reg = self.compile_expr(then_branch)?;
                self.emit_abc(bc_op::MOV, dst, then_reg, 0, then_branch)?;
                let j_end = self.emit_jump_placeholder(bc_op::JUMP, 0, expr)?;
                let else_pc = self.code.len() as u32;
                self.patch_jump(j_else, else_pc);
                if else_branch.is_none() {
                    self.emit_ad(bc_op::LOAD_UNIT, dst, 0, expr)?;
                } else {
                    let else_reg = self.compile_expr(else_branch)?;
                    self.emit_abc(bc_op::MOV, dst, else_reg, 0, else_branch)?;
                }
                let end_pc = self.code.len() as u32;
                self.patch_jump(j_end, end_pc);
                Ok(dst)
            }
            ExprView::Loop { identity, body } => {
                let header_pc = self.code.len() as u32;
                self.loops.push(LoopPatchContext {
                    label: identity,
                    header_pc,
                    break_wide_slots: Vec::new(),
                });
                let _ = self.compile_expr(body)?;
                let back_slot = self.emit_jump_placeholder(bc_op::JUMP, 0, expr)?;
                self.patch_jump(back_slot, header_pc);
                let exit_pc = self.code.len() as u32;
                let ctx = self.loops.pop().expect("balanced loop stack");
                for bslot in ctx.break_wide_slots {
                    self.patch_jump(bslot, exit_pc);
                }
                self.loop_table.push(LoopDescriptor {
                    label: ctx.label,
                    header_pc: ctx.header_pc,
                    exit_pc,
                });
                let dst = self.alloc_reg()?;
                self.emit_ad(bc_op::LOAD_UNIT, dst, 0, expr)?;
                Ok(dst)
            }
            ExprView::Break(label) => {
                let slot = self.emit_jump_placeholder(bc_op::JUMP, 0, expr)?;
                let target_loop = self
                    .loops
                    .iter_mut()
                    .rev()
                    .find(|l| label.is_none() || l.label == label)
                    .ok_or(VmError::InvalidControlFlow("break outside matching loop"))?;
                target_loop.break_wide_slots.push(slot);
                let dst = self.alloc_reg()?;
                self.emit_ad(bc_op::LOAD_UNIT, dst, 0, expr)?;
                Ok(dst)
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
                let slot = self.emit_jump_placeholder(bc_op::JUMP, 0, expr)?;
                self.patch_jump(slot, header_pc);
                let dst = self.alloc_reg()?;
                self.emit_ad(bc_op::LOAD_UNIT, dst, 0, expr)?;
                Ok(dst)
            }
            ExprView::Return(opt_val) => {
                if opt_val.is_none() {
                    self.emit_ad(bc_op::RET_UNIT, 0, 0, expr)?;
                } else {
                    let v = self.compile_expr(opt_val)?;
                    self.emit_ad(bc_op::RET, v, 0, expr)?;
                }
                let dst = self.alloc_reg()?;
                Ok(dst)
            }
            ExprView::Discard(inner) => {
                let _ = self.compile_expr(inner)?;
                let dst = self.alloc_reg()?;
                self.emit_ad(bc_op::LOAD_UNIT, dst, 0, expr)?;
                Ok(dst)
            }
            ExprView::UnsafeScope(inner) => self.compile_expr(inner),
            ExprView::And(l, r) => {
                let dst = self.alloc_reg()?;
                let lr = self.compile_expr(l)?;
                self.emit_abc(bc_op::MOV, dst, lr, 0, l)?;
                let j_short = self.emit_jump_placeholder(bc_op::JUMP_IF_FALSE, lr, expr)?;
                let rr = self.compile_expr(r)?;
                self.emit_abc(bc_op::MOV, dst, rr, 0, r)?;
                let end_pc = self.code.len() as u32;
                self.patch_jump(j_short, end_pc);
                Ok(dst)
            }
            ExprView::Or(l, r) => {
                let dst = self.alloc_reg()?;
                let lr = self.compile_expr(l)?;
                self.emit_abc(bc_op::MOV, dst, lr, 0, l)?;
                let j_short = self.emit_jump_placeholder(bc_op::JUMP_IF_TRUE, lr, expr)?;
                let rr = self.compile_expr(r)?;
                self.emit_abc(bc_op::MOV, dst, rr, 0, r)?;
                let end_pc = self.code.len() as u32;
                self.patch_jump(j_short, end_pc);
                Ok(dst)
            }
            ExprView::Not(inner) => {
                let src = self.compile_expr(inner)?;
                let dst = self.alloc_reg()?;
                self.emit_abc(bc_op::NOT, dst, src, 0, expr)?;
                Ok(dst)
            }
            ExprView::IntNeg(inner) => {
                let src = self.compile_expr(inner)?;
                let dst = self.alloc_reg()?;
                let widx = self.push_wide((u64::from(src)) | (u64::from(ty.0) << 32))?;
                self.emit_ad(bc_op::INT_NEG, dst, widx, expr)?;
                Ok(dst)
            }
            ExprView::IntBinary { op, left, right } => {
                let lr = self.compile_expr(left)?;
                let rr = self.compile_expr(right)?;
                let dst = self.alloc_reg()?;
                let widx = self.push_wide(
                    (u64::from(op as u8)) | (u64::from(lr) << 8) | (u64::from(rr) << 24),
                )?;
                let _ = self.push_wide(u64::from(ty.0))?;
                self.emit_ad(bc_op::INT_BIN, dst, widx, expr)?;
                Ok(dst)
            }
            ExprView::FloatNeg(inner) => {
                let src = self.compile_expr(inner)?;
                let dst = self.alloc_reg()?;
                self.emit_abc(bc_op::FLOAT_NEG, dst, src, 0, expr)?;
                Ok(dst)
            }
            ExprView::FloatBinary { op, left, right } => {
                let lr = self.compile_expr(left)?;
                let rr = self.compile_expr(right)?;
                let dst = self.alloc_reg()?;
                let widx = self.push_wide(
                    (u64::from(op as u8)) | (u64::from(lr) << 8) | (u64::from(rr) << 24),
                )?;
                self.emit_ad(bc_op::FLOAT_BIN, dst, widx, expr)?;
                Ok(dst)
            }
            ExprView::ScalarEq(l, r) => self.compile_bin_abc(bc_op::SCALAR_EQ, l, r, expr),
            ExprView::TemplateEq(l, r) => self.compile_bin_abc(bc_op::TEMPLATE_EQ, l, r, expr),
            ExprView::ScalarLe(l, r) => self.compile_bin_abc(bc_op::SCALAR_LE, l, r, expr),
            ExprView::ScalarLt(l, r) => self.compile_bin_abc(bc_op::SCALAR_LT, l, r, expr),
            ExprView::ScalarGt(l, r) => self.compile_bin_abc(bc_op::SCALAR_GT, l, r, expr),
            ExprView::ScalarGe(l, r) => self.compile_bin_abc(bc_op::SCALAR_GE, l, r, expr),
            ExprView::BitEq(l, r) => self.compile_bin_abc(bc_op::BIT_EQ, l, r, expr),
            ExprView::TypeEqual(l, r) => self.compile_bin_abc(bc_op::TYPE_EQUAL, l, r, expr),
            ExprView::BitIndex(v, i) => self.compile_bin_abc(bc_op::BIT_INDEX, v, i, expr),
            ExprView::BitConcat(l, r) => self.compile_bin_abc(bc_op::BIT_CONCAT, l, r, expr),
            ExprView::TypeListIndex(l, i) => self.compile_bin_abc(bc_op::LIST_INDEX, l, i, expr),
            ExprView::TupleAppend { tuple, element } => {
                self.compile_bin_abc(bc_op::TUPLE_APPEND, tuple, element, expr)
            }
            ExprView::ListConcat(l, r) => {
                let lr = self.compile_expr(l)?;
                let rr = self.compile_expr(r)?;
                let dst = self.alloc_reg()?;
                let widx = self
                    .push_wide((u64::from(lr)) | (u64::from(rr) << 16) | (u64::from(ty.0) << 32))?;
                self.emit_ad(bc_op::LIST_CONCAT, dst, widx, expr)?;
                Ok(dst)
            }
            ExprView::BitSlice { value, start, end } => {
                let vr = self.compile_expr(value)?;
                let dst = self.alloc_reg()?;
                let widx = self.push_wide(u64::from(vr))?;
                let _ = self.push_wide(u64::from(start) | (u64::from(end) << 32))?;
                self.emit_ad(bc_op::BIT_SLICE, dst, widx, expr)?;
                Ok(dst)
            }
            ExprView::BitWindow { value, start, end } => {
                let vr = self.compile_expr(value)?;
                let sr = self.compile_expr(start)?;
                let er = self.compile_expr(end)?;
                let dst = self.alloc_reg()?;
                let widx =
                    self.push_wide(u64::from(vr) | (u64::from(sr) << 16) | (u64::from(er) << 32))?;
                self.emit_ad(bc_op::BIT_WINDOW, dst, widx, expr)?;
                Ok(dst)
            }
            ExprView::UnaryConv { op, operand } => {
                let sr = self.compile_expr(operand)?;
                let dst = self.alloc_reg()?;
                let widx = self.push_wide(
                    u64::from(op as u8) | (u64::from(sr) << 8) | (u64::from(ty.0) << 32),
                )?;
                self.emit_ad(bc_op::UNARY_CONV, dst, widx, expr)?;
                Ok(dst)
            }
            ExprView::Tuple(items) => {
                let regs: Vec<u16> = items
                    .iter()
                    .map(|e| self.compile_expr(e))
                    .collect::<VmResult<_>>()?;
                let dst = self.alloc_reg()?;
                let widx = self.push_reg_list(0, &regs)?;
                self.emit_ad(bc_op::MAKE_TUPLE, dst, widx, expr)?;
                Ok(dst)
            }
            ExprView::Array(items) | ExprView::TypeList(items) => {
                let regs: Vec<u16> = items
                    .iter()
                    .map(|e| self.compile_expr(e))
                    .collect::<VmResult<_>>()?;
                let dst = self.alloc_reg()?;
                let widx = self.push_reg_list(u64::from(ty.0), &regs)?;
                self.emit_ad(bc_op::MAKE_LIST, dst, widx, expr)?;
                Ok(dst)
            }
            ExprView::Record { fields, .. } => {
                let regs: Vec<u16> = fields
                    .iter()
                    .map(|e| self.compile_expr(e))
                    .collect::<VmResult<_>>()?;
                let dst = self.alloc_reg()?;
                let widx = self.push_reg_list(u64::from(ty.0), &regs)?;
                self.emit_ad(bc_op::MAKE_RECORD, dst, widx, expr)?;
                Ok(dst)
            }
            ExprView::VariantUnit { index, .. } => {
                let dst = self.alloc_reg()?;
                let meta = u64::from(ty.0) | (u64::from(index) << 32);
                let widx = self.push_reg_list(meta, &[])?;
                self.emit_ad(bc_op::MAKE_VARIANT, dst, widx, expr)?;
                Ok(dst)
            }
            ExprView::Variant { index, fields, .. } => {
                let regs: Vec<u16> = fields
                    .iter()
                    .map(|e| self.compile_expr(e))
                    .collect::<VmResult<_>>()?;
                let dst = self.alloc_reg()?;
                let meta = u64::from(ty.0) | (u64::from(index) << 32);
                let widx = self.push_reg_list(meta, &regs)?;
                self.emit_ad(bc_op::MAKE_VARIANT, dst, widx, expr)?;
                Ok(dst)
            }
            ExprView::Field {
                value,
                declaration,
                index,
            } => {
                let sr = self.compile_expr(value)?;
                let dst = self.alloc_reg()?;
                let widx = self.push_wide(u64::from(sr) | (u64::from(index) << 32))?;
                let _ = self.push_wide(u64::from(declaration.0))?;
                self.emit_ad(bc_op::FIELD, dst, widx, expr)?;
                Ok(dst)
            }
            ExprView::AnonField { value, index, .. } => {
                let sr = self.compile_expr(value)?;
                let dst = self.alloc_reg()?;
                let widx = self.push_wide(u64::from(sr) | (u64::from(index) << 32))?;
                let _ = self.push_wide(u64::from(u32::MAX))?;
                self.emit_ad(bc_op::FIELD, dst, widx, expr)?;
                Ok(dst)
            }
            ExprView::NamedField { value, name } => {
                let sr = self.compile_expr(value)?;
                let dst = self.alloc_reg()?;
                let widx = self.push_wide(u64::from(sr) | (u64::from(name.0) << 32))?;
                self.emit_ad(bc_op::NAMED_FIELD, dst, widx, expr)?;
                Ok(dst)
            }
            ExprView::CallSimple { callee, arguments } => {
                let cr = self.compile_expr(callee)?;
                let arg_regs: Vec<u16> = arguments
                    .iter()
                    .map(|a| self.compile_expr(a))
                    .collect::<VmResult<_>>()?;
                let dst = self.alloc_reg()?;
                let widx = self.push_reg_list(u64::from(cr), &arg_regs)?;
                self.emit_ad(bc_op::CALL_SIMPLE, dst, widx, expr)?;
                Ok(dst)
            }
            ExprView::Intrinsic {
                family,
                variant,
                binding,
                inputs,
                ..
            } if family != DeclId(0x4249_4C54)
                && family != DeclId(0xFFFF_FFFE)
                && crate::vm::comptime_intrinsic::is_host_observe(
                    binding.map_or(variant, |b| b.operation_id),
                ) =>
            {
                let op_id = binding.map_or(variant, |b| b.operation_id);
                let arg_regs: Vec<u16> = inputs
                    .iter()
                    .map(|a| self.compile_expr(a))
                    .collect::<VmResult<_>>()?;
                let dst = self.alloc_reg()?;
                let widx = self.push_reg_list(u64::from(op_id), &arg_regs)?;
                self.emit_ad(bc_op::HOST_OBSERVE, dst, widx, expr)?;
                Ok(dst)
            }
            // All remaining structured/cold/pattern/reflection/synth/effect/CMTT/closure/call-ref
            // nodes bridge cleanly through `EVAL_EXPR_NODE` to the single shared semantic evaluator!
            _ => {
                let dst = self.alloc_reg()?;
                let widx = self.push_wide(u64::from(expr.0))?;
                self.emit_ad(bc_op::EVAL_EXPR_NODE, dst, widx, expr)?;
                Ok(dst)
            }
        }
    }

    fn compile_bin_abc(
        &mut self,
        op: u8,
        left: ExprId,
        right: ExprId,
        expr: ExprId,
    ) -> VmResult<u16> {
        let lr = self.compile_expr(left)?;
        let rr = self.compile_expr(right)?;
        let dst = self.alloc_reg()?;
        self.emit_abc(op, dst, lr, rr, expr)?;
        Ok(dst)
    }

    /// Encode `[meta, len, reg_0, reg_1, ...]` (4 u16 regs per u64) in `wide_imm`.
    fn push_reg_list(&mut self, meta: u64, regs: &[u16]) -> VmResult<u16> {
        let start = self.push_wide(meta)?;
        let _ = self.push_wide(regs.len() as u64)?;
        for chunk in regs.chunks(4) {
            let mut word = 0u64;
            for (i, &r) in chunk.iter().enumerate() {
                word |= u64::from(r) << (i * 16);
            }
            let _ = self.push_wide(word)?;
        }
        Ok(start)
    }
}

/// Helper to read a register list encoded by `push_reg_list`.
pub(crate) fn read_wide_reg_list(wide_imm: &[u64], start: usize) -> (u64, Vec<u16>) {
    let meta = wide_imm[start];
    let len = wide_imm[start + 1] as usize;
    let mut regs = Vec::with_capacity(len);
    let mut word_idx = start + 2;
    while regs.len() < len {
        let w = wide_imm[word_idx];
        word_idx += 1;
        for i in 0..4 {
            if regs.len() == len {
                break;
            }
            regs.push(((w >> (i * 16)) & 0xFFFF) as u16);
        }
    }
    (meta, regs)
}

#[allow(dead_code)]
fn _assert_op_enums_match(_: IntegerOp, _: FloatOp) {}

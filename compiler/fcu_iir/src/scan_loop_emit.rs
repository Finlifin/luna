//! Mechanical SIMD first-event byte-scan and bounded-history automaton block-validation
//! synthesis during `IirToLlvmEmitter` lowering.
//!
//! Algorithmic foundations:
//! - Vectorized nibble-lookup classification (`pshufb`) and SIMD UTF-8 / structural
//!   byte scanning informed by Geoff Langdale & Daniel Lemire (`simdjson`, VLDB 2019;
//!   upstream license: Apache-2.0 OR MIT), John Keiser & Daniel Lemire (*Validating
//!   UTF-8 in Less Than One Instruction Per Byte*, SPE 2021), and Wojciech Muła &
//!   Daniel Lemire (2018).
//!
//! Implements Proposal 0007 §6.3 with strictly general, name-independent IR analysis:
//! 1. **Cursor & invariant recognition**: identifies monotonic read-only byte-cursor loops
//!    in either pointer-cursor (`end.byte_diff(p) > 0` / `p < end`) or index-cursor
//!    (`i < len` with loop-invariant `*u8` or `Slice<u8>` base) form, proving the cursor
//!    is never address-taken and bounds/base are loop-invariant.
//! 2. **Mode 1 — Universal First-Event Scan**: exhaustively evaluates the loop body over
//!    all 256 byte values (`0..=255`) via a bounded pure `IirUnit` evaluator (following
//!    pure helper `CallDirect`s in `all_units`, `Match`, `PatternEnum`, `If`, `BitVec`,
//!    and memory intrinsics) to extract the exact `stop_set: ByteSet`. Synthesizes and
//!    256-byte verifies a `<16 x i8>` [`ByteClassifierPlan`], emitting a SIMD fast-scan
//!    loop strictly guarded by `rem >= 16` that jumps straight into the original scalar
//!    body on the exact first event byte (`cursor + cttz(mask)`).
//! 3. **Mode 2 — Bounded-History Automaton Block Validation**: when a loop consumes
//!    multi-byte atomic units (`1..=4` bytes) with zero non-cursor side effects on valid
//!    steps, runs an interval-splitting symbolic `IirUnit` evaluator to extract the exact
//!    `Vec<PrefixRule>`, minimizes the DFA (`ByteDfa::minimize`), derives bounded history
//!    `D_0 -> ... -> D_k == ∅` (`derive_bounded_history`), synthesizes and exhaustively
//!    verifies a [`ParallelWindowValidator`], and emits a `<16 x i8>` parallel block
//!    validator pre-loop with automatic self-loop (ASCII) fast-skip and exact `pending_len`
//!    rewind to the original scalar loop for lossless EOF/error recovery.

use bitvec_opt::{
    BoundedHistoryResult, ByteClassifierPlan, ByteDfa, ByteSet, ParallelWindowValidator,
    PrefixRule, SingleTableOp, ThreeTableValidator, synthesize_byte_classifier,
};
use body_ir::{PatId, PatInlineLit, PatView};
use rustc_hash::FxHashSet;

use super::*;
use crate::mono::RuntimeEnvShapeId;

type UnitKeyLookup = FxHashMap<(DeclId, Vec<TermId>, RuntimeEnvShapeId), usize>;

fn lookup_unit_index(fcu: &Fcu, map: &UnitKeyLookup, key: crate::MonoKey) -> Option<usize> {
    let args = fcu.pool.term_slice(key.type_args).to_vec();
    map.get(&(key.decl, args, key.env_shape)).copied()
}

/// Maximum interpreter steps allowed per single probe path (bounded compile-time work).
const MAX_PROBE_STEPS: usize = 2048;

/// Maximum call depth when following pure helper `CallDirect`s across `all_units`.
const MAX_CALL_DEPTH: usize = 14;

/// Maximum symbolic paths explored during Mode 2 multi-byte prefix rule extraction.
const MAX_SYMBOLIC_PATHS: usize = 64;

/// Fixed baseline 128-bit SIMD vector width in bytes (`<16 x i8>` — SSE2 / NEON baseline).
const SIMD_BLOCK_WIDTH: u32 = 16;

/// Recognized monotonic byte cursor loop header.
#[derive(Clone, Copy, Debug)]
enum CursorKind {
    /// Pointer cursor `p: *u8` advancing up to loop-invariant `end: *u8`.
    Pointer { cursor: LocalIdx, end: LocalIdx },
    /// Index cursor `i: usize` advancing up to loop-invariant `len: usize`,
    /// reading bytes from loop-invariant `base` (`*u8` or `Slice<u8>`).
    Index {
        cursor: LocalIdx,
        len: LocalIdx,
        base: BufferBase,
    },
}

/// Loop-invariant buffer base pointer source for index-cursor loops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BufferBase {
    /// Direct `*u8` local (`base.read_padding(i, u8)` or `(base + i).*`).
    PtrLocal(LocalIdx),
    /// `Slice<u8>` local whose field 0 is `*u8` (`bytes.get(i)`).
    SliceLocal(LocalIdx),
}

/// Extracted loop skeleton ready for Mode 1 / Mode 2 analysis.
struct ParsedByteLoop {
    label: LocalIdx,
    cursor: CursorKind,
    /// Optional secondary predicate from `while rem > 0 and extra_guard { ... }`
    /// that breaks out of the loop when false.
    extra_guard: Option<IirId>,
    /// Body statements executed after the leading header bound check passes.
    body_stmts: Vec<IirId>,
    /// Final tail expression of the loop body (executed after `body_stmts`).
    body_tail: IirId,
    /// Optional pure inner self-loop fast-skip `Loop` statement index inside `body_stmts`
    /// (e.g. a hand-written 8-byte ASCII pre-skip inside `validate_utf8_raw`).
    inner_skip_loop_idx: Option<usize>,
}

/// Concrete/abstract value tracked by [`ScanIirEval`].
#[derive(Clone, Debug)]
enum EvalVal {
    Unit,
    Int {
        bits: u128,
        width: u32,
        signed: bool,
    },
    /// The invariant buffer origin is not the current byte of an index loop.
    BasePtr(u32),
    BaseAddr(u32),
    /// Current index plus a proven small displacement.
    Index(i64),
    /// The loop limit, or a particular slice length (guarded by the clamped limit).
    Length(Option<u32>),
    /// Unsigned interval for intermediate bounds checks.
    Range(u128, u128),
    /// Pointer at `cursor + offset`.
    Ptr {
        base_id: u32,
        offset: i64,
    },
    /// End pointer `end` of the buffer (`addr == base_addr + rem`).
    PtrEnd {
        base_id: u32,
    },
    /// Integer address `ptr_addr(Ptr { base_id, offset })`.
    Addr {
        base_id: u32,
        offset: i64,
    },
    /// Integer address `ptr_addr(PtrEnd { base_id })`.
    AddrEnd {
        base_id: u32,
    },
    /// Symbolic remaining length `rem - delta`.
    RemMinus(i64),
    /// Current unaligned word, intersected with a constant bit mask.
    MaskedWord(u64),
    /// Symbolic byte read from buffer at `cursor + offset` (used in Mode 2 interval splitting).
    SymByte {
        offset: u8,
    },
    /// Symbolic bit-concatenation of slices of buffer bytes `b_0..b_3` (LSB-first piece list).
    /// Each piece `(byte_idx, src_lo, dst_lo, width)` contributes `((b[byte_idx] >> src_lo) & mask) << dst_lo`.
    SymBits {
        width: u32,
        pieces: Vec<SymBitPiece>,
    },
    OptionalPresent(Box<EvalVal>),
    OptionalAbsent,
    Tuple(Vec<EvalVal>),
    Struct(Vec<EvalVal>),
    EnumVariant {
        decl: DeclId,
        variant: u32,
        fields: Vec<EvalVal>,
    },
    ErrorOk(Box<EvalVal>),
    ErrorErr,
    /// Pointer to a loop-invariant struct value (e.g. `&Slice<u8>` passed to `Slice.get(*self, i)`).
    PtrToStruct(Vec<EvalVal>),
    /// Pointer to a single field value inside a loop-invariant struct (e.g. `self.raw_addr`).
    PtrToVal(Box<EvalVal>),
    /// Any unrelated loop-invariant value (`out`, `chunk_start`, `self`, etc.).
    Opaque,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SymBitPiece {
    byte_idx: u8,
    src_lo: u8,
    dst_lo: u8,
    width: u8,
}

impl EvalVal {
    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Int { bits, width: 1, .. } => Some((*bits & 1) != 0),
            Self::Int { bits, .. } => Some(*bits != 0),
            _ => None,
        }
    }

    fn as_sym_bits(&self) -> Option<(u32, Vec<SymBitPiece>)> {
        match self {
            Self::SymByte { offset } => Some((
                8,
                vec![SymBitPiece {
                    byte_idx: *offset,
                    src_lo: 0,
                    dst_lo: 0,
                    width: 8,
                }],
            )),
            Self::SymBits { width, pieces } => Some((*width, pieces.clone())),
            _ => None,
        }
    }
}

/// Control-flow signal returned by [`ScanIirEval`].
#[derive(Clone, Debug)]
enum EvalFlow {
    Normal(EvalVal),
    ContinueLoop,
    BreakLoop,
    ReturnVal(EvalVal),
    /// Path hit a non-cursor mutation, impure call, pointer write, or opaque branch.
    Event,
    /// Path tried to read a byte offset beyond the concrete single-byte probe (`offset > 0`).
    ReadAhead,
    /// Analysis budget exceeded or unsupported construct — safely abort optimization.
    Bail,
}

fn bool_flow(value: bool) -> EvalFlow {
    EvalFlow::Normal(EvalVal::Int {
        bits: u128::from(value),
        width: 1,
        signed: false,
    })
}

/// Byte source fed to [`ScanIirEval`].
#[derive(Clone, Copy, Debug)]
enum ByteFeed {
    /// Mode 1: concrete single byte `b0` at offset 0; any read at `offset > 0` yields `ReadAhead`.
    SingleByte { b0: u8 },
    /// Mode 2: symbolic bytes `b_0..b_3` constrained by `constraints: [ByteSet; 4]`.
    Symbolic,
    /// One inner-loop iteration, partitioned by word availability and
    /// by the result of a single masked test against zero.
    SkipWord {
        full: bool,
        zero: bool,
        tested: Option<u64>,
    },
}

/// Bounded pure `IirUnit` evaluator supporting both concrete 256-byte Mode 1 probes and
/// interval-splitting symbolic Mode 2 multi-byte rule extraction.
#[derive(Clone)]
struct ScanIirEval<'a> {
    fcu: &'a Fcu,
    all_units: &'a [IirUnit],
    unit_by_key: &'a UnitKeyLookup,
    loop_label: LocalIdx,
    cursor_local: LocalIdx,
    /// `Some(ptr_local)` for pointer cursor; `Some(base_local)` for index cursor.
    primary_base_id: u32,
    feed: ByteFeed,
    steps_left: usize,
    /// Tracked state of the root loop iteration.
    cursor_offset: i64,
    cursor_assigned: bool,
    mutated_other_local: bool,
    had_side_effect: bool,
    /// A continuation is valid only when its consumed prefix implies every
    /// assumed bound. A scalar break can only rely on the current byte.
    required_rem: u128,
    index_is_zero: bool,
    tested_zero: bool,
    observed_base_id: Option<u32>,
    max_read_offset: Option<u32>,
    /// Symbolic per-byte domain constraints for Mode 2 (`b_0..b_3`).
    sym_domains: [ByteSet; 4],
    /// Pending split branches pushed during Mode 2 symbolic evaluation.
    pending_splits: Option<Vec<[ByteSet; 4]>>,
}

impl<'a> ScanIirEval<'a> {
    /// Some arithmetic helpers branch on a zero operand. If the index is
    /// tested, prove the same step for both zero and all nonzero indices.
    /// A different byte partition or a different action requires scalar replay.
    fn probe(&mut self, unit: &IirUnit, parsed: &ParsedByteLoop, init: &[EvalVal]) -> EvalFlow {
        let run = |eval: &mut Self| {
            eval.eval_root_unit(
                unit,
                parsed.extra_guard,
                &parsed.body_stmts,
                parsed.body_tail,
                init.to_vec(),
                parsed.inner_skip_loop_idx,
            )
        };
        let mut zero = self.clone();
        let flow = run(self);
        if !self.tested_zero
            || !matches!(
                flow,
                EvalFlow::Normal(_) | EvalFlow::ContinueLoop | EvalFlow::BreakLoop
            )
        {
            return flow;
        }
        zero.index_is_zero = true;
        let alt = run(&mut zero);
        if std::mem::discriminant(&flow) != std::mem::discriminant(&alt)
            || self.cursor_assigned != zero.cursor_assigned
            || self.cursor_offset != zero.cursor_offset
            || self.observed_base_id != zero.observed_base_id
            || self.max_read_offset != zero.max_read_offset
            || self.sym_domains != zero.sym_domains
            || zero.had_side_effect
            || zero.mutated_other_local
        {
            return EvalFlow::Event;
        }
        self.required_rem = self.required_rem.max(zero.required_rem);
        flow
    }

    fn eval_root_unit(
        &mut self,
        unit: &IirUnit,
        extra_guard: Option<IirId>,
        stmts: &[IirId],
        tail: IirId,
        init_locals: Vec<EvalVal>,
        skip_stmt_idx: Option<usize>,
    ) -> EvalFlow {
        let mut locals = init_locals;
        if let Some(eg) = extra_guard {
            match self.eval_inst(unit, eg, &mut locals, 0, true) {
                EvalFlow::Normal(v) if v.as_bool() == Some(true) => {}
                EvalFlow::Normal(v) if v.as_bool() == Some(false) => return EvalFlow::BreakLoop,
                EvalFlow::Normal(_) => return EvalFlow::Event,
                other => return other,
            }
        }
        for (idx, &s) in stmts.iter().enumerate() {
            if skip_stmt_idx == Some(idx) {
                continue;
            }
            match self.eval_inst(unit, s, &mut locals, 0, true) {
                EvalFlow::Normal(_) => {}
                other => return other,
            }
        }
        self.eval_inst(unit, tail, &mut locals, 0, true)
    }

    fn consume_step(&mut self) -> bool {
        if self.steps_left == 0 {
            return false;
        }
        self.steps_left -= 1;
        true
    }

    fn int_width_signed(&self, term: TermId) -> Option<(u32, bool)> {
        let eff = unwrap_value_term(self.fcu, term);
        match self.fcu.pool.view(eff) {
            TermData::Primitive(Primitive::Bool) => Some((1, false)),
            TermData::Primitive(Primitive::Char) => Some((32, false)),
            TermData::Primitive(Primitive::U8) => Some((8, false)),
            TermData::Primitive(Primitive::I8) => Some((8, true)),
            TermData::Primitive(Primitive::U16) => Some((16, false)),
            TermData::Primitive(Primitive::I16) => Some((16, true)),
            TermData::Primitive(Primitive::U32) => Some((32, false)),
            TermData::Primitive(Primitive::I32) => Some((32, true)),
            TermData::Primitive(Primitive::U64) => Some((64, false)),
            TermData::Primitive(Primitive::I64) => Some((64, true)),
            TermData::Primitive(Primitive::U128) => Some((128, false)),
            TermData::Primitive(Primitive::I128) => Some((128, true)),
            TermData::Primitive(Primitive::Usize) => Some((self.fcu.target_pointer_bits, false)),
            TermData::Primitive(Primitive::Isize) => Some((self.fcu.target_pointer_bits, true)),
            TermData::Primitive(Primitive::BitVec(w)) if w <= 128 => Some((w, false)),
            TermData::Primitive(Primitive::SizedInt { signed, width }) if width <= 128 => {
                Some((u32::from(width), signed))
            }
            TermData::Nominal { decl, .. } => {
                let pe_map = self.fcu.pattern_enums.read();
                pe_map.get(&decl).map(|pe| (pe.bit_width, false))
            }
            _ => None,
        }
    }

    fn read_buffer_byte(&mut self, base_id: u32, offset: i64) -> EvalFlow {
        if offset < 0 || offset > 15 {
            return EvalFlow::Event;
        }
        if let Some(prev) = self.observed_base_id {
            if prev != base_id {
                return EvalFlow::Bail;
            }
        } else {
            self.observed_base_id = Some(base_id);
        }
        let off = offset as u32;
        self.max_read_offset = Some(self.max_read_offset.map_or(off, |m| m.max(off)));

        match self.feed {
            ByteFeed::SingleByte { b0 } => {
                if off == 0 {
                    EvalFlow::Normal(EvalVal::Int {
                        bits: b0 as u128,
                        width: 8,
                        signed: false,
                    })
                } else {
                    EvalFlow::ReadAhead
                }
            }
            ByteFeed::SkipWord { .. } => EvalFlow::Bail,
            ByteFeed::Symbolic => {
                if off >= 4 {
                    return EvalFlow::Bail;
                }
                let dom = self.sym_domains[off as usize];
                if dom.is_empty() {
                    return EvalFlow::Bail;
                }
                if dom.count() == 1
                    && let Some(b) = dom.iter().next()
                {
                    EvalFlow::Normal(EvalVal::Int {
                        bits: b as u128,
                        width: 8,
                        signed: false,
                    })
                } else {
                    EvalFlow::Normal(EvalVal::SymByte { offset: off as u8 })
                }
            }
        }
    }

    fn eval_inst(
        &mut self,
        unit: &IirUnit,
        id: IirId,
        locals: &mut Vec<EvalVal>,
        depth: usize,
        is_root_unit: bool,
    ) -> EvalFlow {
        if !self.consume_step() {
            return EvalFlow::Bail;
        }
        let Some(view) = unit.inst_view(id) else {
            return EvalFlow::Bail;
        };
        let ty = unwrap_value_term(self.fcu, unit.tys[id.index()].core);

        match view {
            IirInstView::Unit | IirInstView::OptionalAbsent => {
                if matches!(view, IirInstView::OptionalAbsent) {
                    EvalFlow::Normal(EvalVal::OptionalAbsent)
                } else {
                    EvalFlow::Normal(EvalVal::Unit)
                }
            }
            IirInstView::OptionalPresent(inner) => {
                match self.eval_inst(unit, inner, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => EvalFlow::Normal(EvalVal::OptionalPresent(Box::new(v))),
                    other => other,
                }
            }
            IirInstView::LitBool(b) => EvalFlow::Normal(EvalVal::Int {
                bits: u128::from(b),
                width: 1,
                signed: false,
            }),
            IirInstView::LitChar(c) => EvalFlow::Normal(EvalVal::Int {
                bits: c as u128,
                width: 32,
                signed: false,
            }),
            IirInstView::LitU64(v) => {
                let (w, s) = self.int_width_signed(ty).unwrap_or((64, false));
                EvalFlow::Normal(EvalVal::Int {
                    bits: mask_width(v as u128, w),
                    width: w,
                    signed: s,
                })
            }
            IirInstView::LitI64(v) => {
                let (w, s) = self.int_width_signed(ty).unwrap_or((64, true));
                EvalFlow::Normal(EvalVal::Int {
                    bits: mask_width(v as i128 as u128, w),
                    width: w,
                    signed: s,
                })
            }
            IirInstView::LitConstTerm(t) => match self.fcu.pool.view(t) {
                TermData::ValBool(b) => EvalFlow::Normal(EvalVal::Int {
                    bits: u128::from(b),
                    width: 1,
                    signed: false,
                }),
                TermData::ValInt(bi) => {
                    let (w, s) = self.int_width_signed(ty).unwrap_or((64, true));
                    let Some(raw) = bigint_to_u128(&bi) else {
                        return EvalFlow::Normal(EvalVal::Opaque);
                    };
                    EvalFlow::Normal(EvalVal::Int {
                        bits: mask_width(raw, w),
                        width: w,
                        signed: s,
                    })
                }
                TermData::ValBitVec(bv) if bv.width <= 128 => {
                    let mut acc = 0u128;
                    for (wi, &w32) in bv.words.iter().take(4).enumerate() {
                        acc |= (w32 as u128) << (wi * 32);
                    }
                    EvalFlow::Normal(EvalVal::Int {
                        bits: mask_width(acc, bv.width),
                        width: bv.width,
                        signed: false,
                    })
                }
                _ => EvalFlow::Normal(EvalVal::Opaque),
            },
            IirInstView::Local(loc) => {
                let v = locals.get(loc.index()).cloned().unwrap_or(EvalVal::Opaque);
                EvalFlow::Normal(v)
            }
            IirInstView::Let { binding, value } => {
                let v = match self.eval_inst(unit, value, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                if binding.index() >= locals.len() {
                    locals.resize(binding.index() + 1, EvalVal::Opaque);
                }
                locals[binding.index()] = v;
                EvalFlow::Normal(EvalVal::Unit)
            }
            IirInstView::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
                ..
            } => {
                let v = match self.eval_inst(unit, value, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                let val_ty = unwrap_value_term(self.fcu, unit.tys[value.index()].core);
                let saved = locals.clone();
                match self.match_pattern(unit, pattern, &v, val_ty, locals) {
                    PatMatchRes::Matched => {
                        if guard.is_some() {
                            match self.eval_inst(unit, guard, locals, depth, is_root_unit) {
                                EvalFlow::Normal(gv) if gv.as_bool() == Some(true) => {
                                    EvalFlow::Normal(EvalVal::Unit)
                                }
                                EvalFlow::Normal(gv) if gv.as_bool() == Some(false) => {
                                    *locals = saved;
                                    if otherwise.is_some() {
                                        self.eval_inst(unit, otherwise, locals, depth, is_root_unit)
                                    } else {
                                        EvalFlow::Event
                                    }
                                }
                                other => other,
                            }
                        } else {
                            EvalFlow::Normal(EvalVal::Unit)
                        }
                    }
                    PatMatchRes::NoMatch => {
                        *locals = saved;
                        if otherwise.is_some() {
                            self.eval_inst(unit, otherwise, locals, depth, is_root_unit)
                        } else {
                            EvalFlow::Event
                        }
                    }
                    PatMatchRes::Event => EvalFlow::Event,
                    PatMatchRes::Bail => EvalFlow::Bail,
                }
            }
            IirInstView::AssignLocal { root, value } => {
                let v = match self.eval_inst(unit, value, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                if is_root_unit {
                    if root == self.cursor_local {
                        match &v {
                            EvalVal::Ptr { base_id, offset }
                                if *base_id == self.primary_base_id =>
                            {
                                self.cursor_offset = *offset;
                                self.cursor_assigned = true;
                            }
                            EvalVal::Index(delta) => {
                                self.cursor_offset = *delta;
                                self.cursor_assigned = true;
                            }
                            _ => return EvalFlow::Event,
                        }
                    } else if unit.locals.get(root.index()).is_some() {
                        // Assigning a non-cursor local visible outside this iteration is an event.
                        self.mutated_other_local = true;
                        return EvalFlow::Event;
                    }
                }
                if root.index() >= locals.len() {
                    locals.resize(root.index() + 1, EvalVal::Opaque);
                }
                locals[root.index()] = v;
                EvalFlow::Normal(EvalVal::Unit)
            }
            IirInstView::Block { stmts, result } => {
                for &s in &stmts {
                    match self.eval_inst(unit, s, locals, depth, is_root_unit) {
                        EvalFlow::Normal(_) => {}
                        other => return other,
                    }
                }
                if result.is_some() {
                    self.eval_inst(unit, result, locals, depth, is_root_unit)
                } else {
                    EvalFlow::Normal(EvalVal::Unit)
                }
            }
            IirInstView::CleanupScope { drops, .. } if !drops.is_empty() => {
                self.had_side_effect = true;
                EvalFlow::Event
            }
            IirInstView::CleanupScope { body, .. } | IirInstView::UnsafeScope(body) => {
                self.eval_inst(unit, body, locals, depth, is_root_unit)
            }
            IirInstView::Discard(inner) => {
                match self.eval_inst(unit, inner, locals, depth, is_root_unit) {
                    EvalFlow::Normal(_) => EvalFlow::Normal(EvalVal::Unit),
                    other => other,
                }
            }
            IirInstView::Break(lbl) => {
                if is_root_unit && lbl == self.loop_label {
                    EvalFlow::BreakLoop
                } else {
                    EvalFlow::Event
                }
            }
            IirInstView::Continue(lbl) => {
                if is_root_unit && lbl == self.loop_label {
                    EvalFlow::ContinueLoop
                } else {
                    EvalFlow::Event
                }
            }
            IirInstView::Return(val) => {
                let rv = if val.is_some() {
                    match self.eval_inst(unit, val, locals, depth, is_root_unit) {
                        EvalFlow::Normal(v) => v,
                        other => return other,
                    }
                } else {
                    EvalVal::Unit
                };
                if is_root_unit {
                    EvalFlow::Event
                } else {
                    EvalFlow::ReturnVal(rv)
                }
            }
            IirInstView::If {
                cond,
                then_br,
                else_br,
            } => {
                let cv = match self.eval_inst(unit, cond, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                let Some(b) = cv.as_bool() else {
                    return EvalFlow::Event;
                };
                if b {
                    self.eval_inst(unit, then_br, locals, depth, is_root_unit)
                } else if else_br.is_some() {
                    self.eval_inst(unit, else_br, locals, depth, is_root_unit)
                } else {
                    EvalFlow::Normal(EvalVal::Unit)
                }
            }
            IirInstView::Not(inner) => {
                let v = match self.eval_inst(unit, inner, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                match v {
                    EvalVal::Int {
                        bits,
                        width,
                        signed,
                    } => EvalFlow::Normal(EvalVal::Int {
                        bits: mask_width(!bits, width),
                        width,
                        signed,
                    }),
                    _ => EvalFlow::Event,
                }
            }
            IirInstView::And(l, r) => {
                let lv = match self.eval_inst(unit, l, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                // Short-circuit boolean `and`!
                if matches!(self.fcu.pool.view(ty), TermData::Primitive(Primitive::Bool))
                    && lv.as_bool() == Some(false)
                {
                    return EvalFlow::Normal(EvalVal::Int {
                        bits: 0,
                        width: 1,
                        signed: false,
                    });
                }
                let rv = match self.eval_inst(unit, r, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                match (lv, rv) {
                    (
                        EvalVal::MaskedWord(mask),
                        EvalVal::Int {
                            bits, width: 64, ..
                        },
                    )
                    | (
                        EvalVal::Int {
                            bits, width: 64, ..
                        },
                        EvalVal::MaskedWord(mask),
                    ) => EvalFlow::Normal(EvalVal::MaskedWord(mask & bits as u64)),
                    (
                        EvalVal::Int {
                            bits: a,
                            width,
                            signed,
                        },
                        EvalVal::Int { bits: b, .. },
                    ) => EvalFlow::Normal(EvalVal::Int {
                        bits: mask_width(a & b, width),
                        width,
                        signed,
                    }),
                    _ => EvalFlow::Event,
                }
            }
            IirInstView::Or(l, r) => {
                let lv = match self.eval_inst(unit, l, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                // Short-circuit boolean `or`!
                if matches!(self.fcu.pool.view(ty), TermData::Primitive(Primitive::Bool))
                    && lv.as_bool() == Some(true)
                {
                    return EvalFlow::Normal(EvalVal::Int {
                        bits: 1,
                        width: 1,
                        signed: false,
                    });
                }
                let rv = match self.eval_inst(unit, r, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                match (lv, rv) {
                    (
                        EvalVal::Int {
                            bits: a,
                            width,
                            signed,
                        },
                        EvalVal::Int { bits: b, .. },
                    ) => EvalFlow::Normal(EvalVal::Int {
                        bits: mask_width(a | b, width),
                        width,
                        signed,
                    }),
                    _ => EvalFlow::Event,
                }
            }
            IirInstView::IntBinary { op, left, right } => {
                let lv = match self.eval_inst(unit, left, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                let rv = match self.eval_inst(unit, right, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                self.eval_int_binop(op, lv, rv, ty)
            }
            IirInstView::ScalarCmp { op, left, right } => {
                let lv = match self.eval_inst(unit, left, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                let rv = match self.eval_inst(unit, right, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                self.eval_scalar_cmp(op, lv, rv)
            }
            IirInstView::BitEq(l, r) => {
                let lv = match self.eval_inst(unit, l, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                let rv = match self.eval_inst(unit, r, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                self.eval_scalar_cmp(ScalarCmpOp::Eq, lv, rv)
            }
            IirInstView::UnaryConv { op, operand } => {
                let v = match self.eval_inst(unit, operand, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                self.eval_unary_conv(op, v, ty)
            }
            IirInstView::BitSlice { value, start, end } => {
                let v = match self.eval_inst(unit, value, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                if start >= end {
                    return EvalFlow::Normal(EvalVal::Int {
                        bits: 0,
                        width: 0,
                        signed: false,
                    });
                }
                let out_w = end - start;
                match v {
                    EvalVal::Int { bits, .. } => EvalFlow::Normal(EvalVal::Int {
                        bits: mask_width(bits >> start, out_w),
                        width: out_w,
                        signed: false,
                    }),
                    EvalVal::SymByte { offset } if end <= 8 => EvalFlow::Normal(EvalVal::SymBits {
                        width: out_w,
                        pieces: vec![SymBitPiece {
                            byte_idx: offset,
                            src_lo: start as u8,
                            dst_lo: 0,
                            width: out_w as u8,
                        }],
                    }),
                    EvalVal::SymBits { pieces, .. } => {
                        let mut sliced = Vec::new();
                        for p in pieces {
                            let p_lo = p.dst_lo as u32;
                            let p_hi = p_lo + p.width as u32;
                            let ov_lo = p_lo.max(start);
                            let ov_hi = p_hi.min(end);
                            if ov_lo < ov_hi {
                                sliced.push(SymBitPiece {
                                    byte_idx: p.byte_idx,
                                    src_lo: p.src_lo + (ov_lo - p_lo) as u8,
                                    dst_lo: (ov_lo - start) as u8,
                                    width: (ov_hi - ov_lo) as u8,
                                });
                            }
                        }
                        EvalFlow::Normal(EvalVal::SymBits {
                            width: out_w,
                            pieces: sliced,
                        })
                    }
                    _ => EvalFlow::Event,
                }
            }
            IirInstView::BitConcat(hi, lo) => {
                let hv = match self.eval_inst(unit, hi, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                let lv = match self.eval_inst(unit, lo, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                match (hv, lv) {
                    (
                        EvalVal::Int {
                            bits: hb,
                            width: hw,
                            ..
                        },
                        EvalVal::Int {
                            bits: lb,
                            width: lw,
                            ..
                        },
                    ) if hw + lw <= 128 => EvalFlow::Normal(EvalVal::Int {
                        bits: (mask_width(hb, hw) << lw) | mask_width(lb, lw),
                        width: hw + lw,
                        signed: false,
                    }),
                    (h_other, l_other) => {
                        if let (Some((hw, mut hp)), Some((lw, lp))) =
                            (h_other.as_sym_bits(), l_other.as_sym_bits())
                            && hw + lw <= 64
                        {
                            for p in &mut hp {
                                p.dst_lo += lw as u8;
                            }
                            let mut combined = lp;
                            combined.extend(hp);
                            EvalFlow::Normal(EvalVal::SymBits {
                                width: hw + lw,
                                pieces: combined,
                            })
                        } else {
                            EvalFlow::Event
                        }
                    }
                }
            }
            IirInstView::Tuple(elems) => {
                let mut vals = Vec::with_capacity(elems.len());
                for &e in &elems {
                    match self.eval_inst(unit, e, locals, depth, is_root_unit) {
                        EvalFlow::Normal(v) => vals.push(v),
                        other => return other,
                    }
                }
                EvalFlow::Normal(EvalVal::Tuple(vals))
            }
            IirInstView::Record { fields, .. } | IirInstView::AnonRecord(fields) => {
                let mut vals = Vec::with_capacity(fields.len());
                for &f in &fields {
                    match self.eval_inst(unit, f, locals, depth, is_root_unit) {
                        EvalFlow::Normal(v) => vals.push(v),
                        other => return other,
                    }
                }
                EvalFlow::Normal(EvalVal::Struct(vals))
            }
            IirInstView::VariantUnit { decl, index } => EvalFlow::Normal(EvalVal::EnumVariant {
                decl,
                variant: index,
                fields: Vec::new(),
            }),
            IirInstView::Variant {
                decl,
                index,
                fields,
            } => {
                let mut vals = Vec::with_capacity(fields.len());
                for &f in &fields {
                    match self.eval_inst(unit, f, locals, depth, is_root_unit) {
                        EvalFlow::Normal(v) => vals.push(v),
                        other => return other,
                    }
                }
                EvalFlow::Normal(EvalVal::EnumVariant {
                    decl,
                    variant: index,
                    fields: vals,
                })
            }
            IirInstView::UnionInit {
                decl,
                field_index,
                value,
            } => match self.eval_inst(unit, value, locals, depth, is_root_unit) {
                EvalFlow::Normal(v) => EvalFlow::Normal(EvalVal::EnumVariant {
                    decl,
                    variant: field_index,
                    fields: vec![v],
                }),
                other => other,
            },
            IirInstView::Field { value, index, .. } | IirInstView::AnonField { value, index } => {
                let v = match self.eval_inst(unit, value, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                match v {
                    EvalVal::Tuple(mut fs) | EvalVal::Struct(mut fs) => {
                        if (index as usize) < fs.len() {
                            EvalFlow::Normal(fs.swap_remove(index as usize))
                        } else {
                            EvalFlow::Bail
                        }
                    }
                    _ => EvalFlow::Normal(EvalVal::Opaque),
                }
            }
            IirInstView::AddressOf(inner) => match unit.inst_view(inner) {
                Some(IirInstView::Local(loc)) => match locals.get(loc.index()).cloned() {
                    Some(EvalVal::Struct(fields)) => EvalFlow::Normal(EvalVal::PtrToStruct(fields)),
                    Some(v) => EvalFlow::Normal(EvalVal::PtrToVal(Box::new(v))),
                    None => EvalFlow::Event,
                },
                _ => EvalFlow::Event,
            },
            IirInstView::PtrField { pointer, index, .. }
            | IirInstView::PtrAnonField { pointer, index } => {
                let pv = match self.eval_inst(unit, pointer, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                match pv {
                    EvalVal::PtrToStruct(mut fields) if (index as usize) < fields.len() => {
                        EvalFlow::Normal(EvalVal::PtrToVal(Box::new(
                            fields.swap_remove(index as usize),
                        )))
                    }
                    _ => EvalFlow::Event,
                }
            }
            IirInstView::ReadPtr(ptr_id) => {
                let pv = match self.eval_inst(unit, ptr_id, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                match pv {
                    EvalVal::Ptr { base_id, offset }
                        if matches!(self.fcu.pool.view(ty), TermData::Primitive(Primitive::U8)) =>
                    {
                        self.read_buffer_byte(base_id, offset)
                    }
                    EvalVal::PtrToVal(inner) => EvalFlow::Normal(*inner),
                    _ => EvalFlow::Event,
                }
            }
            IirInstView::ErrorWrap { conversion, value } => {
                let v = match self.eval_inst(unit, value, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                match conversion {
                    body_ir::ErrorConversion::Success => {
                        EvalFlow::Normal(EvalVal::ErrorOk(Box::new(v)))
                    }
                    _ => EvalFlow::Normal(EvalVal::ErrorErr),
                }
            }
            IirInstView::Match {
                value: scrutinee,
                arms,
                ..
            } => {
                let sv = match self.eval_inst(unit, scrutinee, locals, depth, is_root_unit) {
                    EvalFlow::Normal(v) => v,
                    other => return other,
                };
                let scrut_ty = unwrap_value_term(self.fcu, unit.tys[scrutinee.index()].core);
                for arm in &arms {
                    let saved = locals.clone();
                    match self.match_pattern(unit, arm.pattern, &sv, scrut_ty, locals) {
                        PatMatchRes::Matched => {
                            if arm.guard.is_some() {
                                match self.eval_inst(unit, arm.guard, locals, depth, is_root_unit) {
                                    EvalFlow::Normal(gv) if gv.as_bool() == Some(true) => {}
                                    EvalFlow::Normal(gv) if gv.as_bool() == Some(false) => {
                                        *locals = saved;
                                        continue;
                                    }
                                    other => return other,
                                }
                            }
                            return self.eval_inst(unit, arm.body, locals, depth, is_root_unit);
                        }
                        PatMatchRes::NoMatch => {
                            *locals = saved;
                        }
                        PatMatchRes::Event => return EvalFlow::Event,
                        PatMatchRes::Bail => return EvalFlow::Bail,
                    }
                }
                EvalFlow::Event
            }
            IirInstView::Intrinsic {
                variant, inputs, ..
            } => {
                let canon = self.fcu.pool.try_sym_str(SymId(variant)).unwrap_or("");
                let op_short = canon.rsplit('.').next().unwrap_or(canon);
                let mut args = Vec::with_capacity(inputs.len());
                for &inp in &inputs {
                    match self.eval_inst(unit, inp, locals, depth, is_root_unit) {
                        EvalFlow::Normal(v) => args.push(v),
                        other => return other,
                    }
                }
                self.eval_intrinsic(op_short, &args, ty)
            }
            IirInstView::CallDirect {
                callee_idx,
                args,
                env_args,
                ..
            } => {
                if !env_args.is_empty() {
                    self.had_side_effect = true;
                    return EvalFlow::Event;
                }
                if depth >= MAX_CALL_DEPTH {
                    return EvalFlow::Bail;
                }
                let mut arg_vals = Vec::with_capacity(args.len());
                for &a in &args {
                    match self.eval_inst(unit, a, locals, depth, is_root_unit) {
                        EvalFlow::Normal(v) => arg_vals.push(v),
                        other => return other,
                    }
                }
                let Some(callee_key) = unit.callees.get(callee_idx as usize) else {
                    return EvalFlow::Event;
                };
                let Some(u_idx) = lookup_unit_index(self.fcu, self.unit_by_key, *callee_key) else {
                    self.had_side_effect = true;
                    return EvalFlow::Event;
                };
                let callee_unit = &self.all_units[u_idx];
                let mut callee_locals = vec![EvalVal::Opaque; callee_unit.locals.len()];
                for (pi, p) in callee_unit.params.iter().enumerate() {
                    if let Some(av) = arg_vals.get(pi)
                        && p.local.index() < callee_locals.len()
                    {
                        callee_locals[p.local.index()] = av.clone();
                    }
                }
                match self.eval_inst(
                    callee_unit,
                    callee_unit.root,
                    &mut callee_locals,
                    depth + 1,
                    false,
                ) {
                    EvalFlow::Normal(v) | EvalFlow::ReturnVal(v) => EvalFlow::Normal(v),
                    other => other,
                }
            }
            IirInstView::WritePtr { .. }
            | IirInstView::BitWritePtr { .. }
            | IirInstView::AssignPlace { .. }
            | IirInstView::BitAssign { .. }
            | IirInstView::BitUpdate { .. }
            | IirInstView::CallIndirect { .. }
            | IirInstView::EffectRequest { .. }
            | IirInstView::EffectHandle { .. } => {
                self.had_side_effect = true;
                EvalFlow::Event
            }
            _ => EvalFlow::Event,
        }
    }

    fn eval_intrinsic(&mut self, op_short: &str, args: &[EvalVal], ret_ty: TermId) -> EvalFlow {
        match op_short {
            "ptr_addr" => match args.first() {
                Some(EvalVal::BasePtr(bid)) => EvalFlow::Normal(EvalVal::BaseAddr(*bid)),
                Some(EvalVal::Ptr { base_id, offset }) => EvalFlow::Normal(EvalVal::Addr {
                    base_id: *base_id,
                    offset: *offset,
                }),
                Some(EvalVal::PtrEnd { base_id }) => {
                    EvalFlow::Normal(EvalVal::AddrEnd { base_id: *base_id })
                }
                _ => EvalFlow::Event,
            },
            "raw_ptr" => match args.first() {
                Some(EvalVal::BaseAddr(bid)) => EvalFlow::Normal(EvalVal::BasePtr(*bid)),
                Some(EvalVal::Addr { base_id, offset }) => EvalFlow::Normal(EvalVal::Ptr {
                    base_id: *base_id,
                    offset: *offset,
                }),
                Some(EvalVal::AddrEnd { base_id }) => {
                    EvalFlow::Normal(EvalVal::PtrEnd { base_id: *base_id })
                }
                _ => EvalFlow::Event,
            },
            "read_unaligned" if matches!(self.feed, ByteFeed::SkipWord { .. }) => {
                let [EvalVal::Addr { base_id, offset: 0 }] = args else {
                    return EvalFlow::Bail;
                };
                if !matches!(self.feed, ByteFeed::SkipWord { full: true, .. })
                    || *base_id != self.primary_base_id
                    || self.int_width_signed(ret_ty) != Some((64, false))
                    || self.observed_base_id.is_some()
                {
                    return EvalFlow::Bail;
                }
                self.observed_base_id = Some(*base_id);
                EvalFlow::Normal(EvalVal::MaskedWord(u64::MAX))
            }
            "raw_read" | "ptr_read" | "read_unaligned" => {
                if !matches!(
                    self.fcu.pool.view(ret_ty),
                    TermData::Primitive(Primitive::U8)
                ) {
                    return EvalFlow::Event;
                }
                match args.first() {
                    Some(EvalVal::Addr { base_id, offset })
                    | Some(EvalVal::Ptr { base_id, offset }) => {
                        self.read_buffer_byte(*base_id, *offset)
                    }
                    _ => EvalFlow::Event,
                }
            }
            "wrapping_add" | "add" if args.len() == 2 => self.eval_int_binop(
                IntegerOp::WrappingAdd,
                args[0].clone(),
                args[1].clone(),
                ret_ty,
            ),
            "wrapping_sub" | "sub" if args.len() == 2 => self.eval_int_binop(
                IntegerOp::WrappingSubtract,
                args[0].clone(),
                args[1].clone(),
                ret_ty,
            ),
            "wrapping_mul" | "mul" if args.len() == 2 => self.eval_int_binop(
                IntegerOp::WrappingMultiply,
                args[0].clone(),
                args[1].clone(),
                ret_ty,
            ),
            "bit_and" | "and" | "bit_or" | "or" | "bit_xor" | "xor" | "sub_sat"
            | "saturating_sub" | "add_sat" | "saturating_add"
                if args.len() == 2 =>
            {
                match (&args[0], &args[1]) {
                    (
                        EvalVal::Int {
                            bits: a,
                            width,
                            signed,
                        },
                        EvalVal::Int { bits: b, .. },
                    ) => {
                        let (rw, rs) = self.int_width_signed(ret_ty).unwrap_or((*width, *signed));
                        let am = mask_width(*a, rw);
                        let bm = mask_width(*b, rw);
                        let res = match op_short {
                            "bit_and" | "and" => am & bm,
                            "bit_or" | "or" => am | bm,
                            "bit_xor" | "xor" => am ^ bm,
                            "sub_sat" | "saturating_sub" | "add_sat" | "saturating_add" if rs => {
                                if !(1..=128).contains(&rw) {
                                    return EvalFlow::Bail;
                                }
                                let left = sign_extend(am, rw);
                                let right = sign_extend(bm, rw);
                                let value = if matches!(op_short, "add_sat" | "saturating_add") {
                                    left.saturating_add(right)
                                } else {
                                    left.saturating_sub(right)
                                };
                                // Saturate at i128 first, then clamp to the actual
                                // lane width before restoring the raw bit pattern.
                                let max = (mask_width(u128::MAX, rw) >> 1) as i128;
                                value.clamp(!max, max) as u128
                            }
                            "sub_sat" | "saturating_sub" => am.saturating_sub(bm),
                            "add_sat" | "saturating_add" => {
                                am.saturating_add(bm).min(mask_width(u128::MAX, rw))
                            }
                            _ => unreachable!(),
                        };
                        EvalFlow::Normal(EvalVal::Int {
                            bits: mask_width(res, rw),
                            width: rw,
                            signed: rs,
                        })
                    }
                    _ => EvalFlow::Event,
                }
            }
            "integer_representation" if args.len() == 1 => {
                self.eval_unary_conv(UnaryConvOp::IntegerRepresentation, args[0].clone(), ret_ty)
            }
            "try_integer_convert" if args.len() == 1 => {
                self.eval_unary_conv(UnaryConvOp::TryIntegerConvert, args[0].clone(), ret_ty)
            }
            "bitreverse" | "bit_reverse" if args.len() == 1 => match &args[0] {
                EvalVal::Int {
                    bits,
                    width,
                    signed,
                } => {
                    let (rw, rs) = self.int_width_signed(ret_ty).unwrap_or((*width, *signed));
                    let rev = if rw == 0 {
                        0
                    } else if rw >= 128 {
                        bits.reverse_bits()
                    } else {
                        bits.reverse_bits() >> (128 - rw)
                    };
                    EvalFlow::Normal(EvalVal::Int {
                        bits: mask_width(rev, rw),
                        width: rw,
                        signed: rs,
                    })
                }
                _ => EvalFlow::Event,
            },
            _ => {
                self.had_side_effect = true;
                EvalFlow::Event
            }
        }
    }

    fn eval_int_binop(
        &mut self,
        op: IntegerOp,
        lv: EvalVal,
        rv: EvalVal,
        ret_ty: TermId,
    ) -> EvalFlow {
        if let Some(cmp_op) = integer_op_as_cmp(op) {
            return self.eval_scalar_cmp(cmp_op, lv, rv);
        }
        use IntegerOp::{Add, Multiply, Subtract, WrappingAdd, WrappingMultiply, WrappingSubtract};
        match (op, lv, rv) {
            (Add | WrappingAdd, EvalVal::BaseAddr(base_id), EvalVal::Index(offset))
            | (Add | WrappingAdd, EvalVal::Index(offset), EvalVal::BaseAddr(base_id)) => {
                EvalFlow::Normal(EvalVal::Addr { base_id, offset })
            }
            (Add | WrappingAdd, EvalVal::BaseAddr(base_id), EvalVal::Int { bits, .. })
                if self.index_is_zero && bits <= 16 =>
            {
                EvalFlow::Normal(EvalVal::Addr {
                    base_id,
                    offset: bits as i64,
                })
            }
            (Add | WrappingAdd, EvalVal::Index(d), EvalVal::Int { bits, .. })
            | (Add | WrappingAdd, EvalVal::Int { bits, .. }, EvalVal::Index(d))
                if bits <= 16 && d + bits as i64 <= 16 =>
            {
                let delta = d + bits as i64;
                self.required_rem = self.required_rem.max(delta as u128);
                EvalFlow::Normal(EvalVal::Index(delta))
            }
            (
                Multiply | WrappingMultiply,
                idx @ EvalVal::Index(_),
                EvalVal::Int { bits: 1, .. },
            )
            | (
                Multiply | WrappingMultiply,
                EvalVal::Int { bits: 1, .. },
                idx @ EvalVal::Index(_),
            ) => EvalFlow::Normal(idx),
            (Subtract | WrappingSubtract, EvalVal::Int { bits, .. }, EvalVal::Index(_)) => {
                let max = mask_width(u128::MAX, self.fcu.target_pointer_bits);
                match bits.checked_sub(max) {
                    Some(min) => EvalFlow::Normal(EvalVal::Range(min, bits)),
                    None => EvalFlow::Event,
                }
            }
            (Subtract | WrappingSubtract, EvalVal::Length(None), EvalVal::Index(d)) => {
                EvalFlow::Normal(EvalVal::RemMinus(d))
            }
            (Add | WrappingAdd, EvalVal::Addr { base_id, offset }, EvalVal::Int { bits, .. })
                if bits <= 16 && offset + bits as i64 <= 16 =>
            {
                EvalFlow::Normal(EvalVal::Addr {
                    base_id,
                    offset: offset + bits as i64,
                })
            }
            (
                IntegerOp::Subtract | IntegerOp::WrappingSubtract,
                EvalVal::AddrEnd { base_id: b1 },
                EvalVal::Addr {
                    base_id: b2,
                    offset,
                },
            ) if b1 == b2 => EvalFlow::Normal(EvalVal::RemMinus(offset)),
            (
                IntegerOp::Subtract | IntegerOp::WrappingSubtract,
                EvalVal::RemMinus(d),
                EvalVal::Int { bits, .. },
            ) if bits <= 64 && d + bits as i64 <= 64 => {
                let delta = d + bits as i64;
                self.required_rem = self.required_rem.max(delta as u128);
                EvalFlow::Normal(EvalVal::RemMinus(delta))
            }
            (
                _,
                EvalVal::Int {
                    bits: a,
                    width,
                    signed,
                },
                EvalVal::Int { bits: b, .. },
            ) => {
                let (rw, rs) = self.int_width_signed(ret_ty).unwrap_or((width, signed));
                let res = match op {
                    IntegerOp::Add | IntegerOp::WrappingAdd => a.wrapping_add(b),
                    IntegerOp::Subtract | IntegerOp::WrappingSubtract => a.wrapping_sub(b),
                    IntegerOp::Multiply | IntegerOp::WrappingMultiply => a.wrapping_mul(b),
                    _ => return EvalFlow::Event,
                };
                EvalFlow::Normal(EvalVal::Int {
                    bits: mask_width(res, rw),
                    width: rw,
                    signed: rs,
                })
            }
            _ => EvalFlow::Event,
        }
    }

    fn eval_unary_conv(&mut self, op: UnaryConvOp, v: EvalVal, dst_ty: TermId) -> EvalFlow {
        match op {
            UnaryConvOp::PrimitiveConvert
            | UnaryConvOp::BitConvert
            | UnaryConvOp::TakeBits
            | UnaryConvOp::NewtypeConvert
            | UnaryConvOp::Snapshot => {
                let Some((dst_w, dst_s)) = self.int_width_signed(dst_ty) else {
                    return match v {
                        EvalVal::BasePtr(_) | EvalVal::Ptr { .. } | EvalVal::PtrEnd { .. } => {
                            EvalFlow::Normal(v)
                        }
                        _ => EvalFlow::Normal(EvalVal::Opaque),
                    };
                };
                match v {
                    EvalVal::Int {
                        bits,
                        width,
                        signed,
                    } => EvalFlow::Normal(EvalVal::Int {
                        bits: if signed && op == UnaryConvOp::PrimitiveConvert && dst_w > width {
                            mask_width(sign_extend(bits, width) as u128, dst_w)
                        } else {
                            mask_width(bits, dst_w)
                        },
                        width: dst_w,
                        signed: dst_s,
                    }),
                    EvalVal::BaseAddr(_)
                    | EvalVal::Addr { .. }
                    | EvalVal::AddrEnd { .. }
                    | EvalVal::Index(_)
                    | EvalVal::Length(_)
                    | EvalVal::RemMinus(_)
                        if !dst_s && dst_w == self.fcu.target_pointer_bits =>
                    {
                        EvalFlow::Normal(v)
                    }
                    EvalVal::MaskedWord(_) if dst_w == 64 && !dst_s => EvalFlow::Normal(v),
                    // SymBits represents an unsigned concatenation. A symbolic signed
                    // cast needs a sign-bit split, so keep that path scalar.
                    EvalVal::SymByte { offset } if !dst_s && dst_w >= 8 => {
                        if dst_w == 8 {
                            EvalFlow::Normal(EvalVal::SymByte { offset })
                        } else {
                            EvalFlow::Normal(EvalVal::SymBits {
                                width: dst_w,
                                pieces: vec![SymBitPiece {
                                    byte_idx: offset,
                                    src_lo: 0,
                                    dst_lo: 0,
                                    width: 8,
                                }],
                            })
                        }
                    }
                    EvalVal::SymBits { width, pieces } if !dst_s && dst_w >= width => {
                        EvalFlow::Normal(EvalVal::SymBits {
                            width: dst_w,
                            pieces,
                        })
                    }
                    _ => EvalFlow::Event,
                }
            }
            // Raw representation preserves the source bit pattern, including for signed inputs.
            UnaryConvOp::IntegerRepresentation => match v {
                EvalVal::Int { bits, width, .. } => EvalFlow::Normal(EvalVal::Int {
                    bits: mask_width(bits, width),
                    width: 128,
                    signed: false,
                }),
                EvalVal::BaseAddr(_) | EvalVal::Addr { .. } | EvalVal::Index(_) => {
                    EvalFlow::Normal(v)
                }
                _ => EvalFlow::Event,
            },
            UnaryConvOp::TryIntegerConvert => {
                let TermData::Optional(inner_ty) = self.fcu.pool.view(dst_ty) else {
                    return EvalFlow::Event;
                };
                let Some((dst_w, dst_s)) = self.int_width_signed(inner_ty) else {
                    return EvalFlow::Event;
                };
                let converted = match v {
                    EvalVal::Int {
                        bits,
                        width,
                        signed,
                    } => {
                        let raw = if signed {
                            sign_extend(bits, width) as u128
                        } else {
                            mask_width(bits, width)
                        };
                        let out = mask_width(raw, dst_w);
                        let back = if dst_s {
                            sign_extend(out, dst_w) as u128
                        } else {
                            out
                        };
                        if back != raw
                            || (signed && (raw as i128) < 0) != (dst_s && (back as i128) < 0)
                        {
                            return EvalFlow::Normal(EvalVal::OptionalAbsent);
                        }
                        EvalVal::Int {
                            bits: out,
                            width: dst_w,
                            signed: dst_s,
                        }
                    }
                    EvalVal::Index(_) | EvalVal::BaseAddr(_) | EvalVal::Addr { .. }
                        if !dst_s && dst_w == self.fcu.target_pointer_bits =>
                    {
                        v
                    }
                    _ => return EvalFlow::Event,
                };
                EvalFlow::Normal(EvalVal::OptionalPresent(Box::new(converted)))
            }
            _ => EvalFlow::Event,
        }
    }

    /// Prove a comparison for every remaining length at or above a threshold.
    /// The caller must discharge this threshold against the consumed prefix.
    fn compare_remaining(&mut self, op: ScalarCmpOp, delta: i64, rhs: u128) -> EvalFlow {
        if let ByteFeed::SkipWord { full, .. } = self.feed {
            let (lo, hi) = if full {
                (8, mask_width(u128::MAX, self.fcu.target_pointer_bits))
            } else {
                (0, 7)
            };
            return if delta != 0 {
                EvalFlow::Bail
            } else if cmp_definitely_true(op, lo, hi, rhs) {
                bool_flow(true)
            } else if cmp_definitely_false(op, lo, hi, rhs) {
                bool_flow(false)
            } else {
                EvalFlow::Bail
            };
        }
        let strict = !matches!(op, ScalarCmpOp::Ge | ScalarCmpOp::Lt);
        let Some(bound) = rhs
            .checked_add(delta as u128)
            .and_then(|n| n.checked_add(u128::from(strict)))
        else {
            return EvalFlow::Event;
        };
        self.required_rem = self.required_rem.max(bound);
        bool_flow(matches!(
            op,
            ScalarCmpOp::Ge | ScalarCmpOp::Gt | ScalarCmpOp::Ne
        ))
    }

    fn compare_index(&mut self, op: ScalarCmpOp, delta: i64, rhs: u128) -> EvalFlow {
        let min = delta as u128;
        let max = mask_width(u128::MAX, self.fcu.target_pointer_bits);
        if cmp_definitely_true(op, min, max, rhs) {
            return bool_flow(true);
        }
        if cmp_definitely_false(op, min, max, rhs) {
            return bool_flow(false);
        }
        if rhs == min {
            self.tested_zero = true;
            return bool_flow(cmp_unsigned(op, min + u128::from(!self.index_is_zero), rhs));
        }
        EvalFlow::Event
    }

    fn compare_limit(&mut self, op: ScalarCmpOp, delta: i64, base: Option<u32>) -> EvalFlow {
        if let Some(bid) = base {
            // Only the observed slice is protected by min(loop limit, slice length).
            if self.observed_base_id.is_some_and(|prev| prev != bid) {
                return EvalFlow::Bail;
            }
            self.observed_base_id = Some(bid);
        }
        self.compare_remaining(flip_cmp(op), 0, delta as u128)
    }

    fn eval_scalar_cmp(&mut self, op: ScalarCmpOp, lv: EvalVal, rv: EvalVal) -> EvalFlow {
        match (lv, rv) {
            (
                EvalVal::MaskedWord(mask),
                EvalVal::Int {
                    bits: 0, width: 64, ..
                },
            )
            | (
                EvalVal::Int {
                    bits: 0, width: 64, ..
                },
                EvalVal::MaskedWord(mask),
            ) => {
                let ByteFeed::SkipWord { zero, tested, .. } = &mut self.feed else {
                    return EvalFlow::Bail;
                };
                if tested.replace(mask).is_some() {
                    return EvalFlow::Bail;
                }
                match op {
                    ScalarCmpOp::Eq => bool_flow(*zero),
                    ScalarCmpOp::Ne => bool_flow(!*zero),
                    _ => EvalFlow::Bail,
                }
            }
            (EvalVal::RemMinus(d), EvalVal::Int { bits, .. }) => {
                self.compare_remaining(op, d, bits)
            }
            (EvalVal::Int { bits, .. }, EvalVal::RemMinus(d)) => {
                self.compare_remaining(flip_cmp(op), d, bits)
            }
            (EvalVal::Index(d), EvalVal::Length(base)) => self.compare_limit(op, d, base),
            (EvalVal::Length(base), EvalVal::Index(d)) => self.compare_limit(flip_cmp(op), d, base),
            (EvalVal::Index(d), EvalVal::Int { bits, .. }) => self.compare_index(op, d, bits),
            (EvalVal::Int { bits, .. }, EvalVal::Index(d)) => {
                self.compare_index(flip_cmp(op), d, bits)
            }
            (EvalVal::BaseAddr(_) | EvalVal::Addr { .. }, rhs) => {
                let (lo, hi) = match rhs {
                    EvalVal::Range(lo, hi) => (lo, hi),
                    EvalVal::Int { bits, .. } => (bits, bits),
                    _ => return EvalFlow::Event,
                };
                let max = mask_width(u128::MAX, self.fcu.target_pointer_bits);
                if max < lo && lo <= hi {
                    bool_flow(cmp_unsigned(op, max, lo))
                } else {
                    EvalFlow::Event
                }
            }
            (
                EvalVal::Int {
                    bits: a,
                    width,
                    signed,
                },
                EvalVal::Int { bits: b, .. },
            ) => {
                let res = if signed {
                    cmp_signed(op, sign_extend(a, width), sign_extend(b, width))
                } else {
                    cmp_unsigned(op, mask_width(a, width), mask_width(b, width))
                };
                EvalFlow::Normal(EvalVal::Int {
                    bits: u128::from(res),
                    width: 1,
                    signed: false,
                })
            }
            (EvalVal::SymByte { offset }, EvalVal::Int { bits, .. }) => {
                let c = bits as u128;
                let true_set = byte_set_for_cmp(op, c, false);
                self.split_byte_domain(offset, true_set)
            }
            (EvalVal::Int { bits, .. }, EvalVal::SymByte { offset }) => {
                let c = bits as u128;
                let true_set = byte_set_for_cmp(op, c, true);
                self.split_byte_domain(offset, true_set)
            }
            (EvalVal::SymBits { width, pieces }, EvalVal::Int { bits, .. }) => {
                self.split_sym_bits_cmp(op, width, &pieces, bits, false)
            }
            (EvalVal::Int { bits, .. }, EvalVal::SymBits { width, pieces }) => {
                self.split_sym_bits_cmp(op, width, &pieces, bits, true)
            }
            _ => EvalFlow::Event,
        }
    }

    /// Splits symbolic byte domain `sym_domains[offset]` against predicate `true_set`.
    /// If all values in the current domain agree, returns that concrete bool directly;
    /// otherwise forks the false-branch domain into `pending_splits` and continues down the
    /// true branch with narrowed `sym_domains[offset] = cur ∩ true_set`.
    fn split_byte_domain(&mut self, offset: u8, true_set: ByteSet) -> EvalFlow {
        let cur = self.sym_domains[offset as usize];
        let t = cur.intersect(true_set);
        let f = cur.intersect(true_set.complement());
        if t.is_empty() {
            return EvalFlow::Normal(EvalVal::Int {
                bits: 0,
                width: 1,
                signed: false,
            });
        }
        if f.is_empty() {
            return EvalFlow::Normal(EvalVal::Int {
                bits: 1,
                width: 1,
                signed: false,
            });
        }
        let Some(ref mut splits) = self.pending_splits else {
            return EvalFlow::Bail;
        };
        let mut false_dom = self.sym_domains;
        false_dom[offset as usize] = f;
        splits.push(false_dom);
        self.sym_domains[offset as usize] = t;
        EvalFlow::Normal(EvalVal::Int {
            bits: 1,
            width: 1,
            signed: false,
        })
    }

    /// Exact lexicographic interval split for `SymBits <op> const` (used e.g. for UTF-8
    /// `cp < 0x800`, `cp < 0x10000`, `cp > 0x10FFFF` over `(xs ++ ys ++ zs)`!).
    fn split_sym_bits_cmp(
        &mut self,
        op: ScalarCmpOp,
        _width: u32,
        pieces: &[SymBitPiece],
        rhs: u128,
        flipped: bool,
    ) -> EvalFlow {
        let eff_op = if flipped { flip_cmp(op) } else { op };
        // Compute exact min/max value of `SymBits` under current `sym_domains` (assuming disjoint
        // pieces from distinct byte indices — verify disjointness first!).
        let Some((min_v, max_v, ordered_bytes)) = sym_bits_min_max(pieces, &self.sym_domains)
        else {
            return EvalFlow::Bail;
        };
        if cmp_definitely_true(eff_op, min_v, max_v, rhs) {
            return EvalFlow::Normal(EvalVal::Int {
                bits: 1,
                width: 1,
                signed: false,
            });
        }
        if cmp_definitely_false(eff_op, min_v, max_v, rhs) {
            return EvalFlow::Normal(EvalVal::Int {
                bits: 0,
                width: 1,
                signed: false,
            });
        }

        // Split on the most-significant byte `msb_byte` participating in `pieces`!
        let msb_byte = ordered_bytes[0];
        let cur_dom = self.sym_domains[msb_byte as usize];
        let mut def_true = ByteSet::empty();
        let mut def_false = ByteSet::empty();
        let mut ambiguous: Vec<u8> = Vec::new();
        for b in cur_dom.iter() {
            let mut probe_dom = self.sym_domains;
            probe_dom[msb_byte as usize] = ByteSet::singleton(b);
            let Some((lo, hi, _)) = sym_bits_min_max(pieces, &probe_dom) else {
                return EvalFlow::Bail;
            };
            if cmp_definitely_true(eff_op, lo, hi, rhs) {
                def_true.insert(b);
            } else if cmp_definitely_false(eff_op, lo, hi, rhs) {
                def_false.insert(b);
            } else {
                ambiguous.push(b);
            }
        }

        let Some(ref mut splits) = self.pending_splits else {
            return EvalFlow::Bail;
        };
        // Push each ambiguous single byte (e.g. `0xE0`, `0xED`, `0xF0`, `0xF4`) and the bulk
        // `def_false` set onto `pending_splits`, and continue down `def_true` (or first ambiguous).
        if !def_true.is_empty() {
            if !def_false.is_empty() {
                let mut d = self.sym_domains;
                d[msb_byte as usize] = def_false;
                splits.push(d);
            }
            for b in ambiguous {
                let mut d = self.sym_domains;
                d[msb_byte as usize] = ByteSet::singleton(b);
                splits.push(d);
            }
            self.sym_domains[msb_byte as usize] = def_true;
            EvalFlow::Normal(EvalVal::Int {
                bits: 1,
                width: 1,
                signed: false,
            })
        } else if !def_false.is_empty() {
            for b in ambiguous {
                let mut d = self.sym_domains;
                d[msb_byte as usize] = ByteSet::singleton(b);
                splits.push(d);
            }
            self.sym_domains[msb_byte as usize] = def_false;
            EvalFlow::Normal(EvalVal::Int {
                bits: 0,
                width: 1,
                signed: false,
            })
        } else if let Some(&first_b) = ambiguous.first() {
            for &b in &ambiguous[1..] {
                let mut d = self.sym_domains;
                d[msb_byte as usize] = ByteSet::singleton(b);
                splits.push(d);
            }
            self.sym_domains[msb_byte as usize] = ByteSet::singleton(first_b);
            // Re-evaluate now that `msb_byte` is pinned to a single concrete value!
            self.split_sym_bits_cmp(op, _width, pieces, rhs, flipped)
        } else {
            EvalFlow::Bail
        }
    }

    fn match_pattern(
        &mut self,
        unit: &IirUnit,
        pat: PatId,
        val: &EvalVal,
        scrut_ty: TermId,
        locals: &mut Vec<EvalVal>,
    ) -> PatMatchRes {
        let pview = unit.patterns.view(pat);
        match pview {
            PatView::Wild | PatView::Unit => PatMatchRes::Matched,
            PatView::Binding { local, inner } | PatView::Observe { local, inner } => {
                if inner.is_some() {
                    let sub = self.match_pattern(unit, inner, val, scrut_ty, locals);
                    if !matches!(sub, PatMatchRes::Matched) {
                        return sub;
                    }
                }
                if local.index() >= locals.len() {
                    locals.resize(local.index() + 1, EvalVal::Opaque);
                }
                locals[local.index()] = val.clone();
                PatMatchRes::Matched
            }
            PatView::OptionalAbsent => match val {
                EvalVal::OptionalAbsent => PatMatchRes::Matched,
                EvalVal::OptionalPresent(_) => PatMatchRes::NoMatch,
                _ => PatMatchRes::Event,
            },
            PatView::OptionalPresent(inner) => match val {
                EvalVal::OptionalPresent(v) => {
                    let inner_ty = match self.fcu.pool.view(scrut_ty) {
                        TermData::Optional(it) => it,
                        _ => scrut_ty,
                    };
                    self.match_pattern(unit, inner, v, inner_ty, locals)
                }
                EvalVal::OptionalAbsent => PatMatchRes::NoMatch,
                _ => PatMatchRes::Event,
            },
            PatView::ErrorResult { label, inner } => match val {
                EvalVal::ErrorOk(v) => {
                    if label.is_none() {
                        if inner.is_some() {
                            self.match_pattern(unit, inner, v, scrut_ty, locals)
                        } else {
                            PatMatchRes::Matched
                        }
                    } else {
                        PatMatchRes::NoMatch
                    }
                }
                EvalVal::ErrorErr => {
                    if label.is_some() {
                        PatMatchRes::Matched
                    } else {
                        PatMatchRes::NoMatch
                    }
                }
                _ => PatMatchRes::Event,
            },
            PatView::Tuple(pats) => {
                let EvalVal::Tuple(vals) = val else {
                    return PatMatchRes::Event;
                };
                if pats.len() != vals.len() {
                    return PatMatchRes::NoMatch;
                }
                for (i, sp) in pats.iter().enumerate() {
                    let sub = self.match_pattern(unit, sp, &vals[i], TermId::ANY_TYPE, locals);
                    if !matches!(sub, PatMatchRes::Matched) {
                        return sub;
                    }
                }
                PatMatchRes::Matched
            }
            PatView::Or(pats) => {
                for sp in pats.iter() {
                    let saved = locals.clone();
                    match self.match_pattern(unit, sp, val, scrut_ty, locals) {
                        PatMatchRes::Matched => return PatMatchRes::Matched,
                        PatMatchRes::NoMatch => {
                            *locals = saved;
                        }
                        other => return other,
                    }
                }
                PatMatchRes::NoMatch
            }
            PatView::LitInline(lit) => {
                let target = match lit {
                    PatInlineLit::Bool(b) => u128::from(b),
                    PatInlineLit::Char(c) => c as u128,
                    PatInlineLit::U32(v) => v as u128,
                    PatInlineLit::I32(v) => v as i128 as u128,
                    _ => return PatMatchRes::Event,
                };
                match val {
                    EvalVal::Int { bits, width, .. } => {
                        if mask_width(*bits, *width) == mask_width(target, *width) {
                            PatMatchRes::Matched
                        } else {
                            PatMatchRes::NoMatch
                        }
                    }
                    EvalVal::SymByte { offset } => {
                        let set = if target < 256 {
                            ByteSet::singleton(target as u8)
                        } else {
                            ByteSet::empty()
                        };
                        match self.split_byte_domain(*offset, set) {
                            EvalFlow::Normal(v) if v.as_bool() == Some(true) => {
                                PatMatchRes::Matched
                            }
                            EvalFlow::Normal(_) => PatMatchRes::NoMatch,
                            _ => PatMatchRes::Bail,
                        }
                    }
                    _ => PatMatchRes::Event,
                }
            }
            PatView::LitTerm(t) => {
                let target = match self.fcu.pool.view(t) {
                    TermData::ValBool(b) => u128::from(b),
                    TermData::ValInt(bi) => match bigint_to_u128(&bi) {
                        Some(v) => v,
                        None => return PatMatchRes::Event,
                    },
                    TermData::ValBitVec(bv) if bv.width <= 128 => {
                        let mut acc = 0u128;
                        for (wi, &w32) in bv.words.iter().take(4).enumerate() {
                            acc |= (w32 as u128) << (wi * 32);
                        }
                        acc
                    }
                    _ => return PatMatchRes::Event,
                };
                match val {
                    EvalVal::Int { bits, width, .. } => {
                        if mask_width(*bits, *width) == mask_width(target, *width) {
                            PatMatchRes::Matched
                        } else {
                            PatMatchRes::NoMatch
                        }
                    }
                    EvalVal::SymByte { offset } => {
                        let set = if target < 256 {
                            ByteSet::singleton(target as u8)
                        } else {
                            ByteSet::empty()
                        };
                        match self.split_byte_domain(*offset, set) {
                            EvalFlow::Normal(v) if v.as_bool() == Some(true) => {
                                PatMatchRes::Matched
                            }
                            EvalFlow::Normal(_) => PatMatchRes::NoMatch,
                            _ => PatMatchRes::Bail,
                        }
                    }
                    _ => PatMatchRes::Event,
                }
            }
            PatView::VariantUnit { declaration, index } => {
                self.match_variant_pattern(unit, declaration, index, &[], val, locals)
            }
            PatView::Variant {
                declaration,
                index,
                fields,
            } => {
                let fvec: Vec<PatId> = fields.iter().collect();
                self.match_variant_pattern(unit, declaration, index, &fvec, val, locals)
            }
            _ => PatMatchRes::Event,
        }
    }

    fn match_variant_pattern(
        &mut self,
        unit: &IirUnit,
        decl: DeclId,
        index: u32,
        field_pats: &[PatId],
        val: &EvalVal,
        locals: &mut Vec<EvalVal>,
    ) -> PatMatchRes {
        if let Some(pe) = self.fcu.pattern_enums.read().get(&decl).cloned()
            && let Some(vspec) = pe.variants.get(index as usize)
        {
            match val {
                EvalVal::Int { bits, .. } => {
                    if !vspec.matches_bits(*bits) {
                        return PatMatchRes::NoMatch;
                    }
                    for (fi, &sp) in field_pats.iter().enumerate() {
                        if let Some(fspec) = vspec.fields.get(fi) {
                            let fv = EvalVal::Int {
                                bits: mask_width(*bits >> fspec.bit_start, fspec.bit_width),
                                width: fspec.bit_width,
                                signed: false,
                            };
                            let sub = self.match_pattern(unit, sp, &fv, fspec.ty, locals);
                            if !matches!(sub, PatMatchRes::Matched) {
                                return sub;
                            }
                        }
                    }
                    return PatMatchRes::Matched;
                }
                EvalVal::SymByte { offset } if pe.bit_width == 8 => {
                    let mut mset = ByteSet::empty();
                    for b in 0..256u16 {
                        if vspec.matches_bits(b as u128) {
                            mset.insert(b as u8);
                        }
                    }
                    match self.split_byte_domain(*offset, mset) {
                        EvalFlow::Normal(v) if v.as_bool() == Some(true) => {}
                        EvalFlow::Normal(_) => return PatMatchRes::NoMatch,
                        _ => return PatMatchRes::Bail,
                    }
                    for (fi, &sp) in field_pats.iter().enumerate() {
                        if let Some(fspec) = vspec.fields.get(fi) {
                            let fv = EvalVal::SymBits {
                                width: fspec.bit_width,
                                pieces: vec![SymBitPiece {
                                    byte_idx: *offset,
                                    src_lo: fspec.bit_start as u8,
                                    dst_lo: 0,
                                    width: fspec.bit_width as u8,
                                }],
                            };
                            let sub = self.match_pattern(unit, sp, &fv, fspec.ty, locals);
                            if !matches!(sub, PatMatchRes::Matched) {
                                return sub;
                            }
                        }
                    }
                    return PatMatchRes::Matched;
                }
                EvalVal::SymBits { width, pieces } if *width == pe.bit_width => {
                    // Handle e.g. `Utf16Unit.high_surrogate` (`0b110110...`) / `low_surrogate`
                    // on `cp'bitvec[0..16]`!
                    // A fixed-prefix mask `(val & mask) == bits` where `mask` is contiguous MSB bits
                    // is exact range `[bits ..= bits | !mask]`!
                    let full_mask = mask_width(u128::MAX, pe.bit_width);
                    let lo_bound = vspec.fixed_value;
                    let hi_bound = vspec.fixed_value | (full_mask & !vspec.fixed_mask);
                    // Verify `(x & fixed_mask) == fixed_bits` is a contiguous range `[lo_bound..=hi_bound]`.
                    let wild_bits = full_mask & !vspec.fixed_mask;
                    let is_contiguous_prefix = (wild_bits & wild_bits.wrapping_add(1)) == 0;
                    if !is_contiguous_prefix {
                        return PatMatchRes::Bail;
                    }
                    let ge_lo = match self.split_sym_bits_cmp(
                        ScalarCmpOp::Ge,
                        *width,
                        pieces,
                        lo_bound,
                        false,
                    ) {
                        EvalFlow::Normal(v) => v.as_bool() == Some(true),
                        _ => return PatMatchRes::Bail,
                    };
                    if !ge_lo {
                        return PatMatchRes::NoMatch;
                    }
                    let le_hi = match self.split_sym_bits_cmp(
                        ScalarCmpOp::Le,
                        *width,
                        pieces,
                        hi_bound,
                        false,
                    ) {
                        EvalFlow::Normal(v) => v.as_bool() == Some(true),
                        _ => return PatMatchRes::Bail,
                    };
                    if !le_hi {
                        return PatMatchRes::NoMatch;
                    }
                    // Bind fields only if patterns actually need them (wildcards skip cleanly).
                    for (fi, &sp) in field_pats.iter().enumerate() {
                        if matches!(unit.patterns.view(sp), PatView::Wild) {
                            continue;
                        }
                        if let Some(fspec) = vspec.fields.get(fi) {
                            let mut sliced = Vec::new();
                            let start = fspec.bit_start;
                            let end = start + fspec.bit_width;
                            for p in pieces {
                                let p_lo = p.dst_lo as u32;
                                let p_hi = p_lo + p.width as u32;
                                let ov_lo = p_lo.max(start);
                                let ov_hi = p_hi.min(end);
                                if ov_lo < ov_hi {
                                    sliced.push(SymBitPiece {
                                        byte_idx: p.byte_idx,
                                        src_lo: p.src_lo + (ov_lo - p_lo) as u8,
                                        dst_lo: (ov_lo - start) as u8,
                                        width: (ov_hi - ov_lo) as u8,
                                    });
                                }
                            }
                            let fv = EvalVal::SymBits {
                                width: fspec.bit_width,
                                pieces: sliced,
                            };
                            let sub = self.match_pattern(unit, sp, &fv, fspec.ty, locals);
                            if !matches!(sub, PatMatchRes::Matched) {
                                return sub;
                            }
                        }
                    }
                    return PatMatchRes::Matched;
                }
                _ => return PatMatchRes::Event,
            }
        }

        // Standard enum variant match
        match val {
            EvalVal::EnumVariant {
                decl: vdecl,
                variant,
                fields,
            } if *vdecl == decl => {
                if *variant != index || fields.len() != field_pats.len() {
                    return PatMatchRes::NoMatch;
                }
                for (fi, &sp) in field_pats.iter().enumerate() {
                    let sub = self.match_pattern(unit, sp, &fields[fi], TermId::ANY_TYPE, locals);
                    if !matches!(sub, PatMatchRes::Matched) {
                        return sub;
                    }
                }
                PatMatchRes::Matched
            }
            _ => PatMatchRes::Event,
        }
    }
}

enum PatMatchRes {
    Matched,
    NoMatch,
    Event,
    Bail,
}

// ============================================================================
// Pure Bit / Interval Helpers
// ============================================================================

#[inline]
fn bigint_to_u128(bi: &semantic_pool::BigIntData) -> Option<u128> {
    let mut len = bi.limbs.len();
    while len > 0 && bi.limbs[len - 1] == 0 {
        len -= 1;
    }
    if len > 4 {
        return None;
    }
    let mut mag = 0u128;
    for (i, &w) in bi.limbs[..len].iter().enumerate() {
        mag |= (w as u128) << (i * 32);
    }
    if bi.negative {
        Some(mag.wrapping_neg())
    } else {
        Some(mag)
    }
}

#[inline]
fn mask_width(v: u128, w: u32) -> u128 {
    if w == 0 {
        0
    } else if w >= 128 {
        v
    } else {
        v & ((1u128 << w) - 1)
    }
}

#[inline]
fn sign_extend(v: u128, w: u32) -> i128 {
    if w == 0 {
        0
    } else if w >= 128 {
        v as i128
    } else {
        let sh = 128 - w;
        ((v << sh) as i128) >> sh
    }
}

#[inline]
fn integer_op_as_cmp(op: IntegerOp) -> Option<ScalarCmpOp> {
    match op {
        IntegerOp::Equal => Some(ScalarCmpOp::Eq),
        IntegerOp::NotEqual => Some(ScalarCmpOp::Ne),
        IntegerOp::Less => Some(ScalarCmpOp::Lt),
        IntegerOp::LessEqual => Some(ScalarCmpOp::Le),
        IntegerOp::Greater => Some(ScalarCmpOp::Gt),
        IntegerOp::GreaterEqual => Some(ScalarCmpOp::Ge),
        _ => None,
    }
}

#[inline]
fn cmp_unsigned(op: ScalarCmpOp, a: u128, b: u128) -> bool {
    match op {
        ScalarCmpOp::Eq => a == b,
        ScalarCmpOp::Ne => a != b,
        ScalarCmpOp::Lt => a < b,
        ScalarCmpOp::Le => a <= b,
        ScalarCmpOp::Gt => a > b,
        ScalarCmpOp::Ge => a >= b,
    }
}

#[inline]
fn cmp_signed(op: ScalarCmpOp, a: i128, b: i128) -> bool {
    match op {
        ScalarCmpOp::Eq => a == b,
        ScalarCmpOp::Ne => a != b,
        ScalarCmpOp::Lt => a < b,
        ScalarCmpOp::Le => a <= b,
        ScalarCmpOp::Gt => a > b,
        ScalarCmpOp::Ge => a >= b,
    }
}

#[inline]
fn flip_cmp(op: ScalarCmpOp) -> ScalarCmpOp {
    match op {
        ScalarCmpOp::Eq => ScalarCmpOp::Eq,
        ScalarCmpOp::Ne => ScalarCmpOp::Ne,
        ScalarCmpOp::Lt => ScalarCmpOp::Gt,
        ScalarCmpOp::Le => ScalarCmpOp::Ge,
        ScalarCmpOp::Gt => ScalarCmpOp::Lt,
        ScalarCmpOp::Ge => ScalarCmpOp::Le,
    }
}

fn byte_set_for_cmp(op: ScalarCmpOp, c: u128, flipped: bool) -> ByteSet {
    let eff = if flipped { flip_cmp(op) } else { op };
    let mut set = ByteSet::empty();
    for b in 0..256u16 {
        if cmp_unsigned(eff, b as u128, c) {
            set.insert(b as u8);
        }
    }
    set
}

fn cmp_definitely_true(op: ScalarCmpOp, min_v: u128, max_v: u128, rhs: u128) -> bool {
    match op {
        ScalarCmpOp::Eq => min_v == rhs && max_v == rhs,
        ScalarCmpOp::Ne => max_v < rhs || min_v > rhs,
        ScalarCmpOp::Lt => max_v < rhs,
        ScalarCmpOp::Le => max_v <= rhs,
        ScalarCmpOp::Gt => min_v > rhs,
        ScalarCmpOp::Ge => min_v >= rhs,
    }
}

fn cmp_definitely_false(op: ScalarCmpOp, min_v: u128, max_v: u128, rhs: u128) -> bool {
    match op {
        ScalarCmpOp::Eq => max_v < rhs || min_v > rhs,
        ScalarCmpOp::Ne => min_v == rhs && max_v == rhs,
        ScalarCmpOp::Lt => min_v >= rhs,
        ScalarCmpOp::Le => min_v > rhs,
        ScalarCmpOp::Gt => max_v <= rhs,
        ScalarCmpOp::Ge => max_v < rhs,
    }
}

/// Computes exact `(min_val, max_val, byte_indices_msb_first)` for a `SymBits` expression
/// whose pieces come from distinct byte indices `0..4`.
fn sym_bits_min_max(
    pieces: &[SymBitPiece],
    domains: &[ByteSet; 4],
) -> Option<(u128, u128, Vec<u8>)> {
    if pieces.is_empty() {
        return Some((0, 0, Vec::new()));
    }
    let mut seen_bytes = [false; 4];
    let mut sorted = pieces.to_vec();
    sorted.sort_by(|a, b| b.dst_lo.cmp(&a.dst_lo));
    let mut min_acc = 0u128;
    let mut max_acc = 0u128;
    let mut order = Vec::with_capacity(sorted.len());
    for p in &sorted {
        if p.byte_idx >= 4 || seen_bytes[p.byte_idx as usize] {
            return None;
        }
        seen_bytes[p.byte_idx as usize] = true;
        order.push(p.byte_idx);
        let dom = domains[p.byte_idx as usize];
        if dom.is_empty() {
            return None;
        }
        let mut p_min = u128::MAX;
        let mut p_max = 0u128;
        for b in dom.iter() {
            let v = mask_width((b as u128) >> p.src_lo, p.width as u32);
            if v < p_min {
                p_min = v;
            }
            if v > p_max {
                p_max = v;
            }
        }
        min_acc |= p_min << p.dst_lo;
        max_acc |= p_max << p.dst_lo;
    }
    Some((min_acc, max_acc, order))
}

// ============================================================================
// Loop Analysis + Mode 1 / Mode 2 Extraction + LLVM `<16 x i8>` Emission
// ============================================================================

/// Proven pure-break Mode 1 fast path metadata (every stop byte is a pure `break` with
/// zero side effects, enabling direct exit on SIMD hit, a compact scalar `< 16` tail,
/// and a 1-byte scalar fast peel for sparse-continue loops).
struct PureBreakFastPath {
    scalar_cont_plan: ByteClassifierPlan,
    max_cont_byte: Option<u8>,
    peel_sparse: bool,
}

/// Synthesized SIMD loop optimization plan.
enum SimdByteLoopPlan {
    /// Mode 1: Universal 16-byte SIMD first-event scanner.
    FirstEvent {
        cursor: CursorKind,
        stop_plan: ByteClassifierPlan,
        pure_break: Option<PureBreakFastPath>,
    },
    /// Mode 2a: Mechanically synthesized & product-proven 3-table 16-byte SIMD block validator
    /// (Proposal 0008 §3: `prev_hi[p>>4] & prev_lo[p&15] & curr_hi[x>>4]`).
    ThreeTable {
        cursor: CursorKind,
        validator: ThreeTableValidator,
    },
    /// Mode 2b: General bounded-history 16-byte SIMD block validator (`D_k == ∅`).
    BoundedHistory {
        cursor: CursorKind,
        validator: ParallelWindowValidator,
    },
}

enum BoundedHistoryDerived {
    ThreeTable(ThreeTableValidator),
    ParallelWindow(ParallelWindowValidator),
}

impl<'a, S: LlvmBuilderSink> IirToLlvmEmitter<'a, S> {
    fn scan_simd_enabled(&self) -> bool {
        if !self.bitvec_opt_config.enabled || !self.bitvec_opt_config.enable_scan_simd {
            return false;
        }
        if let Some(b) = self.bitvec_opt_config.budget_override
            && b.max_steps == 0
        {
            return false;
        }
        if self.bitvec_opt_config.profile_override == Some(bitvec_opt::TargetProfile::Generic) {
            return false;
        }
        let explicitly_disabled = |feat: &str| {
            self.fcu
                .target_features
                .iter()
                .any(|(name, enabled)| name == feat && !enabled)
        };
        if explicitly_disabled("simd_scan") {
            return false;
        }
        match self.fcu.target_arch.as_str() {
            "x86_64" => !explicitly_disabled("sse2"),
            "aarch64" => !explicitly_disabled("neon"),
            _ => false,
        }
    }

    /// Attempts to mechanically lift `IirInstView::Loop { label, body }` into either a
    /// verified `<16 x i8>` bounded-history block validator (Mode 2) or a verified `<16 x i8>`
    /// first-event byte scanner (Mode 1). Returns `Ok(None)` to emit the original scalar loop.
    pub(super) fn try_emit_simd_byte_scan_loop(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        loop_id: IirId,
        label: LocalIdx,
        body: IirId,
        inst_ty: LlvmTypeId,
    ) -> Result<Option<LlvmValId>, EmitError> {
        if !self.scan_simd_enabled() || ctx.skip_scan_loop_id == Some(loop_id) {
            return Ok(None);
        }

        let Some(plan) = self.analyze_simd_byte_loop(ctx, label, body) else {
            return Ok(None);
        };

        match plan {
            SimdByteLoopPlan::FirstEvent {
                cursor,
                stop_plan,
                pure_break,
            } => {
                let res = self.emit_first_event_simd_loop(
                    ctx,
                    label,
                    body,
                    inst_ty,
                    cursor,
                    &stop_plan,
                    pure_break.as_ref(),
                )?;
                Ok(Some(res))
            }
            SimdByteLoopPlan::ThreeTable { cursor, validator } => {
                let res = self.emit_three_table_simd_loop(
                    ctx, loop_id, label, body, inst_ty, cursor, &validator,
                )?;
                Ok(Some(res))
            }
            SimdByteLoopPlan::BoundedHistory { cursor, validator } => {
                let res = self.emit_bounded_history_simd_loop(
                    ctx, loop_id, label, body, inst_ty, cursor, &validator,
                )?;
                Ok(Some(res))
            }
        }
    }

    fn analyze_simd_byte_loop(
        &self,
        ctx: &FnEmitCtx<'_>,
        label: LocalIdx,
        body: IirId,
    ) -> Option<SimdByteLoopPlan> {
        let unit = ctx.unit;
        let parsed = self.parse_byte_cursor_loop(ctx, label, body)?;

        // Prepare initial local environment for probing.
        let (cursor_local, primary_base_id, init_locals, base_candidates) =
            self.build_probe_env(unit, parsed.cursor);

        // ── Step 1: Exhaustive 256-byte Mode 1 probe ─────────────────────────
        let mut continue_set = ByteSet::empty();
        let mut stop_set = ByteSet::empty();
        let mut saw_read_ahead = false;
        let mut observed_base: Option<u32> = None;
        let mut all_stops_pure_break = true;
        let mut stop_bases: Option<u32> = None;

        for b0 in 0..=255u8 {
            let mut eval = ScanIirEval {
                fcu: self.fcu,
                all_units: ctx.all_units,
                unit_by_key: ctx.unit_by_key,
                loop_label: label,
                cursor_local,
                primary_base_id,
                feed: ByteFeed::SingleByte { b0 },
                steps_left: MAX_PROBE_STEPS,
                cursor_offset: 0,
                cursor_assigned: false,
                mutated_other_local: false,
                had_side_effect: false,
                required_rem: 1,
                index_is_zero: false,
                tested_zero: false,
                observed_base_id: None,
                max_read_offset: None,
                sym_domains: [ByteSet::full(); 4],
                pending_splits: None,
            };
            let flow = eval.probe(unit, &parsed, &init_locals);
            match flow {
                EvalFlow::Bail => return None,
                EvalFlow::ReadAhead => {
                    saw_read_ahead = true;
                    all_stops_pure_break = false;
                    stop_set.insert(b0);
                }
                EvalFlow::Normal(_) | EvalFlow::ContinueLoop => {
                    if !eval.had_side_effect
                        && !eval.mutated_other_local
                        && eval.cursor_assigned
                        && eval.required_rem <= 1
                        && eval.cursor_offset == 1
                        && eval.max_read_offset == Some(0)
                    {
                        if let Some(bid) = eval.observed_base_id {
                            if let Some(prev) = observed_base {
                                if prev != bid {
                                    return None;
                                }
                            } else {
                                observed_base = Some(bid);
                            }
                            continue_set.insert(b0);
                        } else {
                            return None;
                        }
                    } else {
                        all_stops_pure_break = false;
                        stop_set.insert(b0);
                    }
                }
                EvalFlow::BreakLoop => {
                    if eval.had_side_effect
                        || eval.mutated_other_local
                        || eval.cursor_assigned
                        || eval.required_rem > 1
                        || eval.max_read_offset != Some(0)
                    {
                        all_stops_pure_break = false;
                    } else if let Some(bid) = eval.observed_base_id {
                        if let Some(prev) = stop_bases {
                            if prev != bid {
                                all_stops_pure_break = false;
                            }
                        } else {
                            stop_bases = Some(bid);
                        }
                    } else {
                        all_stops_pure_break = false;
                    }
                    stop_set.insert(b0);
                }
                EvalFlow::Event | EvalFlow::ReturnVal(_) => {
                    all_stops_pure_break = false;
                    stop_set.insert(b0);
                }
            }
        }

        // Resolve actual buffer base for IndexCursor if we probed multiple candidates.
        let resolved_cursor = match parsed.cursor {
            CursorKind::Pointer { cursor, end } => {
                if observed_base != Some(primary_base_id) {
                    return None;
                }
                CursorKind::Pointer { cursor, end }
            }
            CursorKind::Index { cursor, len, .. } => {
                let bid = observed_base?;
                let (&base_loc, &(_, is_slice)) =
                    base_candidates.iter().find(|&(_, &(id, _))| id == bid)?;
                CursorKind::Index {
                    cursor,
                    len,
                    base: if is_slice {
                        BufferBase::SliceLocal(base_loc)
                    } else {
                        BufferBase::PtrLocal(base_loc)
                    },
                }
            }
        };

        let allow_lut = self.sink.supports_vec_u8_lut16()
            && self.bitvec_opt_config.profile_override != Some(bitvec_opt::TargetProfile::Generic);

        // ── Step 2: If multi-byte lookahead occurred, try Mode 2 (Bounded-History DFA) ──
        if saw_read_ahead
            && let Some(derived) =
                self.try_derive_bounded_history_validator(ctx, &parsed, resolved_cursor, allow_lut)
        {
            return Some(match derived {
                BoundedHistoryDerived::ThreeTable(validator) => SimdByteLoopPlan::ThreeTable {
                    cursor: resolved_cursor,
                    validator,
                },
                BoundedHistoryDerived::ParallelWindow(validator) => {
                    SimdByteLoopPlan::BoundedHistory {
                        cursor: resolved_cursor,
                        validator,
                    }
                }
            });
        }

        // ── Step 3: Mode 1 First-Event Scan ──────────────────────────────────
        // If there was an unverified inner skip loop, don't emit Mode 1 over it!
        if parsed.inner_skip_loop_idx.is_some() {
            return None;
        }
        if continue_set.is_empty() || stop_set.is_empty() {
            return None;
        }
        let stop_plan = synthesize_byte_classifier(stop_set, allow_lut);
        if !stop_plan.verify_exhaustive(stop_set) || stop_plan.vector_op_cost() > 12 {
            return None;
        }

        let pure_break = if all_stops_pure_break && stop_bases == observed_base {
            let scalar_cont_plan = synthesize_byte_classifier(continue_set, false);
            if scalar_cont_plan.verify_exhaustive(continue_set)
                && scalar_cont_plan.vector_op_cost() <= 10
            {
                let max_cont_byte = continue_set.iter().last().filter(|&m| m < 255);
                Some(PureBreakFastPath {
                    scalar_cont_plan,
                    max_cont_byte,
                    peel_sparse: continue_set.count() <= 64,
                })
            } else {
                None
            }
        } else {
            None
        };

        Some(SimdByteLoopPlan::FirstEvent {
            cursor: resolved_cursor,
            stop_plan,
            pure_break,
        })
    }

    /// Runs interval-splitting symbolic execution over `b_0..b_3` to extract exact
    /// [`PrefixRule`]s, minimizes the DFA, derives `D_0 -> ... -> D_k == ∅`, and
    /// synthesizes + exhaustively verifies either a [`ThreeTableValidator`] (when
    /// hardware 16-byte SIMD lookup is supported and the product proof succeeds) or
    /// a general [`ParallelWindowValidator`].
    fn try_derive_bounded_history_validator(
        &self,
        ctx: &FnEmitCtx<'_>,
        parsed: &ParsedByteLoop,
        cursor: CursorKind,
        allow_lut: bool,
    ) -> Option<BoundedHistoryDerived> {
        let unit = ctx.unit;
        let (cursor_local, primary_base_id, init_locals, _) = self.build_probe_env(unit, cursor);

        let mut worklist: Vec<[ByteSet; 4]> = vec![[ByteSet::full(); 4]];
        let mut rules: Vec<PrefixRule> = Vec::new();
        let mut paths_explored = 0usize;

        while let Some(dom) = worklist.pop() {
            paths_explored += 1;
            if paths_explored > MAX_SYMBOLIC_PATHS {
                return None;
            }
            let mut eval = ScanIirEval {
                fcu: self.fcu,
                all_units: ctx.all_units,
                unit_by_key: ctx.unit_by_key,
                loop_label: parsed.label,
                cursor_local,
                primary_base_id,
                feed: ByteFeed::Symbolic,
                steps_left: MAX_PROBE_STEPS,
                cursor_offset: 0,
                cursor_assigned: false,
                mutated_other_local: false,
                had_side_effect: false,
                required_rem: 1,
                index_is_zero: false,
                tested_zero: false,
                observed_base_id: None,
                max_read_offset: None,
                sym_domains: dom,
                pending_splits: Some(Vec::new()),
            };
            let flow = eval.probe(unit, parsed, &init_locals);
            if let Some(splits) = eval.pending_splits.take() {
                if worklist.len() + splits.len() > MAX_SYMBOLIC_PATHS {
                    return None;
                }
                worklist.extend(splits);
            }
            match flow {
                EvalFlow::Normal(_) | EvalFlow::ContinueLoop => {
                    if eval.had_side_effect
                        || eval.mutated_other_local
                        || !eval.cursor_assigned
                        || !(1..=4).contains(&eval.cursor_offset)
                        || eval.observed_base_id != Some(primary_base_id)
                    {
                        return None;
                    }
                    let step = eval.cursor_offset as usize;
                    // Every byte read on this accepting path must lie strictly within `0..step`.
                    if eval.required_rem > step as u128
                        || eval.max_read_offset.is_some_and(|m| m as usize >= step)
                    {
                        return None;
                    }
                    rules.push(PrefixRule::new(eval.sym_domains[..step].to_vec()));
                }
                EvalFlow::BreakLoop | EvalFlow::Event => {
                    // Rejecting / exiting path — must not have mutated external state before exiting!
                    if eval.had_side_effect || eval.mutated_other_local {
                        return None;
                    }
                }
                EvalFlow::ReturnVal(_) | EvalFlow::ReadAhead | EvalFlow::Bail => {
                    return None;
                }
            }
        }

        if rules.is_empty() {
            return None;
        }
        let dfa = ByteDfa::from_prefix_rules(&rules).ok()?;
        let min_dfa = dfa.minimize();

        // If the original loop had an inner skip loop (e.g. 8-byte ASCII fast-skip in
        // `validate_utf8_raw`), verify that the inner loop ONLY skips bytes in `min_dfa.self_loop_set`!
        if let Some(skip_idx) = parsed.inner_skip_loop_idx
            && !self.verify_inner_self_loop_skip(
                ctx,
                parsed.body_stmts[skip_idx],
                cursor,
                min_dfa.self_loop_set,
            )
        {
            return None;
        }

        let BoundedHistoryResult::Bounded(proof) = min_dfa.derive_bounded_history(4) else {
            return None;
        };
        if proof.history_len == 0 {
            return None;
        }
        if allow_lut && let Some(three) = ThreeTableValidator::synthesize_from_dfa(&min_dfa) {
            return Some(BoundedHistoryDerived::ThreeTable(three));
        }
        let validator = ParallelWindowValidator::synthesize(&min_dfa, &proof, false)?;
        if !validator.verify_against_dfa(&min_dfa) {
            return None;
        }
        Some(BoundedHistoryDerived::ParallelWindow(validator))
    }

    /// Verifies that an inner `Loop` inside a validator (such as `validate_utf8_raw`'s
    /// 8-byte `(word & 0x8080808080808080) != 0` ASCII pre-skip) ONLY advances the cursor
    /// by a multiple of bytes that are all members of `self_loop_set` (`00..7F`) with zero
    /// other side effects.
    fn verify_inner_self_loop_skip(
        &self,
        ctx: &FnEmitCtx<'_>,
        stmt_id: IirId,
        cursor: CursorKind,
        self_loop_set: ByteSet,
    ) -> bool {
        let unit = ctx.unit;
        let inner = match unit.inst_view(stmt_id) {
            Some(IirInstView::Discard(e)) => e,
            _ => stmt_id,
        };
        let Some(IirInstView::Loop { label, body }) = unit.inst_view(inner) else {
            return false;
        };
        if !matches!(
            cursor,
            CursorKind::Index {
                base: BufferBase::PtrLocal(_),
                ..
            }
        ) {
            return false;
        }
        let (cursor_local, primary_base_id, mut init, _) = self.build_probe_env(unit, cursor);
        // Partition all inputs into a short tail and the two possible outcomes
        // of testing the current word. No concrete word or length is sampled.
        for (full, zero) in [(false, false), (true, false), (true, true)] {
            let mut eval = ScanIirEval {
                fcu: self.fcu,
                all_units: ctx.all_units,
                unit_by_key: ctx.unit_by_key,
                loop_label: label,
                cursor_local,
                primary_base_id,
                feed: ByteFeed::SkipWord {
                    full,
                    zero,
                    tested: None,
                },
                steps_left: MAX_PROBE_STEPS,
                cursor_offset: 0,
                cursor_assigned: false,
                mutated_other_local: false,
                had_side_effect: false,
                required_rem: 1,
                index_is_zero: false,
                tested_zero: false,
                observed_base_id: None,
                max_read_offset: None,
                sym_domains: [ByteSet::full(); 4],
                pending_splits: None,
            };
            if !full {
                // Recover invariant literal masks from immutable lets without
                // treating prior pointer loads or calls as constants.
                let mut opaque = vec![EvalVal::Opaque; unit.locals.len()];
                for (&local, &def) in &ctx.immutable_locals.pure_defs {
                    if matches!(init[local.index()], EvalVal::Opaque)
                        && let EvalFlow::Normal(v @ EvalVal::Int { width: 64, .. }) =
                            eval.eval_inst(unit, def, &mut opaque, 0, false)
                    {
                        init[local.index()] = v;
                    }
                }
            }
            let flow = eval.eval_inst(unit, body, &mut init.clone(), 0, true);
            if eval.had_side_effect
                || eval.mutated_other_local
                || eval.tested_zero
                || eval.required_rem > if full { 8 } else { 1 }
            {
                return false;
            }
            match flow {
                EvalFlow::BreakLoop if !eval.cursor_assigned => continue,
                EvalFlow::Normal(_) | EvalFlow::ContinueLoop
                    if full && zero && eval.cursor_assigned && eval.cursor_offset == 8 => {}
                _ => return false,
            }
            let ByteFeed::SkipWord {
                tested: Some(mask), ..
            } = eval.feed
            else {
                return false;
            };
            // Every lane admitted by the actual mask must be a DFA self-loop.
            // This implication is independent of the byte order of the word.
            for lane in mask.to_ne_bytes() {
                if (0..=u8::MAX).any(|b| b & lane == 0 && !self_loop_set.contains(b)) {
                    return false;
                }
            }
        }
        true
    }

    fn build_probe_env(
        &self,
        unit: &IirUnit,
        cursor: CursorKind,
    ) -> (
        LocalIdx,
        u32,
        Vec<EvalVal>,
        FxHashMap<LocalIdx, (u32, bool)>,
    ) {
        let mut init_locals = vec![EvalVal::Opaque; unit.locals.len()];
        let mut base_candidates = FxHashMap::default();
        match cursor {
            CursorKind::Pointer {
                cursor: c_loc,
                end: e_loc,
            } => {
                let bid = 1u32;
                init_locals[c_loc.index()] = EvalVal::Ptr {
                    base_id: bid,
                    offset: 0,
                };
                init_locals[e_loc.index()] = EvalVal::PtrEnd { base_id: bid };
                base_candidates.insert(c_loc, (bid, false));
                (c_loc, bid, init_locals, base_candidates)
            }
            CursorKind::Index {
                cursor: c_loc,
                len: l_loc,
                base,
            } => {
                init_locals[c_loc.index()] = EvalVal::Index(0);
                init_locals[l_loc.index()] = EvalVal::Length(None);
                // Populate all loop-invariant `*u8` and `Slice<u8>` locals with distinct base IDs.
                let mut primary_bid = 0u32;
                let mut next_bid = 1u32;
                for (li, lmeta) in unit.locals.iter().enumerate() {
                    let loc = LocalIdx(li as u32);
                    if loc == c_loc || loc == l_loc {
                        continue;
                    }
                    let lt = unwrap_value_term(self.fcu, lmeta.ty.core);
                    if self.is_byte_ptr_term(lt) {
                        let bid = next_bid;
                        next_bid += 1;
                        init_locals[li] = EvalVal::BasePtr(bid);
                        base_candidates.insert(loc, (bid, false));
                        if base == BufferBase::PtrLocal(loc) {
                            primary_bid = bid;
                        }
                    } else if self.is_byte_slice_term(lt) {
                        let bid = next_bid;
                        next_bid += 1;
                        init_locals[li] = EvalVal::Struct(vec![
                            EvalVal::BaseAddr(bid),
                            EvalVal::Length(Some(bid)),
                        ]);
                        base_candidates.insert(loc, (bid, true));
                        if base == BufferBase::SliceLocal(loc) {
                            primary_bid = bid;
                        }
                    }
                }
                (c_loc, primary_bid, init_locals, base_candidates)
            }
        }
    }

    pub(super) fn is_byte_ptr_term(&self, term: TermId) -> bool {
        let eff = unwrap_value_term(self.fcu, term);
        match self.fcu.pool.view(eff) {
            TermData::Pointer(inner) => {
                matches!(
                    self.fcu.pool.view(unwrap_value_term(self.fcu, inner)),
                    TermData::Primitive(Primitive::U8)
                )
            }
            _ => false,
        }
    }

    pub(super) fn is_byte_slice_term(&self, term: TermId) -> bool {
        let eff = unwrap_value_term(self.fcu, term);
        match self.fcu.pool.view(eff) {
            TermData::Nominal { decl, args } => {
                // Canonical builtin `Slice<u8>` check: require builtin package + exact
                // canonical path (`builtin.mem.slice.Slice`) + structural `{ usize, usize }`
                // two-field `(raw_addr, raw_len)` layout so no user-defined `struct Slice`
                // is ever misrouted.
                let is_builtin_slice = self
                    .fcu
                    .decls
                    .meta(decl)
                    .is_some_and(|m| crate::lower::is_builtin_package(self.fcu, m.pkg))
                    && matches!(
                        self.fcu.cold_meta.decl_path(decl).as_deref(),
                        Some("builtin.mem.slice.Slice" | "builtin.Slice")
                    );
                if !is_builtin_slice || args.len() != 1 {
                    return false;
                }
                if !matches!(
                    self.fcu.pool.view(unwrap_value_term(self.fcu, args[0])),
                    TermData::Primitive(Primitive::U8)
                ) {
                    return false;
                }
                let Some(hdr) = self.fcu.decls.nominals.get(decl.0) else {
                    return false;
                };
                let words = self.fcu.pool.extra_slice(hdr.fields);
                if words.len() != 4 {
                    return false;
                }
                let f0 = TermId(words[1]);
                let f1 = TermId(words[3]);
                let f0_is_addr = matches!(
                    self.fcu.pool.view(f0),
                    TermData::Primitive(Primitive::Usize)
                );
                let f1_is_usize = matches!(
                    self.fcu.pool.view(f1),
                    TermData::Primitive(Primitive::Usize)
                );
                f0_is_addr && f1_is_usize
            }
            _ => false,
        }
    }

    fn is_usize_term(&self, term: TermId) -> bool {
        matches!(
            self.fcu.pool.view(unwrap_value_term(self.fcu, term)),
            TermData::Primitive(Primitive::Usize)
        )
    }

    /// Parses the leading `while` guard and identifies the cursor + loop-invariant bound/base.
    fn parse_byte_cursor_loop(
        &self,
        ctx: &FnEmitCtx<'_>,
        label: LocalIdx,
        body: IirId,
    ) -> Option<ParsedByteLoop> {
        let unit = ctx.unit;
        let unwrapped = match unit.inst_view(body)? {
            IirInstView::CleanupScope { body: b, drops, .. } if drops.is_empty() => b,
            IirInstView::UnsafeScope(b) => b,
            _ => body,
        };
        let (guard_cond, mut body_stmts, body_tail) = match unit.inst_view(unwrapped)? {
            IirInstView::Block { stmts, result } if !stmts.is_empty() => {
                let first = match unit.inst_view(stmts[0])? {
                    IirInstView::Discard(e) => e,
                    _ => stmts[0],
                };
                let cond = self.extract_break_guard_cond(unit, first, label)?;
                (cond, stmts[1..].to_vec(), result)
            }
            IirInstView::If {
                cond,
                then_br,
                else_br,
            } if self.is_direct_break(unit, else_br, label) => (cond, Vec::new(), then_br),
            _ => return None,
        };

        // Flatten if `body_stmts` is empty and `body_tail` is a `Block`.
        let body_tail = if body_stmts.is_empty()
            && let Some(IirInstView::Block { stmts, result }) = unit.inst_view(body_tail)
        {
            body_stmts = stmts.to_vec();
            result
        } else {
            body_tail
        };

        // Collect all locals mutated or address-taken anywhere in the function/loop.
        let mut addr_taken = FxHashSet::default();
        let mut mutated_in_loop = FxHashSet::default();
        for idx in 0..unit.ops.len() {
            if let Some(IirInstView::AddressOf(inner)) = unit.inst_view(IirId::from_usize(idx))
                && let Some(IirInstView::Local(loc)) = unit.inst_view(inner)
            {
                addr_taken.insert(loc);
            }
        }
        collect_mutated_locals_in_subtree(unit, body, &mut mutated_in_loop);

        let (cursor, extra_guard) = if let Some(c) =
            self.extract_cursor_from_guard(ctx, guard_cond, &addr_taken, &mutated_in_loop)
        {
            (c, None)
        } else if let Some(IirInstView::And(lhs, rhs)) = unit.inst_view(guard_cond)
            && let Some(c) = self.extract_cursor_from_guard(ctx, lhs, &addr_taken, &mutated_in_loop)
        {
            (c, Some(rhs))
        } else {
            return None;
        };

        // Check for optional leading inner pure skip loop (e.g. `validate_utf8_raw`'s 8-byte ASCII loop).
        let mut inner_skip_loop_idx = None;
        if extra_guard.is_none()
            && let Some(&first_s) = body_stmts.first()
        {
            let s_inner = match unit.inst_view(first_s) {
                Some(IirInstView::Discard(e)) => e,
                _ => first_s,
            };
            if matches!(unit.inst_view(s_inner), Some(IirInstView::Loop { .. })) {
                inner_skip_loop_idx = Some(0);
            }
        }

        Some(ParsedByteLoop {
            label,
            cursor,
            extra_guard,
            body_stmts,
            body_tail,
            inner_skip_loop_idx,
        })
    }

    fn extract_break_guard_cond(
        &self,
        unit: &IirUnit,
        inst: IirId,
        label: LocalIdx,
    ) -> Option<IirId> {
        let IirInstView::If {
            cond,
            then_br,
            else_br,
        } = unit.inst_view(inst)?
        else {
            return None;
        };
        if self.is_direct_break(unit, then_br, label) && self.is_empty_unit(unit, else_br) {
            if let Some(IirInstView::Not(inner_cond)) = unit.inst_view(cond) {
                return Some(inner_cond);
            }
        }
        None
    }

    fn is_empty_unit(&self, unit: &IirUnit, id: IirId) -> bool {
        if !id.is_some() {
            return true;
        }
        match unit.inst_view(id) {
            Some(IirInstView::Unit) => true,
            Some(IirInstView::Block { stmts, result }) if stmts.is_empty() => {
                self.is_empty_unit(unit, result)
            }
            Some(IirInstView::CleanupScope { body, drops, .. }) if drops.is_empty() => {
                self.is_empty_unit(unit, body)
            }
            Some(IirInstView::UnsafeScope(body)) => self.is_empty_unit(unit, body),
            _ => false,
        }
    }

    fn is_direct_break(&self, unit: &IirUnit, id: IirId, label: LocalIdx) -> bool {
        if !id.is_some() {
            return false;
        }
        match unit.inst_view(id) {
            Some(IirInstView::Break(l)) => l == label,
            Some(IirInstView::Discard(e)) => self.is_direct_break(unit, e, label),
            Some(IirInstView::Block { stmts, result }) => {
                if stmts.is_empty() {
                    self.is_direct_break(unit, result, label)
                } else if stmts.len() == 1 && self.is_empty_unit(unit, result) {
                    self.is_direct_break(unit, stmts[0], label)
                } else {
                    false
                }
            }
            Some(IirInstView::CleanupScope { body, drops, .. }) if drops.is_empty() => {
                self.is_direct_break(unit, body, label)
            }
            Some(IirInstView::UnsafeScope(body)) => self.is_direct_break(unit, body, label),
            _ => false,
        }
    }

    fn extract_cursor_from_guard(
        &self,
        ctx: &FnEmitCtx<'_>,
        guard_cond: IirId,
        addr_taken: &FxHashSet<LocalIdx>,
        mutated_in_loop: &FxHashSet<LocalIdx>,
    ) -> Option<CursorKind> {
        let unit = ctx.unit;
        let (op, left, right) = match unit.inst_view(guard_cond)? {
            IirInstView::ScalarCmp { op, left, right } => (op, left, right),
            IirInstView::IntBinary { op, left, right } => (integer_op_as_cmp(op)?, left, right),
            _ => return None,
        };

        // Case A: Index cursor `i < len` (or `len > i`)
        if let (Some(IirInstView::Local(l)), Some(IirInstView::Local(r))) =
            (unit.inst_view(left), unit.inst_view(right))
        {
            let pair = match op {
                ScalarCmpOp::Lt => Some((l, r)),
                ScalarCmpOp::Gt => Some((r, l)),
                _ => None,
            };
            if let Some((c_loc, len_loc)) = pair
                && self.is_usize_term(unit.locals[c_loc.index()].ty.core)
                && self.is_usize_term(unit.locals[len_loc.index()].ty.core)
                && !addr_taken.contains(&c_loc)
                && !mutated_in_loop.contains(&len_loc)
                && !addr_taken.contains(&len_loc)
            {
                // Pick the first loop-invariant `*u8` or `Slice<u8>` local as placeholder base
                // (actual base is verified by `observed_base_id` during probing).
                for (li, lm) in unit.locals.iter().enumerate() {
                    let loc = LocalIdx(li as u32);
                    if loc == c_loc || loc == len_loc || mutated_in_loop.contains(&loc) {
                        continue;
                    }
                    if self.is_byte_ptr_term(lm.ty.core) {
                        return Some(CursorKind::Index {
                            cursor: c_loc,
                            len: len_loc,
                            base: BufferBase::PtrLocal(loc),
                        });
                    }
                    if self.is_byte_slice_term(lm.ty.core) {
                        return Some(CursorKind::Index {
                            cursor: c_loc,
                            len: len_loc,
                            base: BufferBase::SliceLocal(loc),
                        });
                    }
                }
            }
        }

        // Case B: Pointer cursor `e.byte_diff(p) > 0` or `e.byte_diff(p) != 0`
        let unwrap_scope = |mut id: IirId| -> IirId {
            for _ in 0..8 {
                match unit.inst_view(id) {
                    Some(IirInstView::UnsafeScope(inner)) => id = inner,
                    Some(IirInstView::CleanupScope { body, drops, .. }) if drops.is_empty() => {
                        id = body;
                    }
                    Some(IirInstView::Block { stmts, result }) if stmts.is_empty() => id = result,
                    _ => break,
                }
            }
            id
        };
        let is_zero_lit = |id: IirId| -> bool {
            match unit.inst_view(unwrap_scope(id)) {
                Some(IirInstView::LitU64(0) | IirInstView::LitI64(0)) => true,
                Some(IirInstView::LitConstTerm(t)) => {
                    matches!(self.fcu.pool.view(t), TermData::ValInt(bi) if bi.to_u64() == Some(0))
                }
                _ => false,
            }
        };
        let diff_expr = match op {
            ScalarCmpOp::Gt | ScalarCmpOp::Ne if is_zero_lit(right) => Some(unwrap_scope(left)),
            ScalarCmpOp::Lt | ScalarCmpOp::Ne if is_zero_lit(left) => Some(unwrap_scope(right)),
            _ => None,
        }?;

        if let Some(IirInstView::CallDirect {
            callee_idx, args, ..
        }) = unit.inst_view(diff_expr)
            && args.len() == 2
            && let (Some(IirInstView::Local(end_loc)), Some(IirInstView::Local(cur_loc))) =
                (unit.inst_view(args[0]), unit.inst_view(args[1]))
            && self.is_byte_ptr_term(unit.locals[end_loc.index()].ty.core)
            && self.is_byte_ptr_term(unit.locals[cur_loc.index()].ty.core)
            && !addr_taken.contains(&cur_loc)
            && !mutated_in_loop.contains(&end_loc)
            && !addr_taken.contains(&end_loc)
        {
            // Verify the callee genuinely computes `ptr_addr(arg0) - ptr_addr(arg1)` via `ScanIirEval`!
            if let Some(callee_key) = unit.callees.get(callee_idx as usize)
                && let Some(u_idx) = lookup_unit_index(self.fcu, ctx.unit_by_key, *callee_key)
            {
                let callee_unit = &ctx.all_units[u_idx];
                let mut eval = ScanIirEval {
                    fcu: self.fcu,
                    all_units: ctx.all_units,
                    unit_by_key: ctx.unit_by_key,
                    loop_label: LocalIdx(u32::MAX),
                    cursor_local: cur_loc,
                    primary_base_id: 1,
                    feed: ByteFeed::SingleByte { b0: 0 },
                    steps_left: 64,
                    cursor_offset: 0,
                    cursor_assigned: false,
                    mutated_other_local: false,
                    had_side_effect: false,
                    required_rem: 1,
                    index_is_zero: false,
                    tested_zero: false,
                    observed_base_id: None,
                    max_read_offset: None,
                    sym_domains: [ByteSet::full(); 4],
                    pending_splits: None,
                };
                let mut clocals = vec![EvalVal::Opaque; callee_unit.locals.len()];
                if callee_unit.params.len() >= 2 {
                    clocals[callee_unit.params[0].local.index()] = EvalVal::PtrEnd { base_id: 1 };
                    clocals[callee_unit.params[1].local.index()] = EvalVal::Ptr {
                        base_id: 1,
                        offset: 0,
                    };
                }
                if matches!(
                    eval.eval_inst(callee_unit, callee_unit.root, &mut clocals, 0, false),
                    EvalFlow::Normal(EvalVal::RemMinus(0))
                        | EvalFlow::ReturnVal(EvalVal::RemMinus(0))
                ) {
                    return Some(CursorKind::Pointer {
                        cursor: cur_loc,
                        end: end_loc,
                    });
                }
            }
        }

        None
    }

    // ── LLVM `<16 x i8>` Code Generation ─────────────────────────────────────

    fn emit_byte_classifier_vec16(
        &mut self,
        vec: LlvmValId,
        plan: &ByteClassifierPlan,
    ) -> LlvmValId {
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        let i1_ty = self.sink.define_type(LlvmTypeDesc::Int(1));
        let v16i1_ty = self.sink.define_type(LlvmTypeDesc::Vector {
            elem: i1_ty,
            len: SIMD_BLOCK_WIDTH,
        });

        match plan {
            ByteClassifierPlan::Constant(false) => self.sink.const_null(v16i1_ty),
            ByteClassifierPlan::Constant(true) => {
                let t = self.sink.const_int(i1_ty, 1, false);
                let elems = [t; SIMD_BLOCK_WIDTH as usize];
                self.sink.const_vector(&elems)
            }
            ByteClassifierPlan::RangeDisjunction { ranges, negate } => {
                let mut acc: Option<LlvmValId> = None;
                for r in ranges {
                    let clause = if r.lo == r.hi {
                        let c = self.const_splat_u8(i8_ty, r.lo);
                        self.sink.build_icmp(LlvmCmpPred::Eq, vec, c, "sc_eq")
                    } else if r.lo == 0 {
                        let c = self.const_splat_u8(i8_ty, r.hi);
                        self.sink.build_icmp(LlvmCmpPred::Ule, vec, c, "sc_ule")
                    } else if r.hi == 255 {
                        let c = self.const_splat_u8(i8_ty, r.lo);
                        self.sink.build_icmp(LlvmCmpPred::Uge, vec, c, "sc_uge")
                    } else {
                        let lo_v = self.const_splat_u8(i8_ty, r.lo);
                        let span_v = self.const_splat_u8(i8_ty, r.hi - r.lo);
                        let shifted = self.sink.build_int_binop(
                            IntegerOp::WrappingSubtract,
                            vec,
                            lo_v,
                            "sc_sub",
                        );
                        self.sink
                            .build_icmp(LlvmCmpPred::Ule, shifted, span_v, "sc_rng")
                    };
                    acc = Some(match acc {
                        None => clause,
                        Some(prev) => self.sink.build_or(prev, clause, "sc_or"),
                    });
                }
                let raw = acc.unwrap_or_else(|| self.sink.const_null(v16i1_ty));
                if *negate {
                    self.sink.build_not(raw, "sc_not")
                } else {
                    raw
                }
            }
            ByteClassifierPlan::SingleTable {
                op,
                arg,
                table,
                negate,
            } => {
                let y = match op {
                    SingleTableOp::Identity => vec,
                    SingleTableOp::Umax => {
                        let c = self.const_splat_u8(i8_ty, *arg);
                        self.sink.build_vec_u8_umax(vec, c, "sc_umax")
                    }
                    SingleTableOp::UsubSat => {
                        let c = self.const_splat_u8(i8_ty, *arg);
                        self.sink.build_vec_u8_usub_sat(vec, c, "sc_usub")
                    }
                    SingleTableOp::BitAnd => {
                        let c = self.const_splat_u8(i8_ty, *arg);
                        self.sink.build_and(vec, c, "sc_and")
                    }
                    SingleTableOp::BitOr => {
                        let c = self.const_splat_u8(i8_ty, *arg);
                        self.sink.build_or(vec, c, "sc_or")
                    }
                    SingleTableOp::BitXor => {
                        let c = self.const_splat_u8(i8_ty, *arg);
                        self.sink.build_xor(vec, c, "sc_xor")
                    }
                    SingleTableOp::WrappingAdd => {
                        let c = self.const_splat_u8(i8_ty, *arg);
                        self.sink
                            .build_int_binop(IntegerOp::WrappingAdd, vec, c, "sc_add")
                    }
                };
                let tbl_v = self.const_vec_u8_table(i8_ty, table);
                let z = self.sink.build_vec_u8_lut16(tbl_v, y, "sc_lut");
                let raw = self.sink.build_icmp(LlvmCmpPred::Eq, y, z, "sc_luteq");
                if *negate {
                    self.sink.build_not(raw, "sc_not")
                } else {
                    raw
                }
            }
            ByteClassifierPlan::NibbleLut {
                hi_table,
                lo_table,
                negate,
                ..
            } => {
                let c4 = self.const_splat_u8(i8_ty, 4);
                let c0f = self.const_splat_u8(i8_ty, 0x0F);
                let hi_idx = self.sink.build_lshr(vec, c4, "sc_hi");
                let lo_idx = self.sink.build_and(vec, c0f, "sc_lo");
                let hi_tbl = self.const_vec_u8_table(i8_ty, hi_table);
                let lo_tbl = self.const_vec_u8_table(i8_ty, lo_table);
                let hi_val = self.sink.build_vec_u8_lut16(hi_tbl, hi_idx, "sc_hlut");
                let lo_val = self.sink.build_vec_u8_lut16(lo_tbl, lo_idx, "sc_llut");
                let both = self.sink.build_and(hi_val, lo_val, "sc_land");
                let zero_v = self.const_splat_u8(i8_ty, 0);
                let raw = self
                    .sink
                    .build_icmp(LlvmCmpPred::Ne, both, zero_v, "sc_lne");
                if *negate {
                    self.sink.build_not(raw, "sc_not")
                } else {
                    raw
                }
            }
        }
    }

    fn const_vec_u8_table(&mut self, i8_ty: LlvmTypeId, bytes: &[u8; 16]) -> LlvmValId {
        let mut elems = [self.sink.const_int(i8_ty, 0, false); 16];
        for (i, &b) in bytes.iter().enumerate() {
            elems[i] = self.sink.const_int(i8_ty, b as u64, false);
        }
        self.sink.const_vector(&elems)
    }

    /// Evaluates a scalar `u8` against a `ByteClassifierPlan` (used for branchless carry-out
    /// pending-length calculation on the last 3 bytes of a validated 16-byte chunk).
    fn emit_byte_classifier_scalar(
        &mut self,
        byte_val: LlvmValId,
        plan: &ByteClassifierPlan,
    ) -> LlvmValId {
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        let i1_ty = self.sink.define_type(LlvmTypeDesc::Int(1));
        match plan {
            ByteClassifierPlan::Constant(v) => self.sink.const_int(i1_ty, u64::from(*v), false),
            ByteClassifierPlan::RangeDisjunction { ranges, negate } => {
                let mut acc: Option<LlvmValId> = None;
                for r in ranges {
                    let clause = if r.lo == r.hi {
                        let c = self.sink.const_int(i8_ty, r.lo as u64, false);
                        self.sink.build_icmp(LlvmCmpPred::Eq, byte_val, c, "sb_eq")
                    } else if r.lo == 0 {
                        let c = self.sink.const_int(i8_ty, r.hi as u64, false);
                        self.sink
                            .build_icmp(LlvmCmpPred::Ule, byte_val, c, "sb_ule")
                    } else if r.hi == 255 {
                        let c = self.sink.const_int(i8_ty, r.lo as u64, false);
                        self.sink
                            .build_icmp(LlvmCmpPred::Uge, byte_val, c, "sb_uge")
                    } else {
                        let lo_v = self.sink.const_int(i8_ty, r.lo as u64, false);
                        let span_v = self.sink.const_int(i8_ty, (r.hi - r.lo) as u64, false);
                        let diff = self.sink.build_int_binop(
                            IntegerOp::WrappingSubtract,
                            byte_val,
                            lo_v,
                            "sb_sub",
                        );
                        self.sink
                            .build_icmp(LlvmCmpPred::Ule, diff, span_v, "sb_rng")
                    };
                    acc = Some(match acc {
                        None => clause,
                        Some(prev) => self.sink.build_or(prev, clause, "sb_or"),
                    });
                }
                let raw = acc.unwrap_or_else(|| self.sink.const_int(i1_ty, 0, false));
                if *negate {
                    self.sink.build_not(raw, "sb_not")
                } else {
                    raw
                }
            }
            // `lead_or_dead_plan` / `lead3_plan` / `lead4_plan` are always synthesized with
            // `allow_nibble_lut = false` (RangeDisjunction / Constant).
            _ => self.sink.const_int(i1_ty, 0, false),
        }
    }

    fn const_splat_u8(&mut self, i8_ty: LlvmTypeId, byte: u8) -> LlvmValId {
        let b = self.sink.const_int(i8_ty, byte as u64, false);
        let elems = [b; SIMD_BLOCK_WIDTH as usize];
        self.sink.const_vector(&elems)
    }

    /// Loads `(block_ptr: ptr, has_block_16: i1)` at the current cursor position without
    /// ever risking wrap-around or out-of-bounds reads.
    fn emit_cursor_block_guard(
        &mut self,
        ctx: &FnEmitCtx<'_>,
        cursor: CursorKind,
    ) -> (LlvmValId, LlvmValId) {
        let ptr_bits = self.fcu.target_pointer_bits;
        let usize_ty = self.sink.define_type(LlvmTypeDesc::Int(ptr_bits));
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        let c16 = self
            .sink
            .const_int(usize_ty, SIMD_BLOCK_WIDTH as u64, false);

        match cursor {
            CursorKind::Pointer {
                cursor: c_loc,
                end: e_loc,
            } => {
                let p_slot = ctx.local_slots[c_loc.index()];
                let e_slot = ctx.local_slots[e_loc.index()];
                let p_val = self.sink.build_load(ptr_ty, p_slot, "sc_p");
                let e_val = self.sink.build_load(ptr_ty, e_slot, "sc_e");
                let p_int = self.sink.build_ptr_to_int(p_val, usize_ty, "sc_pi");
                let e_int = self.sink.build_ptr_to_int(e_val, usize_ty, "sc_ei");
                let in_order = self
                    .sink
                    .build_icmp(LlvmCmpPred::Ule, p_int, e_int, "sc_ord");
                let rem =
                    self.sink
                        .build_int_binop(IntegerOp::WrappingSubtract, e_int, p_int, "sc_rem");
                let ge16 = self.sink.build_icmp(LlvmCmpPred::Uge, rem, c16, "sc_ge16");
                let ok = self.sink.build_and(in_order, ge16, "sc_ok");
                (p_val, ok)
            }
            CursorKind::Index {
                cursor: c_loc,
                len: l_loc,
                base,
            } => {
                let i_slot = ctx.local_slots[c_loc.index()];
                let l_slot = ctx.local_slots[l_loc.index()];
                let i_val = self.sink.build_load(usize_ty, i_slot, "sc_i");
                let l_val = self.sink.build_load(usize_ty, l_slot, "sc_len");
                let (base_ptr, eff_len) = match base {
                    BufferBase::PtrLocal(b_loc) => (
                        self.sink
                            .build_load(ptr_ty, ctx.local_slots[b_loc.index()], "sc_base"),
                        l_val,
                    ),
                    BufferBase::SliceLocal(s_loc) => {
                        let s_ty = self.lower_type(ctx.unit.locals[s_loc.index()].ty.core);
                        let p_field = self.sink.build_struct_gep(
                            s_ty,
                            ctx.local_slots[s_loc.index()],
                            0,
                            "sc_sp",
                        );
                        let len_field = self.sink.build_struct_gep(
                            s_ty,
                            ctx.local_slots[s_loc.index()],
                            1,
                            "sc_slen_p",
                        );
                        // `Slice<u8>` stores `(raw_addr: usize, raw_len: usize)`.
                        // Issue 0169: Clamp effective upper bound to `umin(l_val, raw_len)` so
                        // SIMD loads NEVER read past the slice's actual length!
                        let raw_addr = self.sink.build_load(usize_ty, p_field, "sc_saddr");
                        let raw_len = self.sink.build_load(usize_ty, len_field, "sc_slen");
                        let use_l =
                            self.sink
                                .build_icmp(LlvmCmpPred::Ule, l_val, raw_len, "sc_use_l");
                        let clamped = self.sink.build_select(use_l, l_val, raw_len, "sc_eff_len");
                        (
                            self.sink.build_int_to_ptr(raw_addr, ptr_ty, "sc_base"),
                            clamped,
                        )
                    }
                };
                let in_order = self
                    .sink
                    .build_icmp(LlvmCmpPred::Ule, i_val, eff_len, "sc_ord");
                let rem = self.sink.build_int_binop(
                    IntegerOp::WrappingSubtract,
                    eff_len,
                    i_val,
                    "sc_rem",
                );
                let ge16 = self.sink.build_icmp(LlvmCmpPred::Uge, rem, c16, "sc_ge16");
                let ok = self.sink.build_and(in_order, ge16, "sc_ok");
                let blk_ptr = self.sink.build_gep(i8_ty, base_ptr, &[i_val], "sc_bptr");
                (blk_ptr, ok)
            }
        }
    }

    fn emit_cursor_advance(&mut self, ctx: &FnEmitCtx<'_>, cursor: CursorKind, delta: LlvmValId) {
        let ptr_bits = self.fcu.target_pointer_bits;
        let usize_ty = self.sink.define_type(LlvmTypeDesc::Int(ptr_bits));
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));

        match cursor {
            CursorKind::Pointer { cursor: c_loc, .. } => {
                let p_slot = ctx.local_slots[c_loc.index()];
                let p_val = self.sink.build_load(ptr_ty, p_slot, "sc_p");
                let next_p = self.sink.build_gep(i8_ty, p_val, &[delta], "sc_pnext");
                self.sink.build_store(next_p, p_slot);
            }
            CursorKind::Index { cursor: c_loc, .. } => {
                let i_slot = ctx.local_slots[c_loc.index()];
                let i_val = self.sink.build_load(usize_ty, i_slot, "sc_i");
                let next_i =
                    self.sink
                        .build_int_binop(IntegerOp::WrappingAdd, i_val, delta, "sc_inext");
                self.sink.build_store(next_i, i_slot);
            }
        }
    }

    fn emit_cursor_rewind(&mut self, ctx: &FnEmitCtx<'_>, cursor: CursorKind, delta: LlvmValId) {
        let ptr_bits = self.fcu.target_pointer_bits;
        let usize_ty = self.sink.define_type(LlvmTypeDesc::Int(ptr_bits));
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);

        match cursor {
            CursorKind::Pointer { cursor: c_loc, .. } => {
                let p_slot = ctx.local_slots[c_loc.index()];
                let p_val = self.sink.build_load(ptr_ty, p_slot, "sc_p");
                let p_int = self.sink.build_ptr_to_int(p_val, usize_ty, "sc_pi");
                let rew_int = self.sink.build_int_binop(
                    IntegerOp::WrappingSubtract,
                    p_int,
                    delta,
                    "sc_prew_i",
                );
                let rew_p = self.sink.build_int_to_ptr(rew_int, ptr_ty, "sc_prew");
                self.sink.build_store(rew_p, p_slot);
            }
            CursorKind::Index { cursor: c_loc, .. } => {
                let i_slot = ctx.local_slots[c_loc.index()];
                let i_val = self.sink.build_load(usize_ty, i_slot, "sc_i");
                let rew_i =
                    self.sink
                        .build_int_binop(IntegerOp::WrappingSubtract, i_val, delta, "sc_irew");
                self.sink.build_store(rew_i, i_slot);
            }
        }
    }

    /// Loads `(cur_ptr: ptr, has_byte: i1)` checking strictly `rem >= 1` (`p < end` / `i < len`).
    fn emit_cursor_has_byte(
        &mut self,
        ctx: &FnEmitCtx<'_>,
        cursor: CursorKind,
    ) -> (LlvmValId, LlvmValId) {
        let ptr_bits = self.fcu.target_pointer_bits;
        let usize_ty = self.sink.define_type(LlvmTypeDesc::Int(ptr_bits));
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));

        match cursor {
            CursorKind::Pointer {
                cursor: c_loc,
                end: e_loc,
            } => {
                let p_val = self
                    .sink
                    .build_load(ptr_ty, ctx.local_slots[c_loc.index()], "sc1_p");
                let e_val = self
                    .sink
                    .build_load(ptr_ty, ctx.local_slots[e_loc.index()], "sc1_e");
                let p_int = self.sink.build_ptr_to_int(p_val, usize_ty, "sc1_pi");
                let e_int = self.sink.build_ptr_to_int(e_val, usize_ty, "sc1_ei");
                let has_1 = self
                    .sink
                    .build_icmp(LlvmCmpPred::Ult, p_int, e_int, "sc1_lt");
                (p_val, has_1)
            }
            CursorKind::Index {
                cursor: c_loc,
                len: l_loc,
                base,
            } => {
                let i_val = self
                    .sink
                    .build_load(usize_ty, ctx.local_slots[c_loc.index()], "sc1_i");
                let l_val =
                    self.sink
                        .build_load(usize_ty, ctx.local_slots[l_loc.index()], "sc1_len");
                let (base_ptr, eff_len) = match base {
                    BufferBase::PtrLocal(b_loc) => (
                        self.sink
                            .build_load(ptr_ty, ctx.local_slots[b_loc.index()], "sc1_base"),
                        l_val,
                    ),
                    BufferBase::SliceLocal(s_loc) => {
                        let s_ty = self.lower_type(ctx.unit.locals[s_loc.index()].ty.core);
                        let p_field = self.sink.build_struct_gep(
                            s_ty,
                            ctx.local_slots[s_loc.index()],
                            0,
                            "sc1_sp",
                        );
                        let len_field = self.sink.build_struct_gep(
                            s_ty,
                            ctx.local_slots[s_loc.index()],
                            1,
                            "sc1_slen_p",
                        );
                        let raw_addr = self.sink.build_load(usize_ty, p_field, "sc1_saddr");
                        let raw_len = self.sink.build_load(usize_ty, len_field, "sc1_slen");
                        let use_l =
                            self.sink
                                .build_icmp(LlvmCmpPred::Ule, l_val, raw_len, "sc1_use_l");
                        let clamped = self.sink.build_select(use_l, l_val, raw_len, "sc1_eff_len");
                        (
                            self.sink.build_int_to_ptr(raw_addr, ptr_ty, "sc1_base"),
                            clamped,
                        )
                    }
                };
                let has_1 = self
                    .sink
                    .build_icmp(LlvmCmpPred::Ult, i_val, eff_len, "sc1_lt");
                let cur_ptr = self.sink.build_gep(i8_ty, base_ptr, &[i_val], "sc1_ptr");
                (cur_ptr, has_1)
            }
        }
    }

    /// Mode 1: Emits a `<16 x i8>` SIMD first-event fast-scan preamble inside the loop header,
    /// jumping straight into the original scalar loop body at the exact first stop byte (or
    /// directly to `exit_bb` with a sparse-continue 1-byte peel when every stop byte is a
    /// proven pure `break`).
    #[allow(clippy::too_many_arguments)]
    fn emit_first_event_simd_loop(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        label: LocalIdx,
        body: IirId,
        inst_ty: LlvmTypeId,
        cursor: CursorKind,
        stop_plan: &ByteClassifierPlan,
        pure_break: Option<&PureBreakFastPath>,
    ) -> Result<LlvmValId, EmitError> {
        let ptr_bits = self.fcu.target_pointer_bits;
        let usize_ty = self.sink.define_type(LlvmTypeDesc::Int(ptr_bits));
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        let i16_ty = self.sink.define_type(LlvmTypeDesc::Int(16));
        let v16i8_ty = self.sink.define_type(LlvmTypeDesc::Vector {
            elem: i8_ty,
            len: SIMD_BLOCK_WIDTH,
        });

        let hdr_lbl = self.fresh_label("simd_scan_hdr");
        let simd_lbl = self.fresh_label("simd_scan_vec");
        let adv16_lbl = self.fresh_label("simd_scan_adv16");
        let hit_lbl = self.fresh_label("simd_scan_hit");
        let scalar_lbl = self.fresh_label("simd_scan_scalar");
        let exit_lbl = self.fresh_label("simd_scan_exit");

        let hdr_bb = self.sink.append_block(ctx.func, &hdr_lbl);
        let simd_bb = self.sink.append_block(ctx.func, &simd_lbl);
        let adv16_bb = self.sink.append_block(ctx.func, &adv16_lbl);
        let hit_bb = self.sink.append_block(ctx.func, &hit_lbl);
        let scalar_bb = self.sink.append_block(ctx.func, &scalar_lbl);
        let exit_bb = self.sink.append_block(ctx.func, &exit_lbl);

        // Issue 0169: When `PureBreakFastPath` operates on a `SliceLocal`, stopping at `eff_len`
        // while `i < l_loc` (i.e. `s.raw_len < l_loc`) must run the original scalar loop body
        // so `s.get(i) => null` side effects or `s[i]` bounds traps preserve exact scalar semantics!
        let slice_oob_fallback = if pure_break.is_some()
            && let CursorKind::Index {
                cursor: c_loc,
                len: l_loc,
                base: BufferBase::SliceLocal(_),
            } = cursor
        {
            let chk_lbl = self.fresh_label("simd_oob_chk");
            let fb_lbl = self.fresh_label("simd_oob_scalar");
            let chk_bb = self.sink.append_block(ctx.func, &chk_lbl);
            let fb_bb = self.sink.append_block(ctx.func, &fb_lbl);
            Some((c_loc, l_loc, chk_bb, fb_bb))
        } else {
            None
        };
        let no_byte_exit_bb = slice_oob_fallback.map_or(exit_bb, |(_, _, chk_bb, _)| chk_bb);

        // Optional 1-byte scalar peel for sparse-continue pure-break loops (e.g. `skip_ws` on
        // compact JSON): exits in 2 scalar instructions when byte 0 is already a stop byte!
        if let Some(pb) = pure_break
            && pb.peel_sparse
        {
            let peel_load_lbl = self.fresh_label("simd_peel_ld");
            let peel_adv_lbl = self.fresh_label("simd_peel_adv");
            let peel_load_bb = self.sink.append_block(ctx.func, &peel_load_lbl);
            let peel_adv_bb = self.sink.append_block(ctx.func, &peel_adv_lbl);

            let (cur_ptr, has_1) = self.emit_cursor_has_byte(ctx, cursor);
            self.sink
                .build_cond_br(has_1, peel_load_bb, no_byte_exit_bb);

            self.sink.position_at_end(peel_load_bb);
            ctx.current_bb = peel_load_bb;
            let b0 = self.sink.build_load(i8_ty, cur_ptr, "sc_peel_b0");
            if let Some(mc) = pb.max_cont_byte {
                let peel_chk_lbl = self.fresh_label("simd_peel_chk");
                let peel_chk_bb = self.sink.append_block(ctx.func, &peel_chk_lbl);
                let mc_v = self.sink.const_int(i8_ty, mc as u64, false);
                let le_max = self
                    .sink
                    .build_icmp(LlvmCmpPred::Ule, b0, mc_v, "sc_peel_le");
                self.sink.build_cond_br(le_max, peel_chk_bb, exit_bb);

                self.sink.position_at_end(peel_chk_bb);
                ctx.current_bb = peel_chk_bb;
            }
            let is_cont = self.emit_byte_classifier_scalar(b0, &pb.scalar_cont_plan);
            self.sink.build_cond_br(is_cont, peel_adv_bb, exit_bb);

            self.sink.position_at_end(peel_adv_bb);
            ctx.current_bb = peel_adv_bb;
            let c1 = self.sink.const_int(usize_ty, 1, false);
            self.emit_cursor_advance(ctx, cursor, c1);
            self.sink.build_br(hdr_bb);
        } else {
            self.sink.build_br(hdr_bb);
        }

        self.sink.position_at_end(hdr_bb);
        ctx.current_bb = hdr_bb;
        ctx.terminated = false;

        let (blk_ptr, has_block) = self.emit_cursor_block_guard(ctx, cursor);
        self.sink.build_cond_br(has_block, simd_bb, scalar_bb);

        // SIMD 16-byte check block
        self.sink.position_at_end(simd_bb);
        ctx.current_bb = simd_bb;
        let vec = self.sink.build_load_aligned(v16i8_ty, blk_ptr, 1, "sc_vec");
        let stop_v = self.emit_byte_classifier_vec16(vec, stop_plan);
        let mask16 = self.sink.build_bitcast(stop_v, i16_ty, "sc_mask");
        let zero16 = self.sink.const_int(i16_ty, 0, false);
        let no_hit = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, mask16, zero16, "sc_nohit");
        self.sink.build_cond_br(no_hit, adv16_bb, hit_bb);

        // Advance full 16-byte clean block
        self.sink.position_at_end(adv16_bb);
        ctx.current_bb = adv16_bb;
        let c16 = self
            .sink
            .const_int(usize_ty, SIMD_BLOCK_WIDTH as u64, false);
        self.emit_cursor_advance(ctx, cursor, c16);
        self.sink.build_br(hdr_bb);

        // Hit inside 16-byte block: advance by exact `cttz(mask16)` and either exit directly
        // (proven pure-break stop set) or enter original scalar body.
        self.sink.position_at_end(hit_bb);
        ctx.current_bb = hit_bb;
        let first_off = self.sink.build_intrinsic_named(
            DeclId(0),
            0,
            0,
            "cttz",
            &[mask16],
            &[true],
            usize_ty,
            true,
            "sc_cttz",
        );
        self.emit_cursor_advance(ctx, cursor, first_off);
        if pure_break.is_some() {
            self.sink.build_br(exit_bb);
        } else {
            self.sink.build_br(scalar_bb);
        }

        // Scalar tail / fallback loop body.
        self.sink.position_at_end(scalar_bb);
        ctx.current_bb = scalar_bb;
        ctx.terminated = false;
        if let Some(pb) = pure_break {
            let tail_ld_lbl = self.fresh_label("simd_tail_ld");
            let tail_adv_lbl = self.fresh_label("simd_tail_adv");
            let tail_ld_bb = self.sink.append_block(ctx.func, &tail_ld_lbl);
            let tail_adv_bb = self.sink.append_block(ctx.func, &tail_adv_lbl);

            let (cur_ptr, has_1) = self.emit_cursor_has_byte(ctx, cursor);
            self.sink.build_cond_br(has_1, tail_ld_bb, no_byte_exit_bb);

            self.sink.position_at_end(tail_ld_bb);
            ctx.current_bb = tail_ld_bb;
            let b = self.sink.build_load(i8_ty, cur_ptr, "sc_tail_b");
            let is_cont = self.emit_byte_classifier_scalar(b, &pb.scalar_cont_plan);
            self.sink.build_cond_br(is_cont, tail_adv_bb, exit_bb);

            self.sink.position_at_end(tail_adv_bb);
            ctx.current_bb = tail_adv_bb;
            let c1 = self.sink.const_int(usize_ty, 1, false);
            self.emit_cursor_advance(ctx, cursor, c1);
            self.sink.build_br(scalar_bb);

            if let Some((c_loc, l_loc, chk_bb, fb_bb)) = slice_oob_fallback {
                self.sink.position_at_end(chk_bb);
                ctx.current_bb = chk_bb;
                ctx.terminated = false;
                let i_val =
                    self.sink
                        .build_load(usize_ty, ctx.local_slots[c_loc.index()], "sc_oob_i");
                let l_val =
                    self.sink
                        .build_load(usize_ty, ctx.local_slots[l_loc.index()], "sc_oob_l");
                let still_in_loop =
                    self.sink
                        .build_icmp(LlvmCmpPred::Ult, i_val, l_val, "sc_oob_lt");
                self.sink.build_cond_br(still_in_loop, fb_bb, exit_bb);

                self.sink.position_at_end(fb_bb);
                ctx.current_bb = fb_bb;
                ctx.terminated = false;
                let this_loop_depth = ctx.loop_depth;
                ctx.loop_depth += 1;
                ctx.loop_targets
                    .insert(label, (chk_bb, exit_bb, this_loop_depth));
                let _ = self.emit_inst(ctx, body)?;
                ctx.loop_targets.remove(&label);
                ctx.loop_depth = this_loop_depth;
                if !ctx.terminated {
                    self.sink.build_br(chk_bb);
                }
            }
        } else {
            ctx.loop_depth += 1;
            let this_loop_depth = ctx.loop_depth;
            ctx.loop_targets
                .insert(label, (hdr_bb, exit_bb, this_loop_depth));
            let _ = self.emit_inst(ctx, body)?;
            ctx.loop_targets.remove(&label);
            ctx.loop_depth -= 1;

            if !ctx.terminated {
                self.sink.build_br(hdr_bb);
            }
        }

        self.sink.position_at_end(exit_bb);
        ctx.current_bb = exit_bb;
        ctx.terminated = false;
        Ok(self.sink.const_null(inst_ty))
    }

    /// Mode 2: Emits a `<16 x i8>` parallel bounded-history block validator pre-loop
    /// (with self-loop ASCII fast-skip and exact `pending_len` rewind), followed by the
    /// original scalar loop for lossless EOF tail and exact error reporting.
    #[allow(clippy::too_many_arguments)]
    fn emit_bounded_history_simd_loop(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        loop_id: IirId,
        label: LocalIdx,
        body: IirId,
        inst_ty: LlvmTypeId,
        cursor: CursorKind,
        validator: &ParallelWindowValidator,
    ) -> Result<LlvmValId, EmitError> {
        let ptr_bits = self.fcu.target_pointer_bits;
        let usize_ty = self.sink.define_type(LlvmTypeDesc::Int(ptr_bits));
        let i1_ty = self.sink.define_type(LlvmTypeDesc::Int(1));
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        let i16_ty = self.sink.define_type(LlvmTypeDesc::Int(16));
        let v16i8_ty = self.sink.define_type(LlvmTypeDesc::Vector {
            elem: i8_ty,
            len: SIMD_BLOCK_WIDTH,
        });
        let v16i1_ty = self.sink.define_type(LlvmTypeDesc::Vector {
            elem: i1_ty,
            len: SIMD_BLOCK_WIDTH,
        });

        // Entry-block allocas for carry-in state (`i8 = 0`) and trailing `pending_len` (`usize = 0`).
        let carry_slot = self.sink.build_alloca(i8_ty, "bha_carry");
        let pending_slot = self.sink.build_alloca(usize_ty, "bha_pending");
        let zero8 = self.sink.const_int(i8_ty, 0, false);
        let zero_usz = self.sink.const_int(usize_ty, 0, false);
        self.sink.build_store(zero8, carry_slot);
        self.sink.build_store(zero_usz, pending_slot);

        let hdr_lbl = self.fresh_label("bha_simd_hdr");
        let load_lbl = self.fresh_label("bha_simd_load");
        let fast_lbl = self.fresh_label("bha_simd_fast");
        let full_lbl = self.fresh_label("bha_simd_full");
        let commit_lbl = self.fresh_label("bha_simd_commit");
        let rewind_lbl = self.fresh_label("bha_simd_rewind");

        let hdr_bb = self.sink.append_block(ctx.func, &hdr_lbl);
        let load_bb = self.sink.append_block(ctx.func, &load_lbl);
        let fast_bb = self.sink.append_block(ctx.func, &fast_lbl);
        let full_bb = self.sink.append_block(ctx.func, &full_lbl);
        let commit_bb = self.sink.append_block(ctx.func, &commit_lbl);
        let rewind_bb = self.sink.append_block(ctx.func, &rewind_lbl);

        self.sink.build_br(hdr_bb);
        self.sink.position_at_end(hdr_bb);
        ctx.current_bb = hdr_bb;
        let (blk_ptr, has_block) = self.emit_cursor_block_guard(ctx, cursor);
        self.sink.build_cond_br(has_block, load_bb, rewind_bb);

        // Load 16 bytes + optional self-loop (ASCII) fast-skip when `carry_state == 0`
        self.sink.position_at_end(load_bb);
        ctx.current_bb = load_bb;
        let vec = self
            .sink
            .build_load_aligned(v16i8_ty, blk_ptr, 1, "bha_vec");
        let carry_state = self.sink.build_load(i8_ty, carry_slot, "bha_cs");
        let sl_vec_opt = if let Some(sl_idx) = validator.self_loop_pred {
            let sl_v =
                self.emit_byte_classifier_vec16(vec, &validator.predicates[sl_idx as usize].1);
            let sl_mask = self.sink.build_bitcast(sl_v, i16_ty, "bha_sl_mask");
            let all_ones16 = self.sink.const_int(i16_ty, 0xFFFF, false);
            let all_sl = self
                .sink
                .build_icmp(LlvmCmpPred::Eq, sl_mask, all_ones16, "bha_all_sl");
            let is_start =
                self.sink
                    .build_icmp(LlvmCmpPred::Eq, carry_state, zero8, "bha_is_start");
            let fast_ok = self.sink.build_and(is_start, all_sl, "bha_fast_ok");
            self.sink.build_cond_br(fast_ok, fast_bb, full_bb);
            Some((sl_idx, sl_v))
        } else {
            self.sink.build_br(full_bb);
            None
        };

        // Fast-skip path: 16 self-loop bytes, state remains 0 and pending remains 0!
        self.sink.position_at_end(fast_bb);
        ctx.current_bb = fast_bb;
        let c16 = self
            .sink
            .const_int(usize_ty, SIMD_BLOCK_WIDTH as u64, false);
        self.emit_cursor_advance(ctx, cursor, c16);
        self.sink.build_br(hdr_bb);

        // Full parallel `k`-history block validation circuit
        self.sink.position_at_end(full_bb);
        ctx.current_bb = full_bb;

        let n_live = validator.num_live_states as usize;
        let k = validator.history_len as usize;

        // 1. Evaluate all deduplicated predicates once (reusing `sl_v` when already evaluated).
        let mut pred_vecs: Vec<LlvmValId> = Vec::with_capacity(validator.predicates.len());
        for (pi, (_, plan)) in validator.predicates.iter().enumerate() {
            if let Some((sl_idx, sl_v)) = sl_vec_opt
                && pi == sl_idx as usize
            {
                pred_vecs.push(sl_v);
            } else {
                pred_vecs.push(self.emit_byte_classifier_vec16(vec, plan));
            }
        }

        let true1 = self.sink.const_int(i1_ty, 1, false);
        let all_true_v = self.sink.const_vector(&[true1; SIMD_BLOCK_WIDTH as usize]);
        let all_false_v = self.sink.const_null(v16i1_ty);

        // Lane-0 carry-in booleans `cs == q` for `q in 0..n_live`.
        let mut carry_eq: Vec<LlvmValId> = Vec::with_capacity(n_live);
        for q in 0..n_live {
            let qv = self.sink.const_int(i8_ty, q as u64, false);
            carry_eq.push(
                self.sink
                    .build_icmp(LlvmCmpPred::Eq, carry_state, qv, "bha_ceq"),
            );
        }

        // Right-shift-by-1 shuffle mask: `[0, 16, 17, 18, ..., 30]` on `(all_false_v, sum)`.
        let mut shr1_mask = [0u32; SIMD_BLOCK_WIDTH as usize];
        shr1_mask[0] = 0;
        for lane in 1..SIMD_BLOCK_WIDTH as usize {
            shr1_mask[lane] = SIMD_BLOCK_WIDTH + (lane as u32 - 1);
        }

        // 2. Initialize `cur_m[q]` with lane 0 = `(cs == q)`, lanes 1..15 = true.
        let mut cur_m: Vec<LlvmValId> = (0..n_live)
            .map(|q| {
                self.sink
                    .build_insert_element(all_true_v, carry_eq[q], 0, "bha_m0")
            })
            .collect();

        // 3. `k` parallel transition propagation steps.
        for _ in 0..k {
            let mut nxt_m: Vec<LlvmValId> = Vec::with_capacity(n_live);
            for dst in 0..n_live {
                let mut sum: Option<LlvmValId> = None;
                for term in &validator.incoming[dst] {
                    let prod = self.sink.build_and(
                        cur_m[term.src_state as usize],
                        pred_vecs[term.pred_idx as usize],
                        "bha_tr",
                    );
                    sum = Some(match sum {
                        None => prod,
                        Some(prev) => self.sink.build_or(prev, prod, "bha_sum"),
                    });
                }
                let shifted = match sum {
                    Some(s) => self
                        .sink
                        .build_shuffle_vector(all_false_v, s, &shr1_mask, "bha_sh"),
                    None => all_false_v,
                };
                let with_carry =
                    self.sink
                        .build_insert_element(shifted, carry_eq[dst], 0, "bha_mk");
                nxt_m.push(with_carry);
            }
            cur_m = nxt_m;
        }

        // 4. Validate all 16 lanes in parallel.
        let mut valid_v: Option<LlvmValId> = None;
        for q in 0..n_live {
            let ok_q = self.sink.build_and(
                cur_m[q],
                pred_vecs[validator.valid_from_state[q] as usize],
                "bha_okq",
            );
            valid_v = Some(match valid_v {
                None => ok_q,
                Some(prev) => self.sink.build_or(prev, ok_q, "bha_ok"),
            });
        }
        let valid_vec = valid_v.unwrap_or(all_false_v);
        let valid_mask = self.sink.build_bitcast(valid_vec, i16_ty, "bha_vmask");
        let all_ones16 = self.sink.const_int(i16_ty, 0xFFFF, false);
        let block_ok = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, valid_mask, all_ones16, "bha_blk_ok");
        self.sink.build_cond_br(block_ok, commit_bb, rewind_bb);

        // 5. Commit valid block: compute exact `carry_out_state` and `new_pending_len`.
        self.sink.position_at_end(commit_bb);
        ctx.current_bb = commit_bb;
        let last_lane = SIMD_BLOCK_WIDTH - 1;
        let mut out_cs = zero8;
        for dst in 1..n_live {
            let mut sum: Option<LlvmValId> = None;
            for term in &validator.incoming[dst] {
                let prod = self.sink.build_and(
                    cur_m[term.src_state as usize],
                    pred_vecs[term.pred_idx as usize],
                    "bha_otr",
                );
                sum = Some(match sum {
                    None => prod,
                    Some(prev) => self.sink.build_or(prev, prod, "bha_osum"),
                });
            }
            if let Some(s) = sum {
                let hit = self.sink.build_extract_element(s, last_lane, "bha_ohit");
                let dst_c = self.sink.const_int(i8_ty, dst as u64, false);
                out_cs = self.sink.build_select(hit, dst_c, out_cs, "bha_ocs");
            }
        }

        // Compute endian-independent `new_pending_len` from `cur_m[0]` trailing lanes.
        let prev_pending = self.sink.build_load(usize_ty, pending_slot, "bha_pp");
        let mut new_pending =
            self.sink
                .build_int_binop(IntegerOp::WrappingAdd, prev_pending, c16, "bha_pp16");
        let max_p = (validator.max_pending_len as u32).min(SIMD_BLOCK_WIDTH);
        for dist in (1..=max_p).rev() {
            let lane = SIMD_BLOCK_WIDTH - dist;
            let was_start = self.sink.build_extract_element(cur_m[0], lane, "bha_ws");
            let dist_c = self.sink.const_int(usize_ty, dist as u64, false);
            new_pending = self
                .sink
                .build_select(was_start, dist_c, new_pending, "bha_np");
        }
        let out_is_start = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, out_cs, zero8, "bha_ostart");
        let final_pending = self
            .sink
            .build_select(out_is_start, zero_usz, new_pending, "bha_fp");

        self.sink.build_store(out_cs, carry_slot);
        self.sink.build_store(final_pending, pending_slot);
        self.emit_cursor_advance(ctx, cursor, c16);
        self.sink.build_br(hdr_bb);

        // 6. Rewind to the exact last `start` boundary and execute the original scalar loop!
        self.sink.position_at_end(rewind_bb);
        ctx.current_bb = rewind_bb;
        ctx.terminated = false;
        let pending_to_rewind = self.sink.build_load(usize_ty, pending_slot, "bha_rew");
        self.emit_cursor_rewind(ctx, cursor, pending_to_rewind);

        // Emit the exact original scalar `IirInstView::Loop` without re-entering `scan_loop_emit`.
        let prev_skip = ctx.skip_scan_loop_id.replace(loop_id);
        let res = self.emit_inst(ctx, loop_id)?;
        ctx.skip_scan_loop_id = prev_skip;
        let _ = (label, body, inst_ty);
        Ok(res)
    }

    /// Emits Mode 2a (Proposal 0008 §3): mechanically synthesized & product-proven 3-table
    /// `<16 x i8>` SIMD block validator (`prev_hi[p>>4] & prev_lo[p&15] & curr_hi[x>>4]`)
    /// with self-loop ASCII fast-skip and exact `pending_len` rollback to the original scalar loop!
    #[allow(clippy::too_many_arguments)]
    fn emit_three_table_simd_loop(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        loop_id: IirId,
        label: LocalIdx,
        body: IirId,
        inst_ty: LlvmTypeId,
        cursor: CursorKind,
        validator: &ThreeTableValidator,
    ) -> Result<LlvmValId, EmitError> {
        let ptr_bits = self.fcu.target_pointer_bits;
        let usize_ty = self.sink.define_type(LlvmTypeDesc::Int(ptr_bits));
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        let i16_ty = self.sink.define_type(LlvmTypeDesc::Int(16));
        let v16i8_ty = self.sink.define_type(LlvmTypeDesc::Vector {
            elem: i8_ty,
            len: SIMD_BLOCK_WIDTH,
        });

        let c0_usize = self.sink.const_int(usize_ty, 0, false);
        let c1_usize = self.sink.const_int(usize_ty, 1, false);
        let c2_usize = self.sink.const_int(usize_ty, 2, false);
        let c3_usize = self.sink.const_int(usize_ty, 3, false);
        let c16_usize = self
            .sink
            .const_int(usize_ty, SIMD_BLOCK_WIDTH as u64, false);
        let c0_i16 = self.sink.const_int(i16_ty, 0, false);
        let all_ones_i16 = self.sink.const_int(i16_ty, 0xFFFF, false);
        let sentinel_vec = self.const_splat_u8(i8_ty, validator.boundary_sentinel);

        // Allocate entry-hoisted carry slots: previous 16-byte block (for `vpalignr` shifts)
        // and exact trailing `pending_len` back to the latest verified `start` boundary.
        let prev_blk_slot = self.sink.build_alloca(v16i8_ty, "tt_prev_blk");
        let pending_slot = self.sink.build_alloca(usize_ty, "tt_pend");
        self.sink.build_store(sentinel_vec, prev_blk_slot);
        self.sink.build_store(c0_usize, pending_slot);

        let hdr_lbl = self.fresh_label("tt_hdr");
        let load_lbl = self.fresh_label("tt_load");
        let fast_lbl = self.fresh_label("tt_fast");
        let slow_lbl = self.fresh_label("tt_slow");
        let advance_lbl = self.fresh_label("tt_adv");
        let rewind_lbl = self.fresh_label("tt_rewind");

        let hdr_bb = self.sink.append_block(ctx.func, &hdr_lbl);
        let load_bb = self.sink.append_block(ctx.func, &load_lbl);
        let fast_bb = self.sink.append_block(ctx.func, &fast_lbl);
        let slow_bb = self.sink.append_block(ctx.func, &slow_lbl);
        let advance_bb = self.sink.append_block(ctx.func, &advance_lbl);
        let rewind_bb = self.sink.append_block(ctx.func, &rewind_lbl);

        self.sink.build_br(hdr_bb);

        // 1. Header: guard `rem >= 16`.
        self.sink.position_at_end(hdr_bb);
        ctx.current_bb = hdr_bb;
        ctx.terminated = false;
        let (block_ptr, has_16) = self.emit_cursor_block_guard(ctx, cursor);
        self.sink.build_cond_br(has_16, load_bb, rewind_bb);

        // 2. Load 16-byte chunk & check self-loop ASCII fast-skip when `pending == 0`.
        self.sink.position_at_end(load_bb);
        ctx.current_bb = load_bb;
        ctx.terminated = false;
        let block = self
            .sink
            .build_load_aligned(v16i8_ty, block_ptr, 1, "tt_blk");
        let pend_in = self.sink.build_load(usize_ty, pending_slot, "tt_pin");
        let at_start = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, pend_in, c0_usize, "tt_at0");
        let sl_v = self.emit_byte_classifier_vec16(block, &validator.self_loop_plan);
        let sl_bits = self.sink.build_bitcast(sl_v, i16_ty, "tt_slb");
        let all_sl = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, sl_bits, all_ones_i16, "tt_allsl");
        let can_fast = self.sink.build_and(at_start, all_sl, "tt_fastok");
        self.sink.build_cond_br(can_fast, fast_bb, slow_bb);

        // 3. Fast path: pure self-loop block (e.g. 16 ASCII bytes).
        self.sink.position_at_end(fast_bb);
        ctx.current_bb = fast_bb;
        ctx.terminated = false;
        self.sink.build_store(block, prev_blk_slot);
        self.sink.build_store(c0_usize, pending_slot);
        self.emit_cursor_advance(ctx, cursor, c16_usize);
        self.sink.build_br(hdr_bb);

        // 4. Slow (multi-byte) path: 3-table nibble lookup + 2/3-byte continuation pair check.
        self.sink.position_at_end(slow_bb);
        ctx.current_bb = slow_bb;
        ctx.terminated = false;
        let prev_blk = self.sink.build_load(v16i8_ty, prev_blk_slot, "tt_pblk");

        let p1_mask: [u32; 16] = [
            15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30,
        ];
        let p2_mask: [u32; 16] = [
            14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29,
        ];
        let p3_mask: [u32; 16] = [
            13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28,
        ];

        let prev1 = self
            .sink
            .build_shuffle_vector(prev_blk, block, &p1_mask, "tt_p1");
        let prev2 = self
            .sink
            .build_shuffle_vector(prev_blk, block, &p2_mask, "tt_p2");
        let prev3 = self
            .sink
            .build_shuffle_vector(prev_blk, block, &p3_mask, "tt_p3");

        let c4 = self.const_splat_u8(i8_ty, 4);
        let c0f = self.const_splat_u8(i8_ty, 0x0F);
        let p1_hi = self.sink.build_lshr(prev1, c4, "tt_p1hi");
        let p1_lo = self.sink.build_and(prev1, c0f, "tt_p1lo");
        let cur_hi = self.sink.build_lshr(block, c4, "tt_curhi");

        let tbl_phi = self.const_vec_u8_table(i8_ty, &validator.prev_hi);
        let tbl_plo = self.const_vec_u8_table(i8_ty, &validator.prev_lo);
        let tbl_chi = self.const_vec_u8_table(i8_ty, &validator.curr_hi);

        let f_phi = self.sink.build_vec_u8_lut16(tbl_phi, p1_hi, "tt_t1");
        let f_plo = self.sink.build_vec_u8_lut16(tbl_plo, p1_lo, "tt_t2");
        let f_chi = self.sink.build_vec_u8_lut16(tbl_chi, cur_hi, "tt_t3");
        let f_12 = self.sink.build_and(f_phi, f_plo, "tt_f12");
        let flags = self.sink.build_and(f_12, f_chi, "tt_flags");

        let exp2 = self.emit_byte_classifier_vec16(prev2, &validator.lead3_plan);
        let exp3 = self.emit_byte_classifier_vec16(prev3, &validator.lead4_plan);
        let exp_pair = self.sink.build_or(exp2, exp3, "tt_expp");
        let pair_v = self.const_splat_u8(i8_ty, ThreeTableValidator::PAIR_BIT);
        let zero_v = self.const_splat_u8(i8_ty, 0);
        let expected = self.sink.build_select(exp_pair, pair_v, zero_v, "tt_exp");

        let bad_v = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, flags, expected, "tt_badv");
        let bad_bits = self.sink.build_bitcast(bad_v, i16_ty, "tt_badb");
        let has_err = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, bad_bits, c0_i16, "tt_err");
        self.sink.build_cond_br(has_err, rewind_bb, advance_bb);

        // 5. Block valid! Store carry block, compute exact branchless `new_pend`, advance 16 bytes.
        self.sink.position_at_end(advance_bb);
        ctx.current_bb = advance_bb;
        ctx.terminated = false;
        self.sink.build_store(block, prev_blk_slot);

        let bm1 = self.sink.build_extract_element(block, 15, "tt_bm1");
        let bm2 = self.sink.build_extract_element(block, 14, "tt_bm2");
        let bm3 = self.sink.build_extract_element(block, 13, "tt_bm3");

        let is_p1 = self.emit_byte_classifier_scalar(bm1, &validator.lead_or_dead_plan);
        let is_p2 = self.emit_byte_classifier_scalar(bm2, &validator.lead3_plan);
        let is_p3 = self.emit_byte_classifier_scalar(bm3, &validator.lead4_plan);

        let p_sel3 = self.sink.build_select(is_p3, c3_usize, c0_usize, "tt_ps3");
        let p_sel2 = self.sink.build_select(is_p2, c2_usize, p_sel3, "tt_ps2");
        let new_pend = self.sink.build_select(is_p1, c1_usize, p_sel2, "tt_ps1");

        self.sink.build_store(new_pend, pending_slot);
        self.emit_cursor_advance(ctx, cursor, c16_usize);
        self.sink.build_br(hdr_bb);

        // 6. Lossless rollback to latest verified `start` boundary and run original scalar loop!
        self.sink.position_at_end(rewind_bb);
        ctx.current_bb = rewind_bb;
        ctx.terminated = false;
        let pend_to_rewind = self.sink.build_load(usize_ty, pending_slot, "tt_rew");
        self.emit_cursor_rewind(ctx, cursor, pend_to_rewind);

        let prev_skip = ctx.skip_scan_loop_id.replace(loop_id);
        let res = self.emit_inst(ctx, loop_id)?;
        ctx.skip_scan_loop_id = prev_skip;
        let _ = (label, body, inst_ty);
        Ok(res)
    }
}

pub(super) fn collect_mutated_locals_in_subtree_pub(
    unit: &IirUnit,
    root: IirId,
    out: &mut FxHashSet<LocalIdx>,
) {
    collect_mutated_locals_in_subtree(unit, root, out);
}

fn collect_mutated_locals_in_subtree(unit: &IirUnit, root: IirId, out: &mut FxHashSet<LocalIdx>) {
    let mut stack = vec![root];
    let mut visited = FxHashSet::default();
    while let Some(id) = stack.pop() {
        if !id.is_some() || !visited.insert(id) {
            continue;
        }
        let Some(v) = unit.inst_view(id) else {
            continue;
        };
        match v {
            IirInstView::AssignLocal { root: loc, value }
            | IirInstView::AssignPlace {
                root: loc, value, ..
            }
            | IirInstView::BitAssign {
                root: loc, value, ..
            }
            | IirInstView::BitUpdate {
                root: loc, value, ..
            } => {
                out.insert(loc);
                stack.push(value);
            }
            IirInstView::Block { stmts, result } => {
                stack.extend(stmts);
                stack.push(result);
            }
            IirInstView::CleanupScope { body, drops, .. } => {
                stack.push(body);
                stack.extend(drops);
            }
            IirInstView::UnsafeScope(body)
            | IirInstView::Loop { body, .. }
            | IirInstView::Discard(body)
            | IirInstView::Not(body)
            | IirInstView::IntNeg(body)
            | IirInstView::FloatNeg(body)
            | IirInstView::Return(body)
            | IirInstView::OptionalPresent(body)
            | IirInstView::ReadPtr(body)
            | IirInstView::AddressOf(body)
            | IirInstView::Let { value: body, .. }
            | IirInstView::UnaryConv { operand: body, .. }
            | IirInstView::BitSlice { value: body, .. }
            | IirInstView::Field { value: body, .. }
            | IirInstView::AnonField { value: body, .. }
            | IirInstView::ErrorWrap { value: body, .. } => stack.push(body),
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
            IirInstView::And(l, r)
            | IirInstView::Or(l, r)
            | IirInstView::BitEq(l, r)
            | IirInstView::BitConcat(l, r)
            | IirInstView::BitIndex(l, r)
            | IirInstView::WritePtr {
                pointer: l,
                value: r,
            }
            | IirInstView::ScalarCmp {
                left: l, right: r, ..
            }
            | IirInstView::IntBinary {
                left: l, right: r, ..
            }
            | IirInstView::FloatBinary {
                left: l, right: r, ..
            } => {
                stack.push(l);
                stack.push(r);
            }
            IirInstView::Match {
                value: scrutinee,
                arms,
                ..
            }
            | IirInstView::ErrorElim {
                value: scrutinee,
                arms,
                ..
            } => {
                stack.push(scrutinee);
                for arm in arms {
                    stack.push(arm.guard);
                    stack.push(arm.body);
                }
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
            IirInstView::Intrinsic { inputs, .. } => stack.extend(inputs),
            IirInstView::Tuple(xs)
            | IirInstView::Array(xs)
            | IirInstView::Record { fields: xs, .. }
            | IirInstView::AnonRecord(xs)
            | IirInstView::Variant { fields: xs, .. } => stack.extend(xs),
            IirInstView::UnionInit { value, .. }
            | IirInstView::EnumVariantIndex { pointer: value } => stack.push(value),
            _ => {}
        }
    }
}

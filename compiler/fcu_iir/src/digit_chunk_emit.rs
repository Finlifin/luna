//! Mechanical decimal chunked multiply-add loop reduction (Proposal 0007 §6.4).
//!
//! General, name-independent IIR loop lifter for monotonic decimal digit-accumulation loops:
//! - Recognizes byte-cursor loops (pointer cursor `p < end` / `end.byte_diff(p) > 0`, or
//!   index cursor `i < len` over `*u8`, `Slice<u8>`, or `str`) that mutate ONLY the cursor
//!   and a single unsigned integer accumulator `acc` (`u32`, `u64`, `usize`, or `u128`).
//! - Symbolically verifies all 256 byte values on one iteration:
//!   - Every non-digit byte (`b ∉ '0'..='9'`) exits (`break` or `return`) with zero mutations
//!     to `acc` or `cursor` and zero side effects.
//!   - Every digit byte (`b ∈ '0'..='9'`, `d = b - 48`) advances `cursor += 1` and updates
//!     `acc = acc * 10 + d`, either wrapping or guarded by a uniform unsigned upper-bound
//!     overflow check (`acc <= (limit - d) / 10` or `acc < limit/10 || (acc == limit/10 && d <= limit%10)`).
//! - Emits a `rem >= 8`-guarded 8-digit SWAR pre-loop (`digit_chunk_hdr`):
//!   1. Unaligned `load i64, ptr p, align 1` on little-endian targets only.
//!   2. Mathematically exact carry-free 8-byte ASCII digit validation:
//!      `(w & 0xF0F0_F0F0_F0F0_F0F0) == 0x3030_3030_3030_3030` AND
//!      `(((w & 0x0F0F_0F0F_0F0F_0F0F) + 0x0606_0606_0606_0606) & 0x1010_1010_1010_1010) == 0`.
//!   3. 3-level parallel tree multiply-add (`(n, a) ⊗ (m, b) = (n + m, a × 10^m + b)`):
//!      4×2-digit (`* 10`) -> 2×4-digit (`* 100`) -> 1×8-digit (`* 10000`) -> `chunk8 ∈ [0, 99_999_999]`.
//!   4. When overflow-checked against upper bound `limit`: verifies
//!      `chunk8 <= limit && acc <= (limit - chunk8) / 100_000_000`.
//!   5. Updates `acc = acc * 100_000_000 + chunk8; cursor += 8`.
//! - On any non-digit, `< 8` tail, or impending overflow, drops losslessly into the exact
//!   original scalar loop to preserve exact error offsets, overflow traps, and return values.

use rustc_hash::{FxHashMap, FxHashSet};

use super::*;
use crate::mono::RuntimeEnvShapeId;

const MAX_DIGIT_PROBE_STEPS: usize = 512;

const MAX_DIGIT_CALL_DEPTH: usize = 8;

const POW10_8: u64 = 100_000_000;

#[derive(Clone, Copy, Debug)]
enum DigitBufferBase {
    PtrLocal(LocalIdx),
    SliceLocal(LocalIdx),
    StrLocal(LocalIdx),
}

#[derive(Clone, Copy, Debug)]
enum DigitCursorKind {
    Pointer {
        cursor: LocalIdx,
        end: LocalIdx,
    },
    Index {
        cursor: LocalIdx,
        len: LocalIdx,
        base: DigitBufferBase,
        idx_bits: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverflowLimit {
    /// Wrapping unsigned arithmetic (`acc = acc.wrapping_mul(10).wrapping_add(d)`).
    Wrapping,
    /// Constant unsigned upper bound `limit` (`acc <= (limit - d) / 10`).
    Const(u128),
    /// Loop-invariant unsigned local upper bound `limit_loc`.
    Local(LocalIdx),
}

#[derive(Clone, Copy, Debug)]
struct DigitChunkPlan {
    cursor: DigitCursorKind,
    acc_local: LocalIdx,
    acc_bits: u32,
    limit: OverflowLimit,
}

/// Symbolic value tracked during single-iteration digit-loop verification.
#[derive(Clone, Debug, PartialEq, Eq)]
enum DVal {
    Unit,
    Int {
        bits: u128,
        width: u32,
        signed: bool,
    },
    /// A loop-invariant pointer or its integer address, before adding the cursor.
    BasePtr(u32),
    BaseAddr(u32),
    /// The current (unknown) index, or its successor. Neither is a constant.
    Index,
    NextIndex,
    /// Buffer pointer at `cursor + offset`.
    Ptr {
        base_id: u32,
        offset: i64,
    },
    PtrEnd {
        base_id: u32,
    },
    Addr {
        base_id: u32,
        offset: i64,
    },
    AddrEnd {
        base_id: u32,
    },
    /// Remaining buffer length `>= 1` (symbolic `rem - delta`).
    RemMinus(i64),
    /// Symbolic affine expression `scale * acc + addend` (in unsigned `acc_bits`).
    AccAffine {
        scale: u128,
        addend: u128,
        width: u32,
    },
    /// Loop-invariant symbolic local value (e.g. runtime `limit` local).
    InvLocal {
        local: LocalIdx,
        width: u32,
    },
    /// Symbolic `(limit - sub_const)` for overflow bound recognition.
    LimitMinus {
        limit_local: LocalIdx,
        sub: u128,
        width: u32,
    },
    /// Symbolic `(limit - sub_const) / div_const` for overflow bound recognition.
    LimitMinusDiv {
        limit_local: LocalIdx,
        sub: u128,
        div: u128,
        width: u32,
    },
    /// Exact overflow predicate `acc > (limit - sub) / div` (or its negation `acc <= ...`).
    OverflowPred {
        limit_local: LocalIdx,
        sub: u128,
        div: u128,
        /// `true` => predicate holds when OVERFLOWING (`acc > bound`);
        /// `false` => predicate holds when SAFE (`acc <= bound`).
        is_overflow: bool,
    },
    /// Equality check `acc == limit_div10` for split `acc > limit/10 || (acc == limit/10 && d > limit%10)` guards.
    AccEqConst(u128),
    /// Overflow check `acc > c` (`is_overflow = true`) or `acc <= c` (`is_overflow = false`).
    AccCmpConst {
        bound: u128,
        is_overflow: bool,
    },
    OptionalPresent(Box<DVal>),
    OptionalAbsent,
    Struct(Vec<DVal>),
    Unknown,
}

enum DFlow {
    Normal(DVal),
    ReturnVal(DVal),
    BreakLoop,
    ContinueLoop,
    Return,
    Bail,
}

type DigitUnitMap = FxHashMap<(DeclId, Vec<TermId>, RuntimeEnvShapeId), usize>;

fn lookup_digit_unit(fcu: &Fcu, map: &DigitUnitMap, key: crate::MonoKey) -> Option<usize> {
    let args = fcu.pool.term_slice(key.type_args).to_vec();
    map.get(&(key.decl, args, key.env_shape)).copied()
}

struct DigitLoopEval<'a, 'u> {
    fcu: &'a Fcu,
    all_units: &'u [IirUnit],
    unit_by_key: &'u DigitUnitMap,
    loop_label: LocalIdx,
    cursor_local: LocalIdx,
    acc_local: LocalIdx,
    acc_bits: u32,
    primary_base_id: u32,
    byte0: u8,
    steps_left: usize,
    cursor_offset: i64,
    cursor_assigned: bool,
    acc_update: Option<(u128, u128)>,
    observed_limit: Option<OverflowLimit>,
    mutated_other_local: bool,
    had_side_effect: bool,
    observed_base_id: Option<u32>,
    read_beyond_0: bool,
}

impl<'a, 'u> DigitLoopEval<'a, 'u> {
    fn eval_root(
        &mut self,
        unit: &IirUnit,
        stmts: &[IirId],
        tail: IirId,
        mut locals: Vec<DVal>,
    ) -> DFlow {
        for &s in stmts {
            match self.eval_inst(unit, s, &mut locals, 0) {
                DFlow::Normal(_) => {}
                other => return other,
            }
        }
        if tail.is_some() {
            self.eval_inst(unit, tail, &mut locals, 0)
        } else {
            DFlow::Normal(DVal::Unit)
        }
    }

    fn read_byte(&mut self, base_id: u32, ty: TermId) -> DFlow {
        if int_term_layout(self.fcu, ty) != Some((8, false))
            || self.observed_base_id.is_some_and(|prev| prev != base_id)
        {
            return DFlow::Bail;
        }
        self.observed_base_id = Some(base_id);
        DFlow::Normal(DVal::Int {
            bits: self.byte0 as u128,
            width: 8,
            signed: false,
        })
    }

    fn eval_inst(
        &mut self,
        unit: &IirUnit,
        id: IirId,
        locals: &mut Vec<DVal>,
        depth: usize,
    ) -> DFlow {
        if !id.is_some() {
            return DFlow::Normal(DVal::Unit);
        }
        if self.steps_left == 0 || depth > MAX_DIGIT_CALL_DEPTH {
            return DFlow::Bail;
        }
        self.steps_left -= 1;

        let Some(view) = unit.inst_view(id) else {
            return DFlow::Bail;
        };
        let inst_ty = unwrap_value_term(self.fcu, unit.tys[id.index()].core);

        match view {
            IirInstView::Unit => DFlow::Normal(DVal::Unit),
            IirInstView::LitBool(b) => DFlow::Normal(DVal::Int {
                bits: u128::from(b),
                width: 1,
                signed: false,
            }),
            IirInstView::LitU64(v) => {
                let (w, s) = int_term_layout(self.fcu, inst_ty).unwrap_or((64, false));
                DFlow::Normal(DVal::Int {
                    bits: mask_bits_u128(v as u128, w),
                    width: w,
                    signed: s,
                })
            }
            IirInstView::LitI64(v) => {
                let (w, s) = int_term_layout(self.fcu, inst_ty).unwrap_or((64, true));
                DFlow::Normal(DVal::Int {
                    bits: mask_bits_u128(v as i128 as u128, w),
                    width: w,
                    signed: s,
                })
            }
            IirInstView::LitConstTerm(t) => match self.eval_const_term(t, inst_ty) {
                Some(v) => DFlow::Normal(v),
                None => DFlow::Bail,
            },
            IirInstView::Local(loc) => {
                let v = locals.get(loc.index()).cloned().unwrap_or(DVal::Unknown);
                DFlow::Normal(v)
            }
            IirInstView::UnsafeScope(inner) => self.eval_inst(unit, inner, locals, depth),
            IirInstView::CleanupScope { body, drops, .. } if drops.is_empty() => {
                self.eval_inst(unit, body, locals, depth)
            }
            IirInstView::Discard(inner) => match self.eval_inst(unit, inner, locals, depth) {
                DFlow::Normal(_) => DFlow::Normal(DVal::Unit),
                other => other,
            },
            IirInstView::Block { stmts, result } => {
                for s in stmts {
                    match self.eval_inst(unit, s, locals, depth) {
                        DFlow::Normal(_) => {}
                        other => return other,
                    }
                }
                if result.is_some() {
                    self.eval_inst(unit, result, locals, depth)
                } else {
                    DFlow::Normal(DVal::Unit)
                }
            }
            IirInstView::Let { binding, value } => {
                let val = match self.eval_inst(unit, value, locals, depth) {
                    DFlow::Normal(v) => v,
                    other => return other,
                };
                if binding.index() < locals.len() {
                    locals[binding.index()] = val;
                }
                DFlow::Normal(DVal::Unit)
            }
            IirInstView::AssignLocal { root, value } => {
                let val = match self.eval_inst(unit, value, locals, depth) {
                    DFlow::Normal(v) => v,
                    other => return other,
                };
                if depth == 0 && root == self.cursor_local {
                    match val {
                        DVal::Ptr { base_id, offset } if base_id == self.primary_base_id => {
                            self.cursor_offset = offset;
                            self.cursor_assigned = true;
                        }
                        DVal::NextIndex => {
                            self.cursor_offset = 1;
                            self.cursor_assigned = true;
                        }
                        _ => return DFlow::Bail,
                    }
                } else if depth == 0 && root == self.acc_local {
                    match val {
                        DVal::AccAffine {
                            scale,
                            addend,
                            width,
                        } if width == self.acc_bits => {
                            self.acc_update = Some((scale, addend));
                        }
                        _ => return DFlow::Bail,
                    }
                } else if depth == 0 {
                    self.mutated_other_local = true;
                }
                if root.index() < locals.len() {
                    locals[root.index()] = val;
                }
                DFlow::Normal(DVal::Unit)
            }
            IirInstView::Break(lbl) => {
                if depth == 0 && lbl == self.loop_label {
                    DFlow::BreakLoop
                } else {
                    DFlow::Bail
                }
            }
            IirInstView::Continue(lbl) => {
                if depth == 0 && lbl == self.loop_label {
                    DFlow::ContinueLoop
                } else {
                    DFlow::Bail
                }
            }
            IirInstView::Return(ret_expr) => {
                if depth == 0 {
                    DFlow::Return
                } else if ret_expr.is_some() {
                    match self.eval_inst(unit, ret_expr, locals, depth) {
                        DFlow::Normal(v) | DFlow::ReturnVal(v) => DFlow::ReturnVal(v),
                        other => other,
                    }
                } else {
                    DFlow::ReturnVal(DVal::Unit)
                }
            }
            IirInstView::Not(inner) => match self.eval_inst(unit, inner, locals, depth) {
                DFlow::Normal(DVal::Int { bits, width: 1, .. }) => DFlow::Normal(DVal::Int {
                    bits: u128::from(bits == 0),
                    width: 1,
                    signed: false,
                }),
                DFlow::Normal(DVal::OverflowPred {
                    limit_local,
                    sub,
                    div,
                    is_overflow,
                }) => DFlow::Normal(DVal::OverflowPred {
                    limit_local,
                    sub,
                    div,
                    is_overflow: !is_overflow,
                }),
                DFlow::Normal(DVal::AccCmpConst { bound, is_overflow }) => {
                    DFlow::Normal(DVal::AccCmpConst {
                        bound,
                        is_overflow: !is_overflow,
                    })
                }
                DFlow::Normal(_) => DFlow::Bail,
                other => other,
            },
            IirInstView::And(l, r) => {
                let lv = match self.eval_inst(unit, l, locals, depth) {
                    DFlow::Normal(v) => v,
                    other => return other,
                };
                match lv {
                    DVal::Int {
                        bits: 0, width: 1, ..
                    } => DFlow::Normal(lv),
                    DVal::Int {
                        bits: 1, width: 1, ..
                    } => self.eval_inst(unit, r, locals, depth),
                    // `acc == limit_div10 && d > limit_rem10`
                    DVal::AccEqConst(div10) => {
                        let rv = match self.eval_inst(unit, r, locals, depth) {
                            DFlow::Normal(v) => v,
                            other => return other,
                        };
                        match rv {
                            DVal::Int {
                                bits: 0, width: 1, ..
                            } => DFlow::Normal(rv),
                            DVal::Int {
                                bits: 1, width: 1, ..
                            } => {
                                // Only overflows when `acc >= div10` (combined with outer `acc > div10`).
                                DFlow::Normal(DVal::AccCmpConst {
                                    bound: div10.saturating_sub(1),
                                    is_overflow: true,
                                })
                            }
                            _ => DFlow::Bail,
                        }
                    }
                    _ => DFlow::Bail,
                }
            }
            IirInstView::Or(l, r) => {
                let lv = match self.eval_inst(unit, l, locals, depth) {
                    DFlow::Normal(v) => v,
                    other => return other,
                };
                match lv {
                    DVal::Int {
                        bits: 1, width: 1, ..
                    } => DFlow::Normal(lv),
                    DVal::Int {
                        bits: 0, width: 1, ..
                    } => self.eval_inst(unit, r, locals, depth),
                    // `acc > limit_div10 || (acc == limit_div10 && d > limit_rem10)`
                    DVal::AccCmpConst {
                        bound,
                        is_overflow: true,
                    } => {
                        let rv = match self.eval_inst(unit, r, locals, depth) {
                            DFlow::Normal(v) => v,
                            other => return other,
                        };
                        match rv {
                            DVal::Int {
                                bits: 0, width: 1, ..
                            } => {
                                // `d <= limit_rem10`: exact overflow condition is `acc > bound`.
                                DFlow::Normal(DVal::AccCmpConst {
                                    bound,
                                    is_overflow: true,
                                })
                            }
                            DVal::AccCmpConst {
                                bound: b2,
                                is_overflow: true,
                            } if b2 + 1 == bound => {
                                // `d > limit_rem10`: overflows when `acc >= bound`, i.e., `acc > bound - 1`.
                                DFlow::Normal(DVal::AccCmpConst {
                                    bound: b2,
                                    is_overflow: true,
                                })
                            }
                            _ => DFlow::Bail,
                        }
                    }
                    _ => DFlow::Bail,
                }
            }
            IirInstView::If {
                cond,
                then_br,
                else_br,
            } => {
                let cv = match self.eval_inst(unit, cond, locals, depth) {
                    DFlow::Normal(v) => v,
                    other => return other,
                };
                match cv {
                    DVal::Int { bits, width: 1, .. } => {
                        if bits != 0 {
                            self.eval_inst(unit, then_br, locals, depth)
                        } else if else_br.is_some() {
                            self.eval_inst(unit, else_br, locals, depth)
                        } else {
                            DFlow::Normal(DVal::Unit)
                        }
                    }
                    DVal::OverflowPred {
                        limit_local,
                        sub,
                        div: 10,
                        is_overflow,
                    } if depth == 0 && sub == self.byte0.saturating_sub(b'0') as u128 => {
                        let (ov_br, ok_br) = if is_overflow {
                            (then_br, else_br)
                        } else {
                            (else_br, then_br)
                        };
                        // Verify overflow branch exits cleanly without mutating `acc` or `cursor`!
                        if !self.verify_clean_exit_branch(unit, ov_br, locals) {
                            return DFlow::Bail;
                        }
                        let lim = OverflowLimit::Local(limit_local);
                        if let Some(prev) = self.observed_limit {
                            if prev != lim {
                                return DFlow::Bail;
                            }
                        } else {
                            self.observed_limit = Some(lim);
                        }
                        if ok_br.is_some() {
                            self.eval_inst(unit, ok_br, locals, depth)
                        } else {
                            DFlow::Normal(DVal::Unit)
                        }
                    }
                    DVal::AccCmpConst { bound, is_overflow } if depth == 0 => {
                        let (ov_br, ok_br) = if is_overflow {
                            (then_br, else_br)
                        } else {
                            (else_br, then_br)
                        };
                        if !self.verify_clean_exit_branch(unit, ov_br, locals) {
                            return DFlow::Bail;
                        }
                        // Exact bound for digit `d`: `acc > bound` <-> `acc > (limit - d) / 10`.
                        // We record `bound` via a synthetic constant limit encoded as
                        // `bound * 10 + d`? Wait: we know exact `limit` only across all 10 digits!
                        // Encode `bound` directly as `Const(bound)`? Better: for `d = 0..=9`,
                        // `bound(d) = (limit - d) / 10` uniquely determines `limit` when checked
                        // across all 10 digits — handled below by reconstructing `limit`!
                        let d = self.byte0.saturating_sub(b'0') as u128;
                        // Check if `bound * 10 + 9 + d`? No, record exact per-digit max safe `acc`:
                        // Here we only allow exact `OverflowPred` or `bound` where `bound * 10 + 9`
                        // fits in `acc_bits`; store `(bound, d)` via `Const(bound)` ONLY if verified
                        // by caller. For simplicity & 100% soundness, handle exact `AccCmpConst`
                        // only when `bound` is `(limit - d) / 10` for `limit = u32::MAX / u64::MAX / u128::MAX`!
                        let max_for_width: u128 = if self.acc_bits >= 128 {
                            u128::MAX
                        } else {
                            (1u128 << self.acc_bits) - 1
                        };
                        let candidates = [
                            max_for_width,
                            i64::MAX as u128,
                            (i64::MAX as u128) + 1,
                            i32::MAX as u128,
                            (i32::MAX as u128) + 1,
                            i128::MAX as u128,
                            (i128::MAX as u128) + 1,
                        ];
                        let matched_lim = candidates.into_iter().find(|&lim| {
                            lim <= max_for_width && lim >= d && (lim - d) / 10 == bound
                        });
                        let Some(lim_val) = matched_lim else {
                            return DFlow::Bail;
                        };
                        let lim = OverflowLimit::Const(lim_val);
                        if let Some(prev) = self.observed_limit {
                            if prev != lim {
                                return DFlow::Bail;
                            }
                        } else {
                            self.observed_limit = Some(lim);
                        }
                        if ok_br.is_some() {
                            self.eval_inst(unit, ok_br, locals, depth)
                        } else {
                            DFlow::Normal(DVal::Unit)
                        }
                    }
                    _ => DFlow::Bail,
                }
            }
            IirInstView::ReadPtr(ptr_expr) => {
                let pv = match self.eval_inst(unit, ptr_expr, locals, depth) {
                    DFlow::Normal(v) => v,
                    other => return other,
                };
                match pv {
                    DVal::Ptr { base_id, offset: 0 } => self.read_byte(base_id, inst_ty),
                    DVal::BasePtr(_) => DFlow::Bail,
                    DVal::Ptr { .. } => {
                        self.read_beyond_0 = true;
                        DFlow::Bail
                    }
                    other => DFlow::Normal(other),
                }
            }
            IirInstView::Field { value, index, .. }
            | IirInstView::PtrField {
                pointer: value,
                index,
                ..
            }
            | IirInstView::AnonField { value, index } => {
                let sv = match self.eval_inst(unit, value, locals, depth) {
                    DFlow::Normal(v) => v,
                    other => return other,
                };
                match sv {
                    DVal::Struct(fields) => match fields.get(index as usize) {
                        Some(fv) => DFlow::Normal(fv.clone()),
                        None => DFlow::Bail,
                    },
                    _ => DFlow::Bail,
                }
            }
            IirInstView::AddressOf(inner) => match unit.inst_view(inner) {
                Some(IirInstView::Local(loc)) => {
                    let v = locals.get(loc.index()).cloned().unwrap_or(DVal::Unknown);
                    DFlow::Normal(v)
                }
                _ => DFlow::Bail,
            },
            IirInstView::UnaryConv { op, operand } => {
                let v = match self.eval_inst(unit, operand, locals, depth) {
                    DFlow::Normal(v) => v,
                    other => return other,
                };
                let (dst_w, dst_signed) = int_term_layout(self.fcu, inst_ty).unwrap_or((64, false));
                match (op, v) {
                    (
                        UnaryConvOp::PrimitiveConvert
                        | UnaryConvOp::BitConvert
                        | UnaryConvOp::TakeBits
                        | UnaryConvOp::IntegerRepresentation
                        | UnaryConvOp::TryIntegerConvert
                        | UnaryConvOp::NewtypeConvert
                        | UnaryConvOp::Snapshot,
                        DVal::Int {
                            bits,
                            width,
                            signed,
                        },
                    ) => {
                        let out = if dst_w > width && signed && op == UnaryConvOp::PrimitiveConvert
                        {
                            let shift = 128 - width;
                            let sext = ((bits << shift) as i128) >> shift;
                            mask_bits_u128(sext as u128, dst_w)
                        } else {
                            mask_bits_u128(bits, dst_w)
                        };
                        DFlow::Normal(DVal::Int {
                            bits: out,
                            width: dst_w,
                            signed: dst_signed,
                        })
                    }
                    (
                        UnaryConvOp::BitConvert | UnaryConvOp::TakeBits | UnaryConvOp::Snapshot,
                        DVal::AccAffine {
                            scale,
                            addend,
                            width,
                        },
                    ) if width == dst_w => DFlow::Normal(DVal::AccAffine {
                        scale,
                        addend,
                        width,
                    }),
                    (
                        UnaryConvOp::PrimitiveConvert | UnaryConvOp::IntegerRepresentation,
                        DVal::RemMinus(d),
                    ) => DFlow::Normal(DVal::RemMinus(d)),
                    _ => DFlow::Bail,
                }
            }
            IirInstView::IntBinary { op, left, right } => {
                let lv = match self.eval_inst(unit, left, locals, depth) {
                    DFlow::Normal(v) => v,
                    other => return other,
                };
                let rv = match self.eval_inst(unit, right, locals, depth) {
                    DFlow::Normal(v) => v,
                    other => return other,
                };
                self.eval_int_binop(op, lv, rv, inst_ty)
            }
            IirInstView::ScalarCmp { op, left, right } => {
                let lv = match self.eval_inst(unit, left, locals, depth) {
                    DFlow::Normal(v) => v,
                    other => return other,
                };
                let rv = match self.eval_inst(unit, right, locals, depth) {
                    DFlow::Normal(v) => v,
                    other => return other,
                };
                let int_op = match op {
                    ScalarCmpOp::Eq => IntegerOp::Equal,
                    ScalarCmpOp::Ne => IntegerOp::NotEqual,
                    ScalarCmpOp::Lt => IntegerOp::Less,
                    ScalarCmpOp::Le => IntegerOp::LessEqual,
                    ScalarCmpOp::Gt => IntegerOp::Greater,
                    ScalarCmpOp::Ge => IntegerOp::GreaterEqual,
                };
                self.eval_int_binop(int_op, lv, rv, TermId::BOOL)
            }
            IirInstView::OptionalPresent(inner) => match self.eval_inst(unit, inner, locals, depth)
            {
                DFlow::Normal(v) => DFlow::Normal(DVal::OptionalPresent(Box::new(v))),
                other => other,
            },
            IirInstView::OptionalAbsent => DFlow::Normal(DVal::OptionalAbsent),
            IirInstView::Match { value, arms, .. } => {
                let sv = match self.eval_inst(unit, value, locals, depth) {
                    DFlow::Normal(v) => v,
                    other => return other,
                };
                for arm in arms {
                    let mut bound: Vec<(LocalIdx, DVal)> = Vec::new();
                    let Some(matched) = self.match_pat(unit, arm.pattern, &sv, &mut bound) else {
                        return DFlow::Bail;
                    };
                    if matched {
                        for (loc, val) in bound {
                            if loc.index() < locals.len() {
                                locals[loc.index()] = val;
                            }
                        }
                        if arm.guard.is_some() {
                            match self.eval_inst(unit, arm.guard, locals, depth) {
                                DFlow::Normal(DVal::Int { bits, width: 1, .. }) if bits != 0 => {}
                                DFlow::Normal(DVal::Int {
                                    bits: 0, width: 1, ..
                                }) => continue,
                                _ => return DFlow::Bail,
                            }
                        }
                        return self.eval_inst(unit, arm.body, locals, depth);
                    }
                }
                DFlow::Bail
            }
            IirInstView::CallDirect {
                callee_idx, args, ..
            } => {
                let mut arg_vals = Vec::with_capacity(args.len());
                for a in args {
                    match self.eval_inst(unit, a, locals, depth) {
                        DFlow::Normal(v) => arg_vals.push(v),
                        other => return other,
                    }
                }
                let Some(&mono_key) = unit.callees.get(callee_idx as usize) else {
                    return DFlow::Bail;
                };
                let Some(uidx) = lookup_digit_unit(self.fcu, self.unit_by_key, mono_key) else {
                    return DFlow::Bail;
                };
                let callee = &self.all_units[uidx];
                let mut clocals = vec![DVal::Unknown; callee.locals.len()];
                for (pi, p) in callee.params.iter().enumerate() {
                    if let Some(av) = arg_vals.get(pi)
                        && p.local.index() < clocals.len()
                    {
                        clocals[p.local.index()] = av.clone();
                    }
                }
                match self.eval_inst(callee, callee.root, &mut clocals, depth + 1) {
                    DFlow::Normal(v) | DFlow::ReturnVal(v) => DFlow::Normal(v),
                    _ => DFlow::Bail,
                }
            }
            IirInstView::Intrinsic {
                variant, inputs, ..
            } => {
                let mut ivals = Vec::with_capacity(inputs.len());
                for inp in inputs {
                    match self.eval_inst(unit, inp, locals, depth) {
                        DFlow::Normal(v) => ivals.push(v),
                        other => return other,
                    }
                }
                let name = self.fcu.pool.try_sym_str(SymId(variant)).unwrap_or("");
                let short = name.rsplit('.').next().unwrap_or(name);
                match short {
                    "ptr_addr" | "addr" => match ivals.first() {
                        Some(DVal::BasePtr(b)) => DFlow::Normal(DVal::BaseAddr(*b)),
                        Some(DVal::Ptr { base_id, offset }) => DFlow::Normal(DVal::Addr {
                            base_id: *base_id,
                            offset: *offset,
                        }),
                        Some(DVal::PtrEnd { base_id }) => {
                            DFlow::Normal(DVal::AddrEnd { base_id: *base_id })
                        }
                        _ => DFlow::Bail,
                    },
                    "raw_ptr" => match ivals.last() {
                        Some(DVal::BaseAddr(b)) => DFlow::Normal(DVal::BasePtr(*b)),
                        Some(DVal::Addr { base_id, offset }) => DFlow::Normal(DVal::Ptr {
                            base_id: *base_id,
                            offset: *offset,
                        }),
                        Some(DVal::AddrEnd { base_id }) => {
                            DFlow::Normal(DVal::PtrEnd { base_id: *base_id })
                        }
                        _ => DFlow::Bail,
                    },
                    "ptr_read" | "raw_read" | "read_unaligned" => match ivals.first() {
                        Some(DVal::Ptr { base_id, offset })
                        | Some(DVal::Addr { base_id, offset })
                            if *offset == 0 =>
                        {
                            self.read_byte(*base_id, inst_ty)
                        }
                        Some(DVal::Ptr { .. }) | Some(DVal::Addr { .. }) => {
                            self.read_beyond_0 = true;
                            DFlow::Bail
                        }
                        _ => DFlow::Bail,
                    },
                    "padding_add" | "ptr_add" | "offset" => match ivals.as_slice() {
                        [DVal::BasePtr(b), DVal::Index] => DFlow::Normal(DVal::Ptr {
                            base_id: *b,
                            offset: 0,
                        }),
                        [DVal::Ptr { base_id, offset: 0 }, DVal::Int { bits: 1, .. }] => {
                            DFlow::Normal(DVal::Ptr {
                                base_id: *base_id,
                                offset: 1,
                            })
                        }
                        _ => DFlow::Bail,
                    },
                    "byte_diff" => {
                        if ivals.len() == 2 {
                            if let (
                                DVal::PtrEnd { base_id: b1 },
                                DVal::Ptr {
                                    base_id: b2,
                                    offset,
                                },
                            ) = (&ivals[0], &ivals[1])
                                && b1 == b2
                            {
                                return DFlow::Normal(DVal::RemMinus(*offset));
                            }
                        }
                        DFlow::Bail
                    }
                    "str_ptr" => match ivals.first() {
                        Some(DVal::BasePtr(b)) => DFlow::Normal(DVal::BasePtr(*b)),
                        _ => DFlow::Bail,
                    },
                    "str_byte" | "str_get_byte" => {
                        let [DVal::BasePtr(base_id), DVal::Index] = ivals.as_slice() else {
                            return DFlow::Bail;
                        };
                        let TermData::Optional(inner) = self.fcu.pool.view(inst_ty) else {
                            return DFlow::Bail;
                        };
                        match self.read_byte(*base_id, inner) {
                            DFlow::Normal(b) => DFlow::Normal(DVal::OptionalPresent(Box::new(b))),
                            other => other,
                        }
                    }
                    "assume" | "assumes" => DFlow::Normal(DVal::Unit),
                    "wrapping_add" | "add" => {
                        if ivals.len() == 2 {
                            self.eval_int_binop(
                                IntegerOp::WrappingAdd,
                                ivals[0].clone(),
                                ivals[1].clone(),
                                inst_ty,
                            )
                        } else {
                            DFlow::Bail
                        }
                    }
                    "wrapping_sub" | "sub" => {
                        if ivals.len() == 2 {
                            self.eval_int_binop(
                                IntegerOp::WrappingSubtract,
                                ivals[0].clone(),
                                ivals[1].clone(),
                                inst_ty,
                            )
                        } else {
                            DFlow::Bail
                        }
                    }
                    "wrapping_mul" | "mul" => {
                        if ivals.len() == 2 {
                            self.eval_int_binop(
                                IntegerOp::WrappingMultiply,
                                ivals[0].clone(),
                                ivals[1].clone(),
                                inst_ty,
                            )
                        } else {
                            DFlow::Bail
                        }
                    }
                    "integer_representation" | "try_integer_convert" => match ivals.first() {
                        Some(DVal::Int {
                            bits,
                            width,
                            signed,
                        }) => {
                            let (dst_w, dst_s) =
                                int_term_layout(self.fcu, inst_ty).unwrap_or((*width, *signed));
                            DFlow::Normal(DVal::Int {
                                bits: mask_bits_u128(*bits, dst_w),
                                width: dst_w,
                                signed: dst_s,
                            })
                        }
                        _ => DFlow::Bail,
                    },
                    _ => {
                        self.had_side_effect = true;
                        DFlow::Bail
                    }
                }
            }
            IirInstView::WritePtr { .. }
            | IirInstView::CallIndirect { .. }
            | IirInstView::EffectRequest { .. } => {
                self.had_side_effect = true;
                DFlow::Bail
            }
            _ => DFlow::Bail,
        }
    }

    fn verify_clean_exit_branch(&mut self, unit: &IirUnit, branch: IirId, locals: &[DVal]) -> bool {
        if !branch.is_some() {
            return false;
        }
        let mut sub = DigitLoopEval {
            fcu: self.fcu,
            all_units: self.all_units,
            unit_by_key: self.unit_by_key,
            loop_label: self.loop_label,
            cursor_local: self.cursor_local,
            acc_local: self.acc_local,
            acc_bits: self.acc_bits,
            primary_base_id: self.primary_base_id,
            byte0: self.byte0,
            steps_left: 64,
            cursor_offset: 0,
            cursor_assigned: false,
            acc_update: None,
            observed_limit: None,
            mutated_other_local: false,
            had_side_effect: false,
            observed_base_id: None,
            read_beyond_0: false,
        };
        let mut sub_locals = locals.to_vec();
        matches!(
            sub.eval_inst(unit, branch, &mut sub_locals, 0),
            DFlow::BreakLoop | DFlow::Return
        ) && !sub.had_side_effect
            && !sub.cursor_assigned
            && sub.acc_update.is_none()
            && !sub.mutated_other_local
    }

    fn eval_int_binop(&self, op: IntegerOp, lv: DVal, rv: DVal, inst_ty: TermId) -> DFlow {
        match (op, lv, rv) {
            // Concrete integer arithmetic & comparisons
            (
                _,
                DVal::Int {
                    bits: a,
                    width: wa,
                    signed: sa,
                },
                DVal::Int {
                    bits: b,
                    width: wb,
                    signed: sb,
                },
            ) => {
                let (w, s) = int_term_layout(self.fcu, inst_ty).unwrap_or((wa, sa));
                let ua = mask_bits_u128(a, wa);
                let ub = mask_bits_u128(b, wa);
                let out = match op {
                    IntegerOp::Add | IntegerOp::WrappingAdd => DVal::Int {
                        bits: mask_bits_u128(ua.wrapping_add(ub), w),
                        width: w,
                        signed: s,
                    },
                    IntegerOp::Subtract | IntegerOp::WrappingSubtract => DVal::Int {
                        bits: mask_bits_u128(ua.wrapping_sub(ub), w),
                        width: w,
                        signed: s,
                    },
                    IntegerOp::Multiply | IntegerOp::WrappingMultiply => DVal::Int {
                        bits: mask_bits_u128(ua.wrapping_mul(ub), w),
                        width: w,
                        signed: s,
                    },
                    IntegerOp::DivideTrunc
                    | IntegerOp::WrappingDivideTrunc
                    | IntegerOp::RemainderTrunc => {
                        use comptime_runtime::machine::{Error, MachineInteger};
                        // Match scalar conversion of the RHS to the dividend width.
                        let rhs = if sb && wb < wa {
                            sext_u128(b, wb) as u128
                        } else {
                            b
                        };
                        let (Ok(lhs), Ok(rhs)) = (
                            MachineInteger::from_bits(ua, wa as u16, sa),
                            MachineInteger::from_bits(mask_bits_u128(rhs, wa), wa as u16, sa),
                        ) else {
                            return DFlow::Bail;
                        };
                        // A trapping iteration must stay in the original scalar loop.
                        // Even for remainder, the quotient must fit the source width.
                        let mut budget = comptime_runtime::Budget {
                            steps: 1,
                            max_limbs: 0,
                        };
                        let value = match lhs.div_rem_trunc(rhs, &mut budget) {
                            Ok((_, rem)) if op == IntegerOp::RemainderTrunc => rem,
                            Ok((quot, _)) => quot,
                            Err(Error::Overflow) if op == IntegerOp::WrappingDivideTrunc => lhs,
                            Err(_) => return DFlow::Bail,
                        };
                        DVal::Int {
                            bits: mask_bits_u128(value.bits(), w),
                            width: w,
                            signed: s,
                        }
                    }
                    IntegerOp::Equal => DVal::Int {
                        bits: u128::from(ua == ub),
                        width: 1,
                        signed: false,
                    },
                    IntegerOp::NotEqual => DVal::Int {
                        bits: u128::from(ua != ub),
                        width: 1,
                        signed: false,
                    },
                    IntegerOp::Less => {
                        let cmp = if sa {
                            sext_u128(ua, wa) < sext_u128(ub, wa)
                        } else {
                            ua < ub
                        };
                        DVal::Int {
                            bits: u128::from(cmp),
                            width: 1,
                            signed: false,
                        }
                    }
                    IntegerOp::LessEqual => {
                        let cmp = if sa {
                            sext_u128(ua, wa) <= sext_u128(ub, wa)
                        } else {
                            ua <= ub
                        };
                        DVal::Int {
                            bits: u128::from(cmp),
                            width: 1,
                            signed: false,
                        }
                    }
                    IntegerOp::Greater => {
                        let cmp = if sa {
                            sext_u128(ua, wa) > sext_u128(ub, wa)
                        } else {
                            ua > ub
                        };
                        DVal::Int {
                            bits: u128::from(cmp),
                            width: 1,
                            signed: false,
                        }
                    }
                    IntegerOp::GreaterEqual => {
                        let cmp = if sa {
                            sext_u128(ua, wa) >= sext_u128(ub, wa)
                        } else {
                            ua >= ub
                        };
                        DVal::Int {
                            bits: u128::from(cmp),
                            width: 1,
                            signed: false,
                        }
                    }
                };
                DFlow::Normal(out)
            }
            // Only a read at base + i and an advance by one prove a digit step.
            (IntegerOp::Add | IntegerOp::WrappingAdd, DVal::Index, DVal::Int { bits: 1, .. })
            | (IntegerOp::Add | IntegerOp::WrappingAdd, DVal::Int { bits: 1, .. }, DVal::Index) => {
                DFlow::Normal(DVal::NextIndex)
            }
            (IntegerOp::Add | IntegerOp::WrappingAdd, DVal::BaseAddr(base_id), DVal::Index)
            | (IntegerOp::Add | IntegerOp::WrappingAdd, DVal::Index, DVal::BaseAddr(base_id)) => {
                DFlow::Normal(DVal::Addr { base_id, offset: 0 })
            }
            (
                IntegerOp::Add | IntegerOp::WrappingAdd,
                DVal::Addr { base_id, offset: 0 },
                DVal::Int { bits: 1, .. },
            ) => DFlow::Normal(DVal::Addr { base_id, offset: 1 }),
            (
                IntegerOp::Subtract | IntegerOp::WrappingSubtract,
                DVal::AddrEnd { base_id: b1 },
                DVal::Addr {
                    base_id: b2,
                    offset,
                },
            ) if b1 == b2 => DFlow::Normal(DVal::RemMinus(offset)),
            // Symbolic `AccAffine` updates: `acc * 10`, `acc * 10 + d`
            (
                IntegerOp::Multiply | IntegerOp::WrappingMultiply,
                DVal::AccAffine {
                    scale,
                    addend,
                    width,
                },
                DVal::Int { bits: k, .. },
            )
            | (
                IntegerOp::Multiply | IntegerOp::WrappingMultiply,
                DVal::Int { bits: k, .. },
                DVal::AccAffine {
                    scale,
                    addend,
                    width,
                },
            ) => DFlow::Normal(DVal::AccAffine {
                scale: scale.wrapping_mul(k),
                addend: addend.wrapping_mul(k),
                width,
            }),
            (
                IntegerOp::Add | IntegerOp::WrappingAdd,
                DVal::AccAffine {
                    scale,
                    addend,
                    width,
                },
                DVal::Int { bits: d, .. },
            )
            | (
                IntegerOp::Add | IntegerOp::WrappingAdd,
                DVal::Int { bits: d, .. },
                DVal::AccAffine {
                    scale,
                    addend,
                    width,
                },
            ) => DFlow::Normal(DVal::AccAffine {
                scale,
                addend: addend.wrapping_add(d),
                width,
            }),
            // Loop-invariant `limit - d` and `(limit - d) / 10`
            (
                IntegerOp::Subtract | IntegerOp::WrappingSubtract,
                DVal::InvLocal { local, width },
                DVal::Int { bits: sub, .. },
            ) => DFlow::Normal(DVal::LimitMinus {
                limit_local: local,
                sub,
                width,
            }),
            (
                IntegerOp::DivideTrunc | IntegerOp::WrappingDivideTrunc,
                DVal::LimitMinus {
                    limit_local,
                    sub,
                    width,
                },
                DVal::Int { bits: div, .. },
            ) if div != 0 => DFlow::Normal(DVal::LimitMinusDiv {
                limit_local,
                sub,
                div,
                width,
            }),
            // `acc > (limit - d) / 10` or `acc <= (limit - d) / 10`
            (
                IntegerOp::Greater,
                DVal::AccAffine {
                    scale: 1,
                    addend: 0,
                    ..
                },
                DVal::LimitMinusDiv {
                    limit_local,
                    sub,
                    div,
                    ..
                },
            ) => DFlow::Normal(DVal::OverflowPred {
                limit_local,
                sub,
                div,
                is_overflow: true,
            }),
            (
                IntegerOp::Less,
                DVal::LimitMinusDiv {
                    limit_local,
                    sub,
                    div,
                    ..
                },
                DVal::AccAffine {
                    scale: 1,
                    addend: 0,
                    ..
                },
            ) => DFlow::Normal(DVal::OverflowPred {
                limit_local,
                sub,
                div,
                is_overflow: true,
            }),
            (
                IntegerOp::LessEqual,
                DVal::AccAffine {
                    scale: 1,
                    addend: 0,
                    ..
                },
                DVal::LimitMinusDiv {
                    limit_local,
                    sub,
                    div,
                    ..
                },
            ) => DFlow::Normal(DVal::OverflowPred {
                limit_local,
                sub,
                div,
                is_overflow: false,
            }),
            (
                IntegerOp::GreaterEqual,
                DVal::LimitMinusDiv {
                    limit_local,
                    sub,
                    div,
                    ..
                },
                DVal::AccAffine {
                    scale: 1,
                    addend: 0,
                    ..
                },
            ) => DFlow::Normal(DVal::OverflowPred {
                limit_local,
                sub,
                div,
                is_overflow: false,
            }),
            // `acc > C` / `acc <= C` / `acc == C` (constant-folded `(MAX - d) / 10` or `MAX / 10`)
            (
                IntegerOp::Greater,
                DVal::AccAffine {
                    scale: 1,
                    addend: 0,
                    ..
                },
                DVal::Int { bits: c, .. },
            ) => DFlow::Normal(DVal::AccCmpConst {
                bound: c,
                is_overflow: true,
            }),
            (
                IntegerOp::Less,
                DVal::Int { bits: c, .. },
                DVal::AccAffine {
                    scale: 1,
                    addend: 0,
                    ..
                },
            ) => DFlow::Normal(DVal::AccCmpConst {
                bound: c,
                is_overflow: true,
            }),
            (
                IntegerOp::LessEqual,
                DVal::AccAffine {
                    scale: 1,
                    addend: 0,
                    ..
                },
                DVal::Int { bits: c, .. },
            ) => DFlow::Normal(DVal::AccCmpConst {
                bound: c,
                is_overflow: false,
            }),
            (
                IntegerOp::Equal,
                DVal::AccAffine {
                    scale: 1,
                    addend: 0,
                    ..
                },
                DVal::Int { bits: c, .. },
            )
            | (
                IntegerOp::Equal,
                DVal::Int { bits: c, .. },
                DVal::AccAffine {
                    scale: 1,
                    addend: 0,
                    ..
                },
            ) => DFlow::Normal(DVal::AccEqConst(c)),
            // Remaining length check `0 < rem` -> true (we only enter body when `rem >= 1`)
            (IntegerOp::Greater, DVal::RemMinus(0), DVal::Int { bits: 0, .. })
            | (IntegerOp::Less, DVal::Int { bits: 0, .. }, DVal::RemMinus(0)) => {
                DFlow::Normal(DVal::Int {
                    bits: 1,
                    width: 1,
                    signed: false,
                })
            }
            _ => DFlow::Bail,
        }
    }

    fn eval_const_term(&self, term: TermId, inst_ty: TermId) -> Option<DVal> {
        let (w, s) = int_term_layout(self.fcu, inst_ty).unwrap_or((64, false));
        match self.fcu.pool.view(term) {
            TermData::ValBool(b) => Some(DVal::Int {
                bits: u128::from(b),
                width: 1,
                signed: false,
            }),
            TermData::ValInt(bi) => {
                // Issue 0169: `BigIntData.limbs` stores 32-bit `u32` limbs; decode up to 4 limbs
                // (128 bits) with `<< (i * 32)` and reject out-of-range constants cleanly.
                if bi.limbs.len() > 4 {
                    return None;
                }
                let mut mag = 0u128;
                for (i, &limb) in bi.limbs.iter().enumerate() {
                    mag |= (limb as u128) << (i * 32);
                }
                let val = if bi.negative {
                    if mag > (i128::MAX as u128) + 1 {
                        return None;
                    }
                    0u128.wrapping_sub(mag)
                } else {
                    mag
                };
                Some(DVal::Int {
                    bits: mask_bits_u128(val, w),
                    width: w,
                    signed: s,
                })
            }
            TermData::ValUnit => Some(DVal::Unit),
            _ => None,
        }
    }

    fn match_pat(
        &self,
        unit: &IirUnit,
        pat: body_ir::PatId,
        val: &DVal,
        bound: &mut Vec<(LocalIdx, DVal)>,
    ) -> Option<bool> {
        if !pat.is_some() {
            return Some(true);
        }
        match unit.patterns.view(pat) {
            body_ir::PatView::Wild | body_ir::PatView::Unit => Some(true),
            body_ir::PatView::Binding { local, inner }
            | body_ir::PatView::Observe { local, inner } => {
                bound.push((local, val.clone()));
                if inner.is_some() {
                    self.match_pat(unit, inner, val, bound)
                } else {
                    Some(true)
                }
            }
            body_ir::PatView::OptionalPresent(inner) => match val {
                DVal::OptionalPresent(v) => self.match_pat(unit, inner, v, bound),
                DVal::OptionalAbsent => Some(false),
                _ => None,
            },
            body_ir::PatView::OptionalAbsent => match val {
                DVal::OptionalPresent(_) => Some(false),
                DVal::OptionalAbsent => Some(true),
                _ => None,
            },
            body_ir::PatView::Remap { pattern, .. } => self.match_pat(unit, pattern, val, bound),
            _ => None,
        }
    }
}

fn int_term_layout(fcu: &Fcu, term: TermId) -> Option<(u32, bool)> {
    let t = unwrap_value_term(fcu, term);
    match fcu.pool.view(t) {
        TermData::Primitive(Primitive::Bool) => Some((1, false)),
        TermData::Primitive(Primitive::U8) => Some((8, false)),
        TermData::Primitive(Primitive::U16) => Some((16, false)),
        TermData::Primitive(Primitive::U32) => Some((32, false)),
        TermData::Primitive(Primitive::U64) => Some((64, false)),
        TermData::Primitive(Primitive::U128) => Some((128, false)),
        TermData::Primitive(Primitive::Usize) => Some((fcu.target_pointer_bits, false)),
        TermData::Primitive(Primitive::I8) => Some((8, true)),
        TermData::Primitive(Primitive::I16) => Some((16, true)),
        TermData::Primitive(Primitive::I32) => Some((32, true)),
        TermData::Primitive(Primitive::I64) => Some((64, true)),
        TermData::Primitive(Primitive::I128) => Some((128, true)),
        TermData::Primitive(Primitive::Isize) => Some((fcu.target_pointer_bits, true)),
        _ => None,
    }
}

#[inline]
fn mask_bits_u128(v: u128, w: u32) -> u128 {
    if w == 0 {
        0
    } else if w >= 128 {
        v
    } else {
        v & ((1u128 << w) - 1)
    }
}

#[inline]
fn sext_u128(v: u128, w: u32) -> i128 {
    if w == 0 || w >= 128 {
        v as i128
    } else {
        let shift = 128 - w;
        ((v << shift) as i128) >> shift
    }
}

impl<'a, S: LlvmBuilderSink> IirToLlvmEmitter<'a, S> {
    /// Attempts to mechanically lift a monotonic decimal digit-accumulation `IirInstView::Loop`
    /// into a `rem >= 8`-guarded 8-digit SWAR tree multiply-add pre-loop followed by the exact
    /// original scalar loop.
    pub(super) fn try_emit_digit_chunk_loop(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        loop_id: IirId,
        label: LocalIdx,
        body: IirId,
        inst_ty: LlvmTypeId,
    ) -> Result<Option<LlvmValId>, EmitError> {
        if !self.str_dispatch_enabled()
            || self.sink.target_is_little_endian() != Some(true)
            || ctx.skip_scan_loop_id == Some(loop_id)
        {
            return Ok(None);
        }
        let Some(plan) = self.analyze_digit_chunk_loop(ctx, label, body) else {
            return Ok(None);
        };
        let res = self.emit_digit_chunk_swar_loop(ctx, loop_id, inst_ty, plan)?;
        Ok(Some(res))
    }

    fn analyze_digit_chunk_loop(
        &self,
        ctx: &FnEmitCtx<'_>,
        label: LocalIdx,
        body: IirId,
    ) -> Option<DigitChunkPlan> {
        let unit = ctx.unit;
        let unwrapped_body = match unit.inst_view(body)? {
            IirInstView::CleanupScope { body: b, drops, .. } if drops.is_empty() => b,
            IirInstView::UnsafeScope(b) => b,
            _ => body,
        };
        // Unwrap `while cond { ... }` header: `Block { stmts: [Discard(If { cond: Not(hdr), then_br: Break(label), .. }), ...], result }`.
        let (hdr_cond, body_stmts_vec, result) = match unit.inst_view(unwrapped_body)? {
            IirInstView::Block { stmts, result } if !stmts.is_empty() => {
                let first = self.unwrap_transparent_expr(unit, stmts[0]);
                let IirInstView::If {
                    cond: break_cond,
                    then_br: break_then,
                    else_br: break_else,
                } = unit.inst_view(first)?
                else {
                    return None;
                };
                if !matches!(
                    unit.inst_view(self.unwrap_transparent_expr(unit, break_then)),
                    Some(IirInstView::Break(lbl)) if lbl == label
                ) {
                    return None;
                }
                if !self.is_empty_unit_branch(unit, break_else) {
                    return None;
                }
                let IirInstView::Not(hdr_cond) =
                    unit.inst_view(self.unwrap_transparent_expr(unit, break_cond))?
                else {
                    return None;
                };
                (hdr_cond, stmts[1..].to_vec(), result)
            }
            IirInstView::If {
                cond,
                then_br,
                else_br,
            } if matches!(
                unit.inst_view(self.unwrap_transparent_expr(unit, else_br)),
                Some(IirInstView::Break(lbl)) if lbl == label
            ) =>
            {
                (cond, Vec::new(), then_br)
            }
            _ => return None,
        };

        let (body_stmts_vec, result) = if body_stmts_vec.is_empty()
            && let Some(IirInstView::Block { stmts, result: r }) = unit.inst_view(result)
        {
            (stmts.to_vec(), r)
        } else {
            (body_stmts_vec, result)
        };
        let body_stmts = body_stmts_vec.as_slice();

        let mut mutated = FxHashSet::default();
        super::scan_loop_emit::collect_mutated_locals_in_subtree_pub(unit, body, &mut mutated);
        let cursor = self.parse_digit_cursor_header(ctx, hdr_cond, &mutated)?;
        let cursor_local = match cursor {
            DigitCursorKind::Pointer { cursor, .. } | DigitCursorKind::Index { cursor, .. } => {
                cursor
            }
        };

        // Must mutate ONLY `cursor_local` and exactly ONE unsigned integer accumulator local `acc_local`.
        let mut other_mutated: Vec<LocalIdx> = mutated
            .iter()
            .copied()
            .filter(|&loc| loc != cursor_local)
            .collect();
        if other_mutated.len() != 1 {
            return None;
        }
        let acc_local = other_mutated.pop()?;
        if acc_local.index() >= unit.locals.len() {
            return None;
        }
        let (acc_bits, acc_signed) =
            int_term_layout(self.fcu, unit.locals[acc_local.index()].ty.core)?;
        if acc_signed || !matches!(acc_bits, 32 | 64 | 128) {
            return None;
        }
        if self.unit_local_may_escape_or_be_captured(unit, cursor_local)
            || self.unit_local_may_escape_or_be_captured(unit, acc_local)
        {
            return None;
        }

        // Build base candidates & initial symbolic local state.
        let mut base_candidates: Vec<(u32, DigitBufferBase)> = Vec::new();
        let mut init_locals = vec![DVal::Unknown; unit.locals.len()];
        let primary_base_id = 1u32;

        match cursor {
            DigitCursorKind::Pointer { cursor: c, end: e } => {
                init_locals[c.index()] = DVal::Ptr {
                    base_id: primary_base_id,
                    offset: 0,
                };
                init_locals[e.index()] = DVal::PtrEnd {
                    base_id: primary_base_id,
                };
            }
            DigitCursorKind::Index {
                cursor: c, len: l, ..
            } => {
                init_locals[c.index()] = DVal::Index;
                // The absolute limit cannot stand in for the remaining length.
                // Populate all loop-invariant buffer locals (`*u8`, `Slice<u8>`, `str`) as candidate bases.
                let mut next_bid = 2u32;
                for (li, meta) in unit.locals.iter().enumerate() {
                    let loc = LocalIdx(li as u32);
                    if loc == c || loc == l || loc == acc_local || mutated.contains(&loc) {
                        continue;
                    }
                    let ty = unwrap_value_term(self.fcu, meta.ty.core);
                    if self.is_byte_ptr_term(ty) {
                        init_locals[li] = DVal::BasePtr(next_bid);
                        base_candidates.push((next_bid, DigitBufferBase::PtrLocal(loc)));
                        next_bid += 1;
                    } else if self.is_byte_slice_term(ty) {
                        init_locals[li] =
                            DVal::Struct(vec![DVal::BaseAddr(next_bid), DVal::Unknown]);
                        base_candidates.push((next_bid, DigitBufferBase::SliceLocal(loc)));
                        next_bid += 1;
                    } else if matches!(self.fcu.pool.view(ty), TermData::Primitive(Primitive::Str))
                    {
                        init_locals[li] = DVal::BasePtr(next_bid);
                        base_candidates.push((next_bid, DigitBufferBase::StrLocal(loc)));
                        next_bid += 1;
                    }
                }
            }
        }

        // Seed `acc_local` as symbolic `1 * acc + 0`, and loop-invariant integer locals of width `acc_bits`
        // as `InvLocal` so runtime upper-bound locals like `limit` are recognized!
        init_locals[acc_local.index()] = DVal::AccAffine {
            scale: 1,
            addend: 0,
            width: acc_bits,
        };
        for (li, meta) in unit.locals.iter().enumerate() {
            let loc = LocalIdx(li as u32);
            if !matches!(init_locals[li], DVal::Unknown) || mutated.contains(&loc) {
                continue;
            }
            if let Some((w, signed)) = int_term_layout(self.fcu, meta.ty.core)
                && !signed
                && w == acc_bits
            {
                init_locals[li] = DVal::InvLocal {
                    local: loc,
                    width: w,
                };
            }
        }

        // Probe all 256 byte values (`0..=255`) for 100% exhaustive single-iteration verification!
        let mut observed_base: Option<u32> = None;
        let mut unified_limit: Option<OverflowLimit> = None;

        for b0 in 0u8..=255 {
            let mut eval = DigitLoopEval {
                fcu: self.fcu,
                all_units: ctx.all_units,
                unit_by_key: ctx.unit_by_key,
                loop_label: label,
                cursor_local,
                acc_local,
                acc_bits,
                primary_base_id: match cursor {
                    DigitCursorKind::Pointer { .. } => primary_base_id,
                    DigitCursorKind::Index { .. } => 0,
                },
                byte0: b0,
                steps_left: MAX_DIGIT_PROBE_STEPS,
                cursor_offset: 0,
                cursor_assigned: false,
                acc_update: None,
                observed_limit: None,
                mutated_other_local: false,
                had_side_effect: false,
                observed_base_id: None,
                read_beyond_0: false,
            };
            let flow = eval.eval_root(unit, body_stmts, result, init_locals.clone());
            if eval.had_side_effect || eval.mutated_other_local || eval.read_beyond_0 {
                return None;
            }
            let is_digit = (b'0'..=b'9').contains(&b0);
            if is_digit {
                let d = (b0 - b'0') as u128;
                if !matches!(flow, DFlow::Normal(_) | DFlow::ContinueLoop) {
                    return None;
                }
                if !eval.cursor_assigned || eval.cursor_offset != 1 {
                    return None;
                }
                if eval.acc_update != Some((10, d)) {
                    return None;
                }
                let bid = eval.observed_base_id?;
                if let Some(prev) = observed_base {
                    if prev != bid {
                        return None;
                    }
                } else {
                    observed_base = Some(bid);
                }
                let this_lim = eval.observed_limit.unwrap_or(OverflowLimit::Wrapping);
                if let Some(prev) = unified_limit {
                    if prev != this_lim {
                        return None;
                    }
                } else {
                    unified_limit = Some(this_lim);
                }
            } else {
                // Non-digit MUST exit cleanly with zero mutations to `acc` or `cursor`!
                if !matches!(flow, DFlow::BreakLoop | DFlow::Return) {
                    return None;
                }
                if eval.cursor_assigned || eval.acc_update.is_some() {
                    return None;
                }
            }
        }

        let resolved_cursor = match cursor {
            DigitCursorKind::Pointer { cursor: c, end: e } => {
                if observed_base != Some(primary_base_id) {
                    return None;
                }
                DigitCursorKind::Pointer { cursor: c, end: e }
            }
            DigitCursorKind::Index {
                cursor: c,
                len: l,
                idx_bits,
                ..
            } => {
                let bid = observed_base?;
                let (_, base) = base_candidates.into_iter().find(|(id, _)| *id == bid)?;
                DigitCursorKind::Index {
                    cursor: c,
                    len: l,
                    base,
                    idx_bits,
                }
            }
        };

        Some(DigitChunkPlan {
            cursor: resolved_cursor,
            acc_local,
            acc_bits,
            limit: unified_limit.unwrap_or(OverflowLimit::Wrapping),
        })
    }

    fn parse_digit_cursor_header(
        &self,
        ctx: &FnEmitCtx<'_>,
        hdr_cond: IirId,
        mutated: &FxHashSet<LocalIdx>,
    ) -> Option<DigitCursorKind> {
        let unit = ctx.unit;
        let cond = self.unwrap_transparent_expr(unit, hdr_cond);
        let (op, left, right) = match unit.inst_view(cond)? {
            IirInstView::IntBinary { op, left, right } => (op, left, right),
            IirInstView::ScalarCmp { op, left, right } => {
                let iop = match op {
                    ScalarCmpOp::Lt => IntegerOp::Less,
                    ScalarCmpOp::Gt => IntegerOp::Greater,
                    ScalarCmpOp::Ne => IntegerOp::NotEqual,
                    _ => return None,
                };
                (iop, left, right)
            }
            _ => return None,
        };

        // Case 1: Index cursor `i < len` (or `len > i`).
        let (idx_e, len_e) = match op {
            IntegerOp::Less => (left, right),
            IntegerOp::Greater => (right, left),
            _ => (IirId::NONE, IirId::NONE),
        };
        if idx_e.is_some()
            && let Some(IirInstView::Local(i_loc)) =
                unit.inst_view(self.unwrap_transparent_expr(unit, idx_e))
            && let Some(IirInstView::Local(l_loc)) =
                unit.inst_view(self.unwrap_transparent_expr(unit, len_e))
            && mutated.contains(&i_loc)
            && !mutated.contains(&l_loc)
            && let Some((w, false)) = int_term_layout(self.fcu, unit.locals[i_loc.index()].ty.core)
            && matches!(w, 32 | 64)
            && int_term_layout(self.fcu, unit.locals[l_loc.index()].ty.core) == Some((w, false))
        {
            return Some(DigitCursorKind::Index {
                cursor: i_loc,
                len: l_loc,
                base: DigitBufferBase::PtrLocal(i_loc), // resolved during 256-byte probe
                idx_bits: w,
            });
        }

        // Case 2: Pointer cursor (`e.byte_diff(p) > 0`, inlined `wrapping_sub(ptr_addr(e), ptr_addr(p)) > 0`,
        // or `e.addr() > p.addr()`). Symbolically evaluate `left` against candidate `(p_loc, e_loc)` pairs!
        if op == IntegerOp::Greater || op == IntegerOp::NotEqual {
            let rhs_zero = matches!(
                unit.inst_view(self.unwrap_transparent_expr(unit, right)),
                Some(IirInstView::LitU64(0)) | Some(IirInstView::LitI64(0))
            ) || matches!(
                unit.inst_view(self.unwrap_transparent_expr(unit, right)),
                Some(IirInstView::LitConstTerm(t))
                    if matches!(self.fcu.pool.view(t), TermData::ValInt(bi) if bi.to_u64() == Some(0))
            );
            if rhs_zero {
                let mut ptr_mut: Vec<LocalIdx> = Vec::new();
                let mut ptr_inv: Vec<LocalIdx> = Vec::new();
                for (li, meta) in unit.locals.iter().enumerate() {
                    let loc = LocalIdx(li as u32);
                    if self.is_byte_ptr_term(meta.ty.core) {
                        if mutated.contains(&loc) {
                            ptr_mut.push(loc);
                        } else {
                            ptr_inv.push(loc);
                        }
                    }
                }
                for &p_loc in &ptr_mut {
                    for &e_loc in &ptr_inv {
                        let mut probe_locals = vec![DVal::Unknown; unit.locals.len()];
                        probe_locals[p_loc.index()] = DVal::Ptr {
                            base_id: 1,
                            offset: 0,
                        };
                        probe_locals[e_loc.index()] = DVal::PtrEnd { base_id: 1 };
                        let mut eval = DigitLoopEval {
                            fcu: self.fcu,
                            all_units: ctx.all_units,
                            unit_by_key: ctx.unit_by_key,
                            loop_label: LocalIdx(0),
                            cursor_local: p_loc,
                            acc_local: p_loc,
                            acc_bits: 64,
                            primary_base_id: 1,
                            byte0: 0,
                            steps_left: 64,
                            cursor_offset: 0,
                            cursor_assigned: false,
                            acc_update: None,
                            observed_limit: None,
                            mutated_other_local: false,
                            had_side_effect: false,
                            observed_base_id: None,
                            read_beyond_0: false,
                        };
                        if matches!(
                            eval.eval_inst(unit, left, &mut probe_locals, 1),
                            DFlow::Normal(DVal::RemMinus(0)) | DFlow::ReturnVal(DVal::RemMinus(0))
                        ) {
                            return Some(DigitCursorKind::Pointer {
                                cursor: p_loc,
                                end: e_loc,
                            });
                        }
                    }
                }
            }
        }
        None
    }

    /// Emits the `rem >= 8`-guarded 8-digit SWAR tree multiply-add pre-loop followed by the
    /// exact original scalar `IirInstView::Loop` for `< 8` tail, non-digit, or overflow!
    fn emit_digit_chunk_swar_loop(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        loop_id: IirId,
        inst_ty: LlvmTypeId,
        plan: DigitChunkPlan,
    ) -> Result<LlvmValId, EmitError> {
        let ptr_bits = self.fcu.target_pointer_bits;
        let usize_ty = self.sink.define_type(LlvmTypeDesc::Int(ptr_bits));
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
        let acc_ty = self.sink.define_type(LlvmTypeDesc::Int(plan.acc_bits));

        let hdr_lbl = self.fresh_label("digit_chunk_hdr");
        let load_lbl = self.fresh_label("digit_chunk_load");
        let reduce_lbl = self.fresh_label("digit_chunk_reduce");
        let commit_lbl = self.fresh_label("digit_chunk_commit");
        let tail_lbl = self.fresh_label("digit_chunk_tail");

        let hdr_bb = self.sink.append_block(ctx.func, &hdr_lbl);
        let load_bb = self.sink.append_block(ctx.func, &load_lbl);
        let reduce_bb = self.sink.append_block(ctx.func, &reduce_lbl);
        let commit_bb = self.sink.append_block(ctx.func, &commit_lbl);
        let tail_bb = self.sink.append_block(ctx.func, &tail_lbl);

        self.sink.build_br(hdr_bb);

        // 1. Header: guard `rem >= 8` without wrap-around or OOB reads.
        self.sink.position_at_end(hdr_bb);
        ctx.current_bb = hdr_bb;
        ctx.terminated = false;
        let (chunk_ptr, has_8) = self.emit_digit_cursor_guard_8(ctx, plan.cursor);
        self.sink.build_cond_br(has_8, load_bb, tail_bb);

        // 2. Load 8 bytes (`align 1`) and run exact carry-free 8-digit SWAR validation.
        self.sink.position_at_end(load_bb);
        ctx.current_bb = load_bb;
        ctx.terminated = false;
        let w = self.sink.build_load_aligned(i64_ty, chunk_ptr, 1, "dc_w");

        let m_f0 = self.sink.const_int(i64_ty, 0xF0F0_F0F0_F0F0_F0F0, false);
        let c_30 = self.sink.const_int(i64_ty, 0x3030_3030_3030_3030, false);
        let m_0f = self.sink.const_int(i64_ty, 0x0F0F_0F0F_0F0F_0F0F, false);
        let c_06 = self.sink.const_int(i64_ty, 0x0606_0606_0606_0606, false);
        let m_10 = self.sink.const_int(i64_ty, 0x1010_1010_1010_1010, false);
        let c0_64 = self.sink.const_int(i64_ty, 0, false);

        let hi_nib = self.sink.build_and(w, m_f0, "dc_hi");
        let hi_ok = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, hi_nib, c_30, "dc_hok");
        let d = self.sink.build_and(w, m_0f, "dc_d");
        let d_p6 = self
            .sink
            .build_int_binop(IntegerOp::WrappingAdd, d, c_06, "dc_dp6");
        let ov_nib = self.sink.build_and(d_p6, m_10, "dc_ov");
        let lo_ok = self
            .sink
            .build_icmp(LlvmCmpPred::Eq, ov_nib, c0_64, "dc_lok");
        let all_digits = self.sink.build_and(hi_ok, lo_ok, "dc_alld");
        self.sink.build_cond_br(all_digits, reduce_bb, tail_bb);

        // 3. 3-level parallel tree multiply-add (`4×2-digit -> 2×4-digit -> 1×8-digit`).
        self.sink.position_at_end(reduce_bb);
        ctx.current_bb = reduce_bb;
        ctx.terminated = false;

        let m_l1 = self.sink.const_int(i64_ty, 0x00FF_00FF_00FF_00FF, false);
        let m_l2 = self.sink.const_int(i64_ty, 0x0000_FFFF_0000_FFFF, false);
        let m_l3 = self.sink.const_int(i64_ty, 0x0000_0000_FFFF_FFFF, false);
        let sh8 = self.sink.const_int(i64_ty, 8, false);
        let sh16 = self.sink.const_int(i64_ty, 16, false);
        let sh32 = self.sink.const_int(i64_ty, 32, false);
        let c10 = self.sink.const_int(i64_ty, 10, false);
        let c100 = self.sink.const_int(i64_ty, 100, false);
        let c10000 = self.sink.const_int(i64_ty, 10000, false);

        // Level 1: 4 × 2-digit values (max 99)
        let l1_lo = self.sink.build_and(d, m_l1, "dc_l1lo");
        let l1_lo10 = self
            .sink
            .build_int_binop(IntegerOp::WrappingMultiply, l1_lo, c10, "dc_l1m");
        let l1_hi_sh = self.sink.build_lshr(d, sh8, "dc_l1sh");
        let l1_hi = self.sink.build_and(l1_hi_sh, m_l1, "dc_l1hi");
        let v1 = self
            .sink
            .build_int_binop(IntegerOp::WrappingAdd, l1_lo10, l1_hi, "dc_v1");

        // Level 2: 2 × 4-digit values (max 9999)
        let l2_lo = self.sink.build_and(v1, m_l2, "dc_l2lo");
        let l2_lo100 =
            self.sink
                .build_int_binop(IntegerOp::WrappingMultiply, l2_lo, c100, "dc_l2m");
        let l2_hi_sh = self.sink.build_lshr(v1, sh16, "dc_l2sh");
        let l2_hi = self.sink.build_and(l2_hi_sh, m_l2, "dc_l2hi");
        let v2 = self
            .sink
            .build_int_binop(IntegerOp::WrappingAdd, l2_lo100, l2_hi, "dc_v2");

        // Level 3: 1 × 8-digit value (`0..=99_999_999`)
        let l3_lo = self.sink.build_and(v2, m_l3, "dc_l3lo");
        let l3_lo10k =
            self.sink
                .build_int_binop(IntegerOp::WrappingMultiply, l3_lo, c10000, "dc_l3m");
        let l3_hi = self.sink.build_lshr(v2, sh32, "dc_l3hi");
        let chunk8_64 =
            self.sink
                .build_int_binop(IntegerOp::WrappingAdd, l3_lo10k, l3_hi, "dc_chunk8");

        let chunk8 = if plan.acc_bits == 64 {
            chunk8_64
        } else {
            self.sink.build_conv_signedness(
                UnaryConvOp::PrimitiveConvert,
                chunk8_64,
                true,
                acc_ty,
                true,
                "dc_c8w",
            )
        };

        let acc_slot = ctx.local_slots[plan.acc_local.index()];
        let acc_val = self.sink.build_load(acc_ty, acc_slot, "dc_acc");
        let pow10_8 = self.const_acc_int(acc_ty, plan.acc_bits, POW10_8 as u128);

        // 4. Optional checked overflow guard: `chunk8 <= limit && acc <= (limit - chunk8) / 10^8`.
        match plan.limit {
            OverflowLimit::Wrapping => {
                self.sink.build_br(commit_bb);
            }
            OverflowLimit::Const(lim_val) => {
                let lim_v = self.const_acc_int(acc_ty, plan.acc_bits, lim_val);
                let c8_ok = self
                    .sink
                    .build_icmp(LlvmCmpPred::Ule, chunk8, lim_v, "dc_c8ok");
                let rem_lim = self.sink.build_int_binop_signedness(
                    IntegerOp::WrappingSubtract,
                    lim_v,
                    chunk8,
                    true,
                    "dc_rlim",
                );
                let max_acc = self.sink.build_int_binop_signedness(
                    IntegerOp::DivideTrunc,
                    rem_lim,
                    pow10_8,
                    true,
                    "dc_macc",
                );
                let acc_ok = self
                    .sink
                    .build_icmp(LlvmCmpPred::Ule, acc_val, max_acc, "dc_aok");
                let safe = self.sink.build_and(c8_ok, acc_ok, "dc_safe");
                self.sink.build_cond_br(safe, commit_bb, tail_bb);
            }
            OverflowLimit::Local(lim_loc) => {
                let lim_v =
                    self.sink
                        .build_load(acc_ty, ctx.local_slots[lim_loc.index()], "dc_lim");
                let c8_ok = self
                    .sink
                    .build_icmp(LlvmCmpPred::Ule, chunk8, lim_v, "dc_c8ok");
                let rem_lim = self.sink.build_int_binop_signedness(
                    IntegerOp::WrappingSubtract,
                    lim_v,
                    chunk8,
                    true,
                    "dc_rlim",
                );
                let max_acc = self.sink.build_int_binop_signedness(
                    IntegerOp::DivideTrunc,
                    rem_lim,
                    pow10_8,
                    true,
                    "dc_macc",
                );
                let acc_ok = self
                    .sink
                    .build_icmp(LlvmCmpPred::Ule, acc_val, max_acc, "dc_aok");
                let safe = self.sink.build_and(c8_ok, acc_ok, "dc_safe");
                self.sink.build_cond_br(safe, commit_bb, tail_bb);
            }
        }

        // 5. Commit: `acc = acc * 100_000_000 + chunk8; cursor += 8;`.
        self.sink.position_at_end(commit_bb);
        ctx.current_bb = commit_bb;
        ctx.terminated = false;
        let scaled = self.sink.build_int_binop_signedness(
            IntegerOp::WrappingMultiply,
            acc_val,
            pow10_8,
            true,
            "dc_mul",
        );
        let next_acc = self.sink.build_int_binop_signedness(
            IntegerOp::WrappingAdd,
            scaled,
            chunk8,
            true,
            "dc_next",
        );
        self.sink.build_store(next_acc, acc_slot);

        match plan.cursor {
            DigitCursorKind::Pointer { cursor: p_loc, .. } => {
                let p_slot = ctx.local_slots[p_loc.index()];
                let p_cur = self.sink.build_load(ptr_ty, p_slot, "dc_p");
                let c8 = self.sink.const_int(usize_ty, 8, false);
                let p_next = self.sink.build_gep(i8_ty, p_cur, &[c8], "dc_p8");
                self.sink.build_store(p_next, p_slot);
            }
            DigitCursorKind::Index {
                cursor: i_loc,
                idx_bits,
                ..
            } => {
                let idx_ty = self.sink.define_type(LlvmTypeDesc::Int(idx_bits));
                let i_slot = ctx.local_slots[i_loc.index()];
                let i_cur = self.sink.build_load(idx_ty, i_slot, "dc_i");
                let c8 = self.sink.const_int(idx_ty, 8, false);
                let i_next = self
                    .sink
                    .build_int_binop(IntegerOp::WrappingAdd, i_cur, c8, "dc_i8");
                self.sink.build_store(i_next, i_slot);
            }
        }
        self.sink.build_br(hdr_bb);

        // 6. Tail / non-digit / overflow fallback: execute exact original scalar loop!
        self.sink.position_at_end(tail_bb);
        ctx.current_bb = tail_bb;
        ctx.terminated = false;
        let prev_skip = ctx.skip_scan_loop_id.replace(loop_id);
        let res = self.emit_inst(ctx, loop_id)?;
        ctx.skip_scan_loop_id = prev_skip;
        let _ = inst_ty;
        Ok(res)
    }

    fn const_acc_int(&mut self, acc_ty: LlvmTypeId, acc_bits: u32, v: u128) -> LlvmValId {
        if acc_bits <= 64 {
            self.sink.const_int(acc_ty, v as u64, false)
        } else {
            let lo = self.sink.const_int(acc_ty, v as u64, false);
            let hi = self.sink.const_int(acc_ty, (v >> 64) as u64, false);
            let sh64 = self.sink.const_int(acc_ty, 64, false);
            let hi_sh = self.sink.build_shl(hi, sh64, "dc_hi");
            self.sink.build_or(hi_sh, lo, "dc_u128")
        }
    }

    fn emit_digit_cursor_guard_8(
        &mut self,
        ctx: &FnEmitCtx<'_>,
        cursor: DigitCursorKind,
    ) -> (LlvmValId, LlvmValId) {
        let ptr_bits = self.fcu.target_pointer_bits;
        let usize_ty = self.sink.define_type(LlvmTypeDesc::Int(ptr_bits));
        let ptr_ty = self.sink.define_type(LlvmTypeDesc::Ptr);
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));

        match cursor {
            DigitCursorKind::Pointer {
                cursor: p_loc,
                end: e_loc,
            } => {
                let p_val = self
                    .sink
                    .build_load(ptr_ty, ctx.local_slots[p_loc.index()], "dc_p");
                let e_val = self
                    .sink
                    .build_load(ptr_ty, ctx.local_slots[e_loc.index()], "dc_e");
                let p_int = self.sink.build_ptr_to_int(p_val, usize_ty, "dc_pi");
                let e_int = self.sink.build_ptr_to_int(e_val, usize_ty, "dc_ei");
                let in_ord = self
                    .sink
                    .build_icmp(LlvmCmpPred::Ule, p_int, e_int, "dc_ord");
                let rem =
                    self.sink
                        .build_int_binop(IntegerOp::WrappingSubtract, e_int, p_int, "dc_rem");
                let c8 = self.sink.const_int(usize_ty, 8, false);
                let ge8 = self.sink.build_icmp(LlvmCmpPred::Uge, rem, c8, "dc_ge8");
                let ok = self.sink.build_and(in_ord, ge8, "dc_ok");
                (p_val, ok)
            }
            DigitCursorKind::Index {
                cursor: i_loc,
                len: l_loc,
                base,
                idx_bits,
            } => {
                let idx_ty = self.sink.define_type(LlvmTypeDesc::Int(idx_bits));
                let cmp_bits = idx_bits.max(ptr_bits);
                let cmp_ty = self.sink.define_type(LlvmTypeDesc::Int(cmp_bits));
                let i_val = self
                    .sink
                    .build_load(idx_ty, ctx.local_slots[i_loc.index()], "dc_i");
                let l_val = self
                    .sink
                    .build_load(idx_ty, ctx.local_slots[l_loc.index()], "dc_len");
                let i_cmp = if idx_bits == cmp_bits {
                    i_val
                } else {
                    self.sink.build_conv_signedness(
                        UnaryConvOp::PrimitiveConvert,
                        i_val,
                        true,
                        cmp_ty,
                        true,
                        "dc_icmp",
                    )
                };
                let l_cmp = if idx_bits == cmp_bits {
                    l_val
                } else {
                    self.sink.build_conv_signedness(
                        UnaryConvOp::PrimitiveConvert,
                        l_val,
                        true,
                        cmp_ty,
                        true,
                        "dc_lcmp",
                    )
                };

                let (base_ptr, buf_len_opt) = match base {
                    DigitBufferBase::PtrLocal(loc) => (
                        self.sink
                            .build_load(ptr_ty, ctx.local_slots[loc.index()], "dc_bp"),
                        None,
                    ),
                    DigitBufferBase::SliceLocal(loc) => {
                        let sl_ty = self.lower_type(ctx.unit.locals[loc.index()].ty.core);
                        let f0 = self.sink.build_struct_gep(
                            sl_ty,
                            ctx.local_slots[loc.index()],
                            0,
                            "dc_sp",
                        );
                        let f1 = self.sink.build_struct_gep(
                            sl_ty,
                            ctx.local_slots[loc.index()],
                            1,
                            "dc_slen_p",
                        );
                        let addr = self.sink.build_load(usize_ty, f0, "dc_saddr");
                        let raw_len = self.sink.build_load(usize_ty, f1, "dc_slen");
                        (
                            self.sink.build_int_to_ptr(addr, ptr_ty, "dc_sptr"),
                            Some(raw_len),
                        )
                    }
                    DigitBufferBase::StrLocal(loc) => {
                        let str_ty = self.lower_type(TermId::STR);
                        let sv =
                            self.sink
                                .build_load(str_ty, ctx.local_slots[loc.index()], "dc_sv");
                        let ptr = self.sink.build_extract_value(sv, 0, "dc_strp");
                        let slen = self.sink.build_extract_value(sv, 1, "dc_strlen");
                        (ptr, Some(slen))
                    }
                };
                // Issue 0169: Clamp effective upper bound to `umin(l_val, buf_len)` so the
                // 8-byte SWAR load NEVER reads past the actual `Slice<u8>` or `str` length!
                let eff_len = if let Some(buf_len) = buf_len_opt {
                    let bl_cmp = if ptr_bits == cmp_bits {
                        buf_len
                    } else {
                        self.sink.build_conv_signedness(
                            UnaryConvOp::PrimitiveConvert,
                            buf_len,
                            true,
                            cmp_ty,
                            true,
                            "dc_blcmp",
                        )
                    };
                    let use_l = self
                        .sink
                        .build_icmp(LlvmCmpPred::Ule, l_cmp, bl_cmp, "dc_use_l");
                    self.sink.build_select(use_l, l_cmp, bl_cmp, "dc_eff_len")
                } else {
                    l_cmp
                };
                let in_ord = self
                    .sink
                    .build_icmp(LlvmCmpPred::Ule, i_cmp, eff_len, "dc_ord");
                let rem = self.sink.build_int_binop(
                    IntegerOp::WrappingSubtract,
                    eff_len,
                    i_cmp,
                    "dc_rem",
                );
                let c8 = self.sink.const_int(cmp_ty, 8, false);
                let ge8 = self.sink.build_icmp(LlvmCmpPred::Uge, rem, c8, "dc_ge8");
                let ok = self.sink.build_and(in_ord, ge8, "dc_ok");
                let i_usize = if idx_bits == ptr_bits {
                    i_val
                } else {
                    self.sink.build_conv_signedness(
                        UnaryConvOp::PrimitiveConvert,
                        i_val,
                        true,
                        usize_ty,
                        true,
                        "dc_ius",
                    )
                };
                let cur_ptr = self.sink.build_gep(i8_ty, base_ptr, &[i_usize], "dc_cp");
                (cur_ptr, ok)
            }
        }
    }
}

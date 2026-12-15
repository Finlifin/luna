//! Stage 2A — Baseline Native `x86_64` (SysV64 + SSE2) Compiler for [`ComptimeBc`]
//! (`03-body-ir-and-comptime.md` §三.5).
//!
//! Compiles an entire fixed-32-bit `ComptimeBc` function into native `x86_64` code with:
//! - Direct native relative jumps (`jmp` / `jcc`) for all intra-function control flow.
//! - Per-PC `pc_offsets` table enabling instant loop back-edge OSR and post-fallback re-entry.
//! - Inline 57-bit signed (`IMM_I64_SMALL`/`IMM_ISIZE_SMALL`) & unsigned (`IMM_U64_SMALL`/`IMM_USIZE_SMALL`)
//!   integer fast paths with hardware `JO`/`JC` overflow exits to Tier 1.
//! - Inline `RotatedF64` + `IMM_F64` SSE2 scalar `f64` arithmetic & comparisons.
//! - Exact inline `VmBudget` step countdown and hotness profiling on every `JMP_BACK`/`SAFEPOINT`.
//! - Strict CoW / `SlotRef` / `Uninit` guards on `LOAD_SLOT`/`STORE_SLOT`/`ASSIGN_SLOT`.
//! - Clean `JitExit::{InterpretAt, HostObserve, TierUp, BudgetExhausted, Return, ReturnUnit}`
//!   transitions with ZERO `SemanticPool` writes and ZERO unsafe shortcuts.

use crate::bytecode::{
    ComptimeBc, bc_mode, bc_op, decode_dst, decode_imm12, decode_mode, decode_offset17,
    decode_offset22, decode_op, decode_src1, decode_src2, decode_sub, sext_imm12,
};
use crate::val_ops::{FloatDomain, IntDomain};
use crate::value::{ComptimeVal, layout};

use super::code_cache::JitError;
use super::x86_64::{Assembler, Cond, GpReg, Label, XmmReg};
use super::{EmittedNativeCode, JitExit, JitExitKind, JitRuntimeCtx, OSR_HOTNESS_THRESHOLD};

/// Compile `bc` with the Stage 2A Baseline native compiler.
pub(crate) fn compile_baseline(bc: &ComptimeBc) -> Result<EmittedNativeCode, JitError> {
    if bc.code.is_empty() {
        return Err(JitError::UnsupportedBytecode("empty ComptimeBc"));
    }

    let mut asm = Assembler::with_capacity(bc.code.len() * 28 + 128);
    let base_lbl = asm.new_label();
    let epilogue_lbl = asm.new_label();
    let finished_lbl = asm.new_label();

    let pc_labels: Vec<Label> = (0..bc.code.len()).map(|_| asm.new_label()).collect();
    emit_prologue(&mut asm, base_lbl, pc_labels[0], 0);

    let mut pc_offsets = vec![u32::MAX; bc.code.len()];

    for (pc, &word) in bc.code.iter().enumerate() {
        asm.bind(pc_labels[pc]);
        pc_offsets[pc] = asm.offset() as u32;
        emit_baseline_inst(
            &mut asm,
            bc,
            pc,
            word,
            &pc_labels,
            &pc_labels,
            finished_lbl,
            epilogue_lbl,
            true,
        );
    }

    asm.bind(finished_lbl);
    emit_exit(
        &mut asm,
        JitExitKind::Finished,
        bc.code.len() as u32,
        None,
        epilogue_lbl,
    );

    asm.bind(epilogue_lbl);
    emit_epilogue(&mut asm, 0);

    let bytes = asm.finish()?;
    Ok(EmittedNativeCode {
        bytes,
        pc_offsets: pc_offsets.into_boxed_slice(),
        specialized_loops: 0,
    })
}

/// Compute aligned stack-frame byte reservation below the 6 pushed registers
/// (`rbp, rbx, r12, r13, r14, r15`) so `rsp % 16 == 0` holds before any `call`.
#[inline]
pub(crate) fn aligned_frame_bytes(spill_slots: usize) -> i32 {
    let raw = spill_slots.saturating_mul(8);
    let aligned16 = (raw + 15) & !15;
    (aligned16 + 8) as i32
}

/// Emit function prologue and OSR entry dispatch (`entry_native_offset` in `rdx`).
pub(crate) fn emit_prologue(
    asm: &mut Assembler,
    base_lbl: Label,
    pc0_lbl: Label,
    spill_slots: usize,
) {
    asm.bind(base_lbl);
    asm.push(GpReg::Rbp);
    asm.mov_rr(GpReg::Rbp, GpReg::Rsp);
    asm.push(GpReg::Rbx);
    asm.push(GpReg::R12);
    asm.push(GpReg::R13);
    asm.push(GpReg::R14);
    asm.push(GpReg::R15);

    let sub_bytes = aligned_frame_bytes(spill_slots);
    asm.sub_ri32(GpReg::Rsp, sub_bytes);

    // Pin ABI arguments: rdi = ctx, rsi = regs, rdx = entry_native_offset, rcx = out_exit.
    asm.mov_rr(GpReg::R12, GpReg::Rdi);
    asm.mov_rr(GpReg::R13, GpReg::Rsi);
    asm.mov_rm64(GpReg::R14, GpReg::R12, JitRuntimeCtx::OFF_SLOTS_PTR);
    asm.mov_rr(GpReg::R15, GpReg::Rcx);

    asm.test_rr(GpReg::Rdx, GpReg::Rdx);
    asm.jcc(Cond::E, pc0_lbl);
    asm.lea_rip_label(GpReg::Rax, base_lbl);
    asm.add_rr(GpReg::Rax, GpReg::Rdx);
    asm.jmp_r(GpReg::Rax);
}

pub(crate) fn emit_epilogue(asm: &mut Assembler, spill_slots: usize) {
    let sub_bytes = aligned_frame_bytes(spill_slots);
    asm.add_ri32(GpReg::Rsp, sub_bytes);
    asm.pop(GpReg::R15);
    asm.pop(GpReg::R14);
    asm.pop(GpReg::R13);
    asm.pop(GpReg::R12);
    asm.pop(GpReg::Rbx);
    asm.pop(GpReg::Rbp);
    asm.ret();
}

pub(crate) fn emit_exit(
    asm: &mut Assembler,
    kind: JitExitKind,
    pc: u32,
    value_reg: Option<GpReg>,
    epilogue_lbl: Label,
) {
    asm.mov_mi32(GpReg::R15, JitExit::OFF_KIND, kind as u32);
    asm.mov_mi32(GpReg::R15, JitExit::OFF_PC, pc);
    if let Some(reg) = value_reg {
        asm.mov_mr64(GpReg::R15, JitExit::OFF_VALUE, reg);
    }
    asm.jmp(epilogue_lbl);
}

#[inline]
pub(crate) fn reg_disp(reg: u8) -> i32 {
    (reg as i32) * 8
}

#[inline]
pub(crate) fn decode_slot_index(bc: &ComptimeBc, word: u32) -> usize {
    if decode_mode(word) == bc_mode::SLOT {
        decode_imm12(word) as usize
    } else {
        let d = bc.desc_index(word);
        bc.wide_descs[d] as usize
    }
}

#[inline]
pub(crate) fn signed_small_tag(dom: IntDomain) -> Option<u64> {
    match dom {
        IntDomain::I64 | IntDomain::BigInt => Some(layout::IMM_I64_SMALL_TAG),
        IntDomain::Isize => Some(layout::IMM_ISIZE_SMALL_TAG),
        _ => None,
    }
}

/// The tagged 57-bit result fits a 64-bit target. On narrower targets
/// resume at the same instruction for checked target-width arithmetic.
/// Only executed pointer-sized operations create a target dependency.
fn guard_pointer_width(asm: &mut Assembler, dom: Option<IntDomain>, slow: Label) {
    if matches!(dom, Some(IntDomain::Usize | IntDomain::Isize)) {
        asm.movzx_rm8(GpReg::Rax, GpReg::R12, JitRuntimeCtx::OFF_POINTER_BITS);
        asm.cmp_ri32(GpReg::Rax, 64);
        asm.jcc(Cond::Ne, slow);
        asm.mov_mi32(GpReg::R12, JitRuntimeCtx::OFF_USED_POINTER_WIDTH, 1);
    }
}

#[inline]
pub(crate) fn unsigned_small_tag(dom: IntDomain) -> Option<u64> {
    match dom {
        IntDomain::U64 => Some(layout::IMM_U64_SMALL_TAG),
        IntDomain::Usize => Some(layout::IMM_USIZE_SMALL_TAG),
        _ => None,
    }
}

/// Try unboxing an inline `RotatedF64` or `IMM_F64` in `gp` into `xmm`; jump to `fail_lbl`
/// on `BoxedF64`, `Decimal`, `F32`/`F16`/`Bf16`, or any non-f64 tag. Clobbers `gp` and `scratch`.
pub(crate) fn emit_try_unbox_inline_f64(
    asm: &mut Assembler,
    gp: GpReg,
    scratch: GpReg,
    xmm: XmmReg,
    fail_lbl: Label,
) {
    let try_imm_lbl = asm.new_label();
    let ok_lbl = asm.new_label();
    asm.test_ri32(gp, layout::ROT_F64_TAG_MASK as i32);
    asm.jcc(Cond::E, try_imm_lbl);
    asm.ror_ri8(gp, 4);
    asm.movq_xr(xmm, gp);
    asm.jmp(ok_lbl);

    asm.bind(try_imm_lbl);
    asm.mov_rr(scratch, gp);
    asm.and_ri32(scratch, layout::IMM_LOW7_MASK as i32);
    asm.cmp_ri32(scratch, layout::IMM_F64_TAG as i32);
    asm.jcc(Cond::Ne, fail_lbl);
    asm.and_ri32(gp, !(layout::IMM_LOW7_MASK as i32));
    asm.movq_xr(xmm, gp);
    asm.bind(ok_lbl);
}

/// Box `xmm` as `RotatedF64` or `IMM_F64` into `out_gp`; jump to `slow_lbl` if it is a subnormal
/// with non-zero low 7 bits needing `ArenaObj::BoxedF64`.
pub(crate) fn emit_box_inline_f64_or_slow(
    asm: &mut Assembler,
    xmm: XmmReg,
    out_gp: GpReg,
    slow_lbl: Label,
) {
    let ok_lbl = asm.new_label();
    asm.movq_rx(out_gp, xmm);
    asm.rol_ri8(out_gp, 4);
    asm.test_ri32(out_gp, layout::ROT_F64_TAG_MASK as i32);
    asm.jcc(Cond::Ne, ok_lbl);
    asm.ror_ri8(out_gp, 4);
    asm.test_ri32(out_gp, layout::IMM_LOW7_MASK as i32);
    asm.jcc(Cond::Ne, slow_lbl);
    asm.or_ri32(out_gp, layout::IMM_F64_TAG as i32);
    asm.bind(ok_lbl);
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(crate) fn emit_baseline_inst(
    asm: &mut Assembler,
    bc: &ComptimeBc,
    pc: usize,
    word: u32,
    forward_targets: &[Label],
    backward_targets: &[Label],
    finished_lbl: Label,
    epilogue_lbl: Label,
    allow_tier_up: bool,
) {
    let op = decode_op(word);
    let mode = decode_mode(word);
    let dst = decode_dst(word);
    let src1 = decode_src1(word);
    let src2 = decode_src2(word);
    let imm12 = decode_imm12(word);

    match op {
        bc_op::NOP => {}

        bc_op::SAFEPOINT => {
            let ok_lbl = asm.new_label();
            asm.sub_m64_i32(GpReg::R12, JitRuntimeCtx::OFF_STEPS_REMAINING, 1);
            asm.jcc(Cond::Ge, ok_lbl);
            emit_exit(
                asm,
                JitExitKind::BudgetExhausted,
                pc as u32,
                None,
                epilogue_lbl,
            );
            asm.bind(ok_lbl);
        }

        // ── Immediate & Constant Loads ──────────────────────────────────────
        bc_op::LOAD => {
            let raw = match mode {
                bc_mode::IMM => {
                    let v = sext_imm12(imm12) as i64;
                    ComptimeVal::from_i64_small_unchecked(v).raw()
                }
                bc_mode::CONST => bc.consts[imm12 as usize].raw(),
                _ => {
                    let d = bc.desc_index(word);
                    let cidx = bc.wide_descs[d] as usize;
                    bc.consts[cidx].raw()
                }
            };
            asm.mov_ri64(GpReg::Rax, raw);
            asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rax);
        }

        bc_op::LOAD_UNIT => {
            asm.mov_ri64(GpReg::Rax, layout::TAG_UNIT);
            asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rax);
        }

        bc_op::LOAD_TRUE => {
            asm.mov_ri64(GpReg::Rax, layout::TAG_TRUE);
            asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rax);
        }

        bc_op::LOAD_FALSE => {
            asm.mov_ri64(GpReg::Rax, layout::TAG_FALSE);
            asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rax);
        }

        bc_op::LOAD_NULL => {
            asm.mov_ri64(GpReg::Rax, layout::TAG_NULL);
            asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rax);
        }

        // ── Register & Local Slot Moves ─────────────────────────────────────
        bc_op::MOV => {
            if dst != src1 {
                asm.mov_rm64(GpReg::Rax, GpReg::R13, reg_disp(src1));
                asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rax);
            }
        }

        bc_op::SWAP => {
            if dst != src1 {
                asm.mov_rm64(GpReg::Rax, GpReg::R13, reg_disp(dst));
                asm.mov_rm64(GpReg::Rcx, GpReg::R13, reg_disp(src1));
                asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rcx);
                asm.mov_mr64(GpReg::R13, reg_disp(src1), GpReg::Rax);
            }
        }

        bc_op::LOAD_SLOT => {
            let slot = decode_slot_index(bc, word);
            let Some(disp) = slot.checked_mul(8).and_then(|b| i32::try_from(b).ok()) else {
                emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);
                return;
            };
            if slot >= bc.body_local_count as usize {
                // Compiler temporary spill slot: never aliased or SlotRef.
                asm.mov_rm64(GpReg::Rax, GpReg::R14, disp);
                asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rax);
            } else {
                // Body local: fast inline for all non-Uninit, non-SlotRef, non-ArenaHandle scalars!
                // ArenaHandle (low3 == 0) exits to Tier 1 so CoW `arena.mark_shared(v)` runs.
                let slow_lbl = asm.new_label();
                let done_lbl = asm.new_label();
                asm.mov_rm64(GpReg::Rax, GpReg::R14, disp);
                // ArenaHandle has `(raw & 0b111) == 0` (non-zero); immediates & RotatedF64 have low3 != 0.
                asm.test_ri32(GpReg::Rax, 0b111);
                asm.jcc(Cond::E, slow_lbl);
                asm.cmp_ri32(GpReg::Rax, layout::TAG_UNINIT as i32);
                asm.jcc(Cond::E, slow_lbl);
                asm.mov_rr(GpReg::Rcx, GpReg::Rax);
                asm.and_ri32(GpReg::Rcx, layout::IMM_LOW7_MASK as i32);
                asm.cmp_ri32(GpReg::Rcx, layout::IMM_SLOT_REF_TAG as i32);
                asm.jcc(Cond::E, slow_lbl);
                asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rax);
                asm.jmp(done_lbl);

                asm.bind(slow_lbl);
                emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);
                asm.bind(done_lbl);
            }
        }

        bc_op::STORE_SLOT => {
            let slot = decode_slot_index(bc, word);
            let Some(disp) = slot.checked_mul(8).and_then(|b| i32::try_from(b).ok()) else {
                emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);
                return;
            };
            if slot >= bc.body_local_count as usize {
                asm.mov_rm64(GpReg::Rax, GpReg::R13, reg_disp(dst));
                asm.mov_mr64(GpReg::R14, disp, GpReg::Rax);
            } else {
                // Fast inline when `old` is neither `UNINIT` (could be a promoted `SlotCell`) nor
                // `SlotRef`, and the new value is not a `SlotRef`!
                let slow_lbl = asm.new_label();
                let done_lbl = asm.new_label();
                asm.mov_rm64(GpReg::Rcx, GpReg::R14, disp);
                asm.cmp_ri32(GpReg::Rcx, layout::TAG_UNINIT as i32);
                asm.jcc(Cond::E, slow_lbl);
                asm.and_ri32(GpReg::Rcx, layout::IMM_LOW7_MASK as i32);
                asm.cmp_ri32(GpReg::Rcx, layout::IMM_SLOT_REF_TAG as i32);
                asm.jcc(Cond::E, slow_lbl);
                asm.mov_rm64(GpReg::Rax, GpReg::R13, reg_disp(dst));
                asm.mov_rr(GpReg::Rcx, GpReg::Rax);
                asm.and_ri32(GpReg::Rcx, layout::IMM_LOW7_MASK as i32);
                asm.cmp_ri32(GpReg::Rcx, layout::IMM_SLOT_REF_TAG as i32);
                asm.jcc(Cond::E, slow_lbl);
                asm.mov_mr64(GpReg::R14, disp, GpReg::Rax);
                asm.jmp(done_lbl);

                asm.bind(slow_lbl);
                emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);
                asm.bind(done_lbl);
            }
        }

        bc_op::ASSIGN_SLOT => {
            let slot = decode_slot_index(bc, word);
            let Some(disp) = slot.checked_mul(8).and_then(|b| i32::try_from(b).ok()) else {
                emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);
                return;
            };
            if slot >= bc.body_local_count as usize {
                asm.mov_rm64(GpReg::Rax, GpReg::R13, reg_disp(dst));
                asm.mov_mr64(GpReg::R14, disp, GpReg::Rax);
            } else {
                let slow_lbl = asm.new_label();
                let done_lbl = asm.new_label();
                asm.mov_rm64(GpReg::Rcx, GpReg::R14, disp);
                asm.cmp_ri32(GpReg::Rcx, layout::TAG_UNINIT as i32);
                asm.jcc(Cond::E, slow_lbl);
                asm.and_ri32(GpReg::Rcx, layout::IMM_LOW7_MASK as i32);
                asm.cmp_ri32(GpReg::Rcx, layout::IMM_SLOT_REF_TAG as i32);
                asm.jcc(Cond::E, slow_lbl);
                asm.mov_rm64(GpReg::Rax, GpReg::R13, reg_disp(dst));
                asm.mov_rr(GpReg::Rcx, GpReg::Rax);
                asm.and_ri32(GpReg::Rcx, layout::IMM_LOW7_MASK as i32);
                asm.cmp_ri32(GpReg::Rcx, layout::IMM_SLOT_REF_TAG as i32);
                asm.jcc(Cond::E, slow_lbl);
                asm.mov_mr64(GpReg::R14, disp, GpReg::Rax);
                asm.jmp(done_lbl);

                asm.bind(slow_lbl);
                emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);
                asm.bind(done_lbl);
            }
        }

        // ── Integer Arithmetic (57-bit signed & unsigned fast paths) ────────
        bc_op::INT_ADD | bc_op::INT_SUB | bc_op::INT_MUL | bc_op::INT_DIV | bc_op::INT_REM => {
            let dom = IntDomain::inline_domain(decode_sub(word));
            if let Some(tag) = dom.and_then(signed_small_tag) {
                let slow_lbl = asm.new_label();
                let done_lbl = asm.new_label();
                guard_pointer_width(asm, dom, slow_lbl);
                asm.mov_rm64(GpReg::Rax, GpReg::R13, reg_disp(src1));
                asm.mov_rm64(GpReg::Rcx, GpReg::R13, reg_disp(src2));

                // Guard both operands against the domain tag.
                asm.mov_rr(GpReg::Rdx, GpReg::Rax);
                asm.xor_ri32(GpReg::Rdx, tag as i32);
                asm.mov_rr(GpReg::Rsi, GpReg::Rcx);
                asm.xor_ri32(GpReg::Rsi, tag as i32);
                asm.or_rr(GpReg::Rdx, GpReg::Rsi);
                asm.test_ri32(GpReg::Rdx, layout::IMM_LOW7_MASK as i32);
                asm.jcc(Cond::Ne, slow_lbl);

                match op {
                    bc_op::INT_ADD => {
                        asm.sub_ri32(GpReg::Rax, tag as i32);
                        asm.add_rr(GpReg::Rax, GpReg::Rcx);
                        asm.jcc(Cond::O, slow_lbl);
                        asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rax);
                    }
                    bc_op::INT_SUB => {
                        asm.sub_rr(GpReg::Rax, GpReg::Rcx);
                        asm.jcc(Cond::O, slow_lbl);
                        asm.or_ri32(GpReg::Rax, tag as i32);
                        asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rax);
                    }
                    bc_op::INT_MUL => {
                        asm.sar_ri8(GpReg::Rax, 7);
                        asm.sub_ri32(GpReg::Rcx, tag as i32);
                        asm.imul_rr(GpReg::Rax, GpReg::Rcx);
                        asm.jcc(Cond::O, slow_lbl);
                        asm.or_ri32(GpReg::Rax, tag as i32);
                        asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rax);
                    }
                    bc_op::INT_DIV => {
                        asm.sar_ri8(GpReg::Rax, 7);
                        asm.sar_ri8(GpReg::Rcx, 7);
                        asm.test_rr(GpReg::Rcx, GpReg::Rcx);
                        asm.jcc(Cond::E, slow_lbl);
                        asm.cmp_ri32(GpReg::Rcx, -1);
                        asm.jcc(Cond::E, slow_lbl);
                        asm.cqo();
                        asm.idiv_r(GpReg::Rcx);
                        asm.shl_ri8(GpReg::Rax, 7);
                        asm.or_ri32(GpReg::Rax, tag as i32);
                        asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rax);
                    }
                    bc_op::INT_REM => {
                        asm.sar_ri8(GpReg::Rax, 7);
                        asm.sar_ri8(GpReg::Rcx, 7);
                        asm.test_rr(GpReg::Rcx, GpReg::Rcx);
                        asm.jcc(Cond::E, slow_lbl);
                        let not_neg1 = asm.new_label();
                        let rem_done = asm.new_label();
                        asm.cmp_ri32(GpReg::Rcx, -1);
                        asm.jcc(Cond::Ne, not_neg1);
                        asm.mov_ri64(GpReg::Rdx, tag);
                        asm.jmp(rem_done);
                        asm.bind(not_neg1);
                        asm.cqo();
                        asm.idiv_r(GpReg::Rcx);
                        asm.shl_ri8(GpReg::Rdx, 7);
                        asm.or_ri32(GpReg::Rdx, tag as i32);
                        asm.bind(rem_done);
                        asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rdx);
                    }
                    _ => unreachable!(),
                }
                asm.jmp(done_lbl);

                asm.bind(slow_lbl);
                emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);
                asm.bind(done_lbl);
            } else if let Some(utag) = dom.and_then(unsigned_small_tag)
                && matches!(op, bc_op::INT_ADD | bc_op::INT_SUB | bc_op::INT_MUL)
            {
                let slow_lbl = asm.new_label();
                let done_lbl = asm.new_label();
                guard_pointer_width(asm, dom, slow_lbl);
                asm.mov_rm64(GpReg::Rax, GpReg::R13, reg_disp(src1));
                asm.mov_rm64(GpReg::Rcx, GpReg::R13, reg_disp(src2));

                asm.mov_rr(GpReg::Rdx, GpReg::Rax);
                asm.xor_ri32(GpReg::Rdx, utag as i32);
                asm.mov_rr(GpReg::Rsi, GpReg::Rcx);
                asm.xor_ri32(GpReg::Rsi, utag as i32);
                asm.or_rr(GpReg::Rdx, GpReg::Rsi);
                asm.test_ri32(GpReg::Rdx, layout::IMM_LOW7_MASK as i32);
                asm.jcc(Cond::Ne, slow_lbl);

                match op {
                    bc_op::INT_ADD => {
                        asm.sub_ri32(GpReg::Rax, utag as i32);
                        asm.add_rr(GpReg::Rax, GpReg::Rcx);
                        asm.jcc(Cond::B, slow_lbl);
                    }
                    bc_op::INT_SUB => {
                        asm.sub_rr(GpReg::Rax, GpReg::Rcx);
                        asm.jcc(Cond::B, slow_lbl);
                        asm.or_ri32(GpReg::Rax, utag as i32);
                    }
                    bc_op::INT_MUL => {
                        asm.shr_ri8(GpReg::Rax, 7);
                        asm.sub_ri32(GpReg::Rcx, utag as i32);
                        asm.mul_r(GpReg::Rcx);
                        asm.jcc(Cond::O, slow_lbl);
                        asm.or_ri32(GpReg::Rax, utag as i32);
                    }
                    _ => unreachable!(),
                }
                asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rax);
                asm.jmp(done_lbl);

                asm.bind(slow_lbl);
                emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);
                asm.bind(done_lbl);
            } else {
                emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);
            }
        }

        bc_op::INT_NEG => {
            let dom = IntDomain::inline_domain(decode_sub(word));
            if let Some(tag) = dom.and_then(signed_small_tag) {
                let slow_lbl = asm.new_label();
                let done_lbl = asm.new_label();
                guard_pointer_width(asm, dom, slow_lbl);
                asm.mov_rm64(GpReg::Rax, GpReg::R13, reg_disp(src1));
                asm.mov_rr(GpReg::Rcx, GpReg::Rax);
                asm.and_ri32(GpReg::Rcx, layout::IMM_LOW7_MASK as i32);
                asm.cmp_ri32(GpReg::Rcx, tag as i32);
                asm.jcc(Cond::Ne, slow_lbl);
                asm.sub_ri32(GpReg::Rax, tag as i32);
                asm.neg_r(GpReg::Rax);
                asm.jcc(Cond::O, slow_lbl);
                asm.or_ri32(GpReg::Rax, tag as i32);
                asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rax);
                asm.jmp(done_lbl);

                asm.bind(slow_lbl);
                emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);
                asm.bind(done_lbl);
            } else {
                emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);
            }
        }

        // ── SSE2 Scalar f64 Arithmetic ──────────────────────────────────────
        bc_op::FLOAT_ADD | bc_op::FLOAT_SUB | bc_op::FLOAT_MUL | bc_op::FLOAT_DIV => {
            let fdom = FloatDomain::from_u8(decode_sub(word));
            if matches!(fdom, FloatDomain::Auto | FloatDomain::F64) {
                let slow_lbl = asm.new_label();
                let done_lbl = asm.new_label();
                asm.mov_rm64(GpReg::Rax, GpReg::R13, reg_disp(src1));
                asm.mov_rm64(GpReg::Rcx, GpReg::R13, reg_disp(src2));
                emit_try_unbox_inline_f64(asm, GpReg::Rax, GpReg::Rdx, XmmReg::Xmm0, slow_lbl);
                emit_try_unbox_inline_f64(asm, GpReg::Rcx, GpReg::Rdx, XmmReg::Xmm1, slow_lbl);
                match op {
                    bc_op::FLOAT_ADD => asm.addsd(XmmReg::Xmm0, XmmReg::Xmm1),
                    bc_op::FLOAT_SUB => asm.subsd(XmmReg::Xmm0, XmmReg::Xmm1),
                    bc_op::FLOAT_MUL => asm.mulsd(XmmReg::Xmm0, XmmReg::Xmm1),
                    bc_op::FLOAT_DIV => asm.divsd(XmmReg::Xmm0, XmmReg::Xmm1),
                    _ => unreachable!(),
                }
                emit_box_inline_f64_or_slow(asm, XmmReg::Xmm0, GpReg::Rdx, slow_lbl);
                asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rdx);
                asm.jmp(done_lbl);

                asm.bind(slow_lbl);
                emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);
                asm.bind(done_lbl);
            } else {
                emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);
            }
        }

        bc_op::FLOAT_NEG => {
            let fdom = FloatDomain::from_u8(decode_sub(word));
            if matches!(fdom, FloatDomain::Auto | FloatDomain::F64) {
                let slow_lbl = asm.new_label();
                let done_lbl = asm.new_label();
                asm.mov_rm64(GpReg::Rax, GpReg::R13, reg_disp(src1));
                emit_try_unbox_inline_f64(asm, GpReg::Rax, GpReg::Rdx, XmmReg::Xmm0, slow_lbl);
                asm.movq_rx(GpReg::Rax, XmmReg::Xmm0);
                asm.mov_ri64(GpReg::Rcx, 1u64 << 63);
                asm.xor_rr(GpReg::Rax, GpReg::Rcx);
                asm.movq_xr(XmmReg::Xmm0, GpReg::Rax);
                emit_box_inline_f64_or_slow(asm, XmmReg::Xmm0, GpReg::Rdx, slow_lbl);
                asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rdx);
                asm.jmp(done_lbl);

                asm.bind(slow_lbl);
                emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);
                asm.bind(done_lbl);
            } else {
                emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);
            }
        }

        // ── Comparisons & Boolean NOT ───────────────────────────────────────
        bc_op::CMP_EQ
        | bc_op::CMP_NE
        | bc_op::CMP_LT
        | bc_op::CMP_LE
        | bc_op::CMP_GT
        | bc_op::CMP_GE => {
            let check_u64 = asm.new_label();
            let check_usize = asm.new_label();
            let check_f64 = asm.new_label();
            let check_bool = asm.new_label();
            let do_unsigned = asm.new_label();
            let slow_lbl = asm.new_label();
            let done_lbl = asm.new_label();

            let signed_cond = match op {
                bc_op::CMP_EQ => Cond::E,
                bc_op::CMP_NE => Cond::Ne,
                bc_op::CMP_LT => Cond::L,
                bc_op::CMP_LE => Cond::Le,
                bc_op::CMP_GT => Cond::G,
                bc_op::CMP_GE => Cond::Ge,
                _ => unreachable!(),
            };
            let unsigned_cond = match op {
                bc_op::CMP_EQ => Cond::E,
                bc_op::CMP_NE => Cond::Ne,
                bc_op::CMP_LT => Cond::B,
                bc_op::CMP_LE => Cond::Be,
                bc_op::CMP_GT => Cond::A,
                bc_op::CMP_GE => Cond::Ae,
                _ => unreachable!(),
            };

            asm.mov_rm64(GpReg::Rax, GpReg::R13, reg_disp(src1));
            asm.mov_rm64(GpReg::Rcx, GpReg::R13, reg_disp(src2));

            // 1. Both `IMM_I64_SMALL`
            asm.mov_rr(GpReg::Rdx, GpReg::Rax);
            asm.xor_ri32(GpReg::Rdx, layout::IMM_I64_SMALL_TAG as i32);
            asm.mov_rr(GpReg::Rsi, GpReg::Rcx);
            asm.xor_ri32(GpReg::Rsi, layout::IMM_I64_SMALL_TAG as i32);
            asm.or_rr(GpReg::Rdx, GpReg::Rsi);
            asm.test_ri32(GpReg::Rdx, layout::IMM_LOW7_MASK as i32);
            asm.jcc(Cond::Ne, check_u64);

            asm.cmp_rr(GpReg::Rax, GpReg::Rcx);
            asm.mov_ri64(GpReg::Rdx, layout::TAG_FALSE);
            asm.mov_ri64(GpReg::Rsi, layout::TAG_TRUE);
            asm.cmovcc(signed_cond, GpReg::Rdx, GpReg::Rsi);
            asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rdx);
            asm.jmp(done_lbl);

            // 2. Both `IMM_U64_SMALL` or both `IMM_USIZE_SMALL`
            asm.bind(check_u64);
            asm.mov_rr(GpReg::Rdx, GpReg::Rax);
            asm.xor_ri32(GpReg::Rdx, layout::IMM_U64_SMALL_TAG as i32);
            asm.mov_rr(GpReg::Rsi, GpReg::Rcx);
            asm.xor_ri32(GpReg::Rsi, layout::IMM_U64_SMALL_TAG as i32);
            asm.or_rr(GpReg::Rdx, GpReg::Rsi);
            asm.test_ri32(GpReg::Rdx, layout::IMM_LOW7_MASK as i32);
            asm.jcc(Cond::E, do_unsigned);

            asm.bind(check_usize);
            asm.mov_rr(GpReg::Rdx, GpReg::Rax);
            asm.xor_ri32(GpReg::Rdx, layout::IMM_USIZE_SMALL_TAG as i32);
            asm.mov_rr(GpReg::Rsi, GpReg::Rcx);
            asm.xor_ri32(GpReg::Rsi, layout::IMM_USIZE_SMALL_TAG as i32);
            asm.or_rr(GpReg::Rdx, GpReg::Rsi);
            asm.test_ri32(GpReg::Rdx, layout::IMM_LOW7_MASK as i32);
            asm.jcc(Cond::Ne, check_f64);

            asm.bind(do_unsigned);
            asm.cmp_rr(GpReg::Rax, GpReg::Rcx);
            asm.mov_ri64(GpReg::Rdx, layout::TAG_FALSE);
            asm.mov_ri64(GpReg::Rsi, layout::TAG_TRUE);
            asm.cmovcc(unsigned_cond, GpReg::Rdx, GpReg::Rsi);
            asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rdx);
            asm.jmp(done_lbl);

            // 3. Inline `f64` (`ucomisd`, unordered NaN `PF=1` falls back to Tier 1)
            asm.bind(check_f64);
            asm.mov_rr(GpReg::Rdi, GpReg::Rax);
            asm.mov_rr(GpReg::Rsi, GpReg::Rcx);
            emit_try_unbox_inline_f64(asm, GpReg::Rdi, GpReg::Rdx, XmmReg::Xmm0, check_bool);
            emit_try_unbox_inline_f64(asm, GpReg::Rsi, GpReg::Rdx, XmmReg::Xmm1, check_bool);
            asm.ucomisd(XmmReg::Xmm0, XmmReg::Xmm1);
            asm.jcc(Cond::P, slow_lbl);
            asm.mov_ri64(GpReg::Rdx, layout::TAG_FALSE);
            asm.mov_ri64(GpReg::Rsi, layout::TAG_TRUE);
            asm.cmovcc(unsigned_cond, GpReg::Rdx, GpReg::Rsi);
            asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rdx);
            asm.jmp(done_lbl);

            // 4. Both `Bool` for `CMP_EQ` / `CMP_NE`
            asm.bind(check_bool);
            if matches!(op, bc_op::CMP_EQ | bc_op::CMP_NE) {
                asm.mov_rr(GpReg::Rdx, GpReg::Rax);
                asm.and_ri32(GpReg::Rdx, layout::IMM_BOOL_MASK_NO_BIT7);
                asm.cmp_ri32(GpReg::Rdx, layout::TAG_FALSE as i32);
                asm.jcc(Cond::Ne, slow_lbl);
                asm.mov_rr(GpReg::Rdx, GpReg::Rcx);
                asm.and_ri32(GpReg::Rdx, layout::IMM_BOOL_MASK_NO_BIT7);
                asm.cmp_ri32(GpReg::Rdx, layout::TAG_FALSE as i32);
                asm.jcc(Cond::Ne, slow_lbl);
                asm.cmp_rr(GpReg::Rax, GpReg::Rcx);
                asm.mov_ri64(GpReg::Rdx, layout::TAG_FALSE);
                asm.mov_ri64(GpReg::Rsi, layout::TAG_TRUE);
                asm.cmovcc(signed_cond, GpReg::Rdx, GpReg::Rsi);
                asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rdx);
                asm.jmp(done_lbl);
            }

            asm.bind(slow_lbl);
            emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);
            asm.bind(done_lbl);
        }

        bc_op::NOT => {
            let slow_lbl = asm.new_label();
            let done_lbl = asm.new_label();
            asm.mov_rm64(GpReg::Rax, GpReg::R13, reg_disp(src1));
            asm.mov_rr(GpReg::Rcx, GpReg::Rax);
            asm.and_ri32(GpReg::Rcx, layout::IMM_BOOL_MASK_NO_BIT7);
            asm.cmp_ri32(GpReg::Rcx, layout::TAG_FALSE as i32);
            asm.jcc(Cond::Ne, slow_lbl);
            asm.xor_ri32(GpReg::Rax, 0x80);
            asm.mov_mr64(GpReg::R13, reg_disp(dst), GpReg::Rax);
            asm.jmp(done_lbl);

            asm.bind(slow_lbl);
            emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);
            asm.bind(done_lbl);
        }

        // ── Direct Native Control Flow & Hot Back-Edge OSR ──────────────────
        bc_op::JMP => {
            let rel = decode_offset17(word);
            emit_jump_target(
                asm,
                bc.code.len(),
                pc,
                rel,
                forward_targets,
                backward_targets,
                finished_lbl,
            );
        }

        bc_op::JMP_FAR => {
            let rel = decode_offset22(word);
            emit_jump_target(
                asm,
                bc.code.len(),
                pc,
                rel,
                forward_targets,
                backward_targets,
                finished_lbl,
            );
        }

        bc_op::JMP_BACK => {
            let rel = decode_offset17(word);
            let target_pc = (pc as isize + rel as isize) as usize;

            // 1. Exact `VmBudget` step check on back-edge!
            let budget_ok = asm.new_label();
            asm.sub_m64_i32(GpReg::R12, JitRuntimeCtx::OFF_STEPS_REMAINING, 1);
            asm.jcc(Cond::Ge, budget_ok);
            emit_exit(
                asm,
                JitExitKind::BudgetExhausted,
                target_pc as u32,
                None,
                epilogue_lbl,
            );
            asm.bind(budget_ok);

            // 2. Increment hotness counter & optionally request Stage 2B TierUp OSR.
            asm.mov_rm64(GpReg::Rax, GpReg::R12, JitRuntimeCtx::OFF_HOTNESS_PTR);
            asm.add_m64_i32(GpReg::Rax, 0, 1);
            if allow_tier_up {
                let skip_tier = asm.new_label();
                asm.movzx_rm8(GpReg::Rcx, GpReg::R12, JitRuntimeCtx::OFF_ALLOW_TIER_UP);
                asm.test_rr(GpReg::Rcx, GpReg::Rcx);
                asm.jcc(Cond::E, skip_tier);
                asm.mov_rm64(GpReg::Rcx, GpReg::Rax, 0);
                asm.cmp_ri32(GpReg::Rcx, OSR_HOTNESS_THRESHOLD as i32);
                asm.jcc(Cond::B, skip_tier);
                emit_exit(
                    asm,
                    JitExitKind::TierUp,
                    target_pc as u32,
                    None,
                    epilogue_lbl,
                );
                asm.bind(skip_tier);
            }

            if target_pc >= bc.code.len() {
                asm.jmp(finished_lbl);
            } else {
                asm.jmp(backward_targets[target_pc]);
            }
        }

        bc_op::JMP_IF | bc_op::JMP_IF_NOT => {
            let rel = decode_offset17(word);
            let taken_lbl = asm.new_label();
            let fallthrough_lbl = asm.new_label();
            let slow_lbl = asm.new_label();

            asm.mov_rm64(GpReg::Rax, GpReg::R13, reg_disp(dst));
            if op == bc_op::JMP_IF {
                asm.cmp_ri32(GpReg::Rax, layout::TAG_TRUE as i32);
                asm.jcc(Cond::E, taken_lbl);
                asm.cmp_ri32(GpReg::Rax, layout::TAG_FALSE as i32);
                asm.jcc(Cond::E, fallthrough_lbl);
            } else {
                asm.cmp_ri32(GpReg::Rax, layout::TAG_FALSE as i32);
                asm.jcc(Cond::E, taken_lbl);
                asm.cmp_ri32(GpReg::Rax, layout::TAG_TRUE as i32);
                asm.jcc(Cond::E, fallthrough_lbl);
            }

            asm.bind(slow_lbl);
            emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);

            asm.bind(taken_lbl);
            emit_jump_target(
                asm,
                bc.code.len(),
                pc,
                rel,
                forward_targets,
                backward_targets,
                finished_lbl,
            );
            asm.bind(fallthrough_lbl);
        }

        bc_op::JMP_IF_NULL | bc_op::JMP_IF_NOT_NULL => {
            let rel = decode_offset17(word);
            let taken_lbl = asm.new_label();
            let fallthrough_lbl = asm.new_label();
            asm.mov_rm64(GpReg::Rax, GpReg::R13, reg_disp(dst));
            asm.cmp_ri32(GpReg::Rax, layout::TAG_NULL as i32);
            if op == bc_op::JMP_IF_NULL {
                asm.jcc(Cond::E, taken_lbl);
            } else {
                asm.jcc(Cond::Ne, taken_lbl);
            }
            asm.jmp(fallthrough_lbl);

            asm.bind(taken_lbl);
            emit_jump_target(
                asm,
                bc.code.len(),
                pc,
                rel,
                forward_targets,
                backward_targets,
                finished_lbl,
            );
            asm.bind(fallthrough_lbl);
        }

        bc_op::RETURN => {
            asm.mov_rm64(GpReg::Rax, GpReg::R13, reg_disp(dst));
            emit_exit(
                asm,
                JitExitKind::Return,
                pc as u32,
                Some(GpReg::Rax),
                epilogue_lbl,
            );
        }

        bc_op::RETURN_UNIT => {
            emit_exit(asm, JitExitKind::ReturnUnit, pc as u32, None, epilogue_lbl);
        }

        bc_op::HOST_OBSERVE => {
            emit_exit(asm, JitExitKind::HostObserve, pc as u32, None, epilogue_lbl);
        }

        bc_op::MATCH_FAIL | bc_op::REJECT_PTR | bc_op::COMPILE_ERROR | bc_op::UNREACHABLE => {
            emit_exit(asm, JitExitKind::Trap, pc as u32, None, epilogue_lbl);
        }

        // Everything else (calls, aggregates, reflection, pattern tests, BigInt, etc.):
        // cleanly hand off `pc` to Tier 1 and re-enter native code afterwards!
        _ => {
            emit_exit(asm, JitExitKind::InterpretAt, pc as u32, None, epilogue_lbl);
        }
    }
}

fn emit_jump_target(
    asm: &mut Assembler,
    code_len: usize,
    pc: usize,
    rel: i32,
    forward_targets: &[Label],
    backward_targets: &[Label],
    finished_lbl: Label,
) {
    let target = (pc as isize + rel as isize) as usize;
    if target >= code_len {
        asm.jmp(finished_lbl);
    } else if rel <= 0 {
        asm.jmp(backward_targets[target]);
    } else {
        asm.jmp(forward_targets[target]);
    }
}

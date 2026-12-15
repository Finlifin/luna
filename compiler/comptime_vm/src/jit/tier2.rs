//! Stage 2B — Natural-Loop GP/XMM Unboxed Specializing JIT Compiler for [`ComptimeBc`]
//! (`03-body-ir-and-comptime.md` §三.5).
//!
//! Adapted from Nessa's `tier2.rs`:
//! 1. Discovers innermost single-entry natural loops over `bc.code` (`JMP_BACK` latches).
//! 2. Performs upward-exposed (`live_in`) liveness analysis and fixed-point scalar type
//!    inference (`I64`, `F64`, `Bool`) across virtual registers (`r0..r31`) and `local_slots`.
//! 3. Allocates hot loop variables to 7 dedicated `x86_64` GP registers (`rbx, r8..r11, rsi, rdi`)
//!    and 14 dedicated SSE2 `XMM` registers (`xmm0..5, xmm8..15`) with stack spill slots as needed.
//! 4. Emits Preheader / OSR runtime tag guards + unboxing at the loop header, executes the hot
//!    loop body with **ZERO tag shifts, ZERO slot memory traffic, and ZERO heap allocations**,
//!    checks exact `VmBudget` steps on `JMP_BACK` and 57-bit signed range on integer ops, and
//!    re-boxes modified live state ONLY on loop exit, `BudgetExhausted`, or overflow deopt!

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::bytecode::{
    ComptimeBc, bc_mode, bc_op, decode_dst, decode_imm12, decode_mode, decode_offset17,
    decode_offset22, decode_op, decode_src1, decode_src2, decode_sub, sext_imm12,
};
use crate::val_ops::{FloatDomain, IntDomain};
use crate::value::{ComptimeVal, layout};

use super::code_cache::JitError;
use super::tier1::{
    decode_slot_index, emit_baseline_inst, emit_epilogue, emit_exit, emit_prologue,
    signed_small_tag,
};
use super::x86_64::{Assembler, Cond, GpReg, Label, XmmReg};
use super::{EmittedNativeCode, JitExitKind, JitRuntimeCtx, MAX_DEOPTS};

const GP_REG_COUNT: usize = 32;

const MAX_TRACKED_SLOTS: usize = 64;

const LOOP_GP_POOL: [GpReg; 7] = [
    GpReg::Rbx,
    GpReg::R8,
    GpReg::R9,
    GpReg::R10,
    GpReg::R11,
    GpReg::Rsi,
    GpReg::Rdi,
];

const LOOP_XMM_POOL: [XmmReg; 14] = [
    XmmReg::Xmm0,
    XmmReg::Xmm1,
    XmmReg::Xmm2,
    XmmReg::Xmm3,
    XmmReg::Xmm4,
    XmmReg::Xmm5,
    XmmReg::Xmm8,
    XmmReg::Xmm9,
    XmmReg::Xmm10,
    XmmReg::Xmm11,
    XmmReg::Xmm12,
    XmmReg::Xmm13,
    XmmReg::Xmm14,
    XmmReg::Xmm15,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ScalarType {
    /// 57-bit signed `IMM_I64_SMALL` at loop boundary; raw signed `i64` inside loop.
    I64,
    /// `RotatedF64` / `IMM_F64` at boundary; raw IEEE-754 `f64` inside loop.
    F64,
    /// `TAG_FALSE`/`TAG_TRUE` at boundary; `0` or `1` (`u64`) inside loop.
    Bool,
    /// `TAG_UNIT` singleton (emits ZERO instructions inside the loop, boxes to `TAG_UNIT` on exit!).
    Unit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PhysLoc {
    Gp(GpReg),
    Xmm(XmmReg),
    Spill(i32),
    ConstUnit,
}

#[derive(Clone, Debug)]
struct SlotVar {
    slot_idx: u32,
    ty: ScalarType,
    live_in: bool,
    modified: bool,
    loc: PhysLoc,
    f64_save_disp: Option<i32>,
}

#[derive(Clone, Copy, Debug)]
struct RegTypedLoc {
    loc: PhysLoc,
    f64_save_disp: Option<i32>,
}

struct LoopPlan {
    header_pc: usize,
    body_pcs: Vec<usize>,
    pc_to_idx: BTreeMap<usize, usize>,
    slots: Vec<SlotVar>,
    slot_map: BTreeMap<u32, usize>,
    reg_locs: BTreeMap<(u8, ScalarType), RegTypedLoc>,
    reg_in: Vec<[Option<ScalarType>; GP_REG_COUNT]>,
    exit_reg_types: BTreeMap<usize, [Option<ScalarType>; GP_REG_COUNT]>,
    reg_live_in: [Option<ScalarType>; GP_REG_COUNT],
    reg_modified: [bool; GP_REG_COUNT],
    slot_dirty_disp: i32,
    reg_dirty_disp: i32,
}

/// Compile `bc` with Stage 2B Natural-Loop OSR specialization + baseline skeleton.
pub(crate) fn compile_osr(bc: &ComptimeBc) -> Result<EmittedNativeCode, JitError> {
    if bc.code.is_empty() {
        return Err(JitError::UnsupportedBytecode("empty ComptimeBc"));
    }

    let mut spill_counter = 0usize;
    let loops = discover_and_plan_loops(bc, &mut spill_counter);
    if loops.is_empty() {
        return Err(JitError::UnsupportedBytecode(
            "no eligible natural numeric loop",
        ));
    }

    let mut asm = Assembler::with_capacity(bc.code.len() * 48 + 512);
    let base_lbl = asm.new_label();
    let epilogue_lbl = asm.new_label();
    let finished_lbl = asm.new_label();

    let baseline_labels: Vec<Label> = (0..bc.code.len()).map(|_| asm.new_label()).collect();
    let mut header_entry_labels: BTreeMap<usize, Label> = BTreeMap::new();
    let mut backedge_reentry_labels = baseline_labels.clone();

    for plan in &loops {
        header_entry_labels.insert(plan.header_pc, asm.new_label());
        backedge_reentry_labels[plan.header_pc] = asm.new_label();
    }

    let mut forward_targets = baseline_labels.clone();
    for (&hdr, &entry_lbl) in &header_entry_labels {
        forward_targets[hdr] = entry_lbl;
    }

    let pc0_entry_lbl = header_entry_labels
        .get(&0)
        .copied()
        .unwrap_or(baseline_labels[0]);
    emit_prologue(&mut asm, base_lbl, pc0_entry_lbl, spill_counter);

    let mut pc_offsets = vec![u32::MAX; bc.code.len()];

    // 1. Complete Baseline skeleton (surrounding code + post-deopt fallback).
    for (pc, &word) in bc.code.iter().enumerate() {
        if let Some(&entry_lbl) = header_entry_labels.get(&pc)
            && pc > 0
            && can_fall_through(bc.code[pc - 1])
        {
            asm.jmp(entry_lbl);
        }

        asm.bind(baseline_labels[pc]);
        if !header_entry_labels.contains_key(&pc) {
            pc_offsets[pc] = asm.offset() as u32;
        }
        emit_baseline_inst(
            &mut asm,
            bc,
            pc,
            word,
            &forward_targets,
            &backedge_reentry_labels,
            finished_lbl,
            epilogue_lbl,
            false,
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

    // Gate baseline back-edges so loops re-enter Tier-2 unless `deopt_count >= MAX_DEOPTS`.
    for plan in &loops {
        let gate_lbl = backedge_reentry_labels[plan.header_pc];
        let entry_lbl = header_entry_labels[&plan.header_pc];
        asm.bind(gate_lbl);
        asm.mov_rm64(GpReg::Rax, GpReg::R12, JitRuntimeCtx::OFF_DEOPT_PTR);
        asm.mov_rm32(GpReg::Rax, GpReg::Rax, 0);
        asm.cmp_ri32(GpReg::Rax, MAX_DEOPTS as i32);
        asm.jcc(Cond::B, entry_lbl);
        asm.jmp(baseline_labels[plan.header_pc]);
    }

    // 2. Specialized unboxed loop bodies.
    for plan in &loops {
        let entry_lbl = header_entry_labels[&plan.header_pc];
        asm.bind(entry_lbl);
        pc_offsets[plan.header_pc] = asm.offset() as u32;
        emit_specialized_loop(
            &mut asm,
            bc,
            plan,
            &baseline_labels,
            finished_lbl,
            epilogue_lbl,
        )?;
    }

    asm.bind(epilogue_lbl);
    emit_epilogue(&mut asm, spill_counter);

    let bytes = asm.finish()?;
    Ok(EmittedNativeCode {
        bytes,
        pc_offsets: pc_offsets.into_boxed_slice(),
        specialized_loops: loops.len(),
    })
}

#[inline]
fn can_fall_through(word: u32) -> bool {
    !matches!(
        decode_op(word),
        bc_op::JMP
            | bc_op::JMP_FAR
            | bc_op::JMP_BACK
            | bc_op::RETURN
            | bc_op::RETURN_UNIT
            | bc_op::UNREACHABLE
            | bc_op::MATCH_FAIL
            | bc_op::REJECT_PTR
            | bc_op::COMPILE_ERROR
    )
}

#[inline]
fn jump_offset(word: u32) -> Option<i32> {
    match decode_op(word) {
        bc_op::JMP
        | bc_op::JMP_IF
        | bc_op::JMP_IF_NOT
        | bc_op::JMP_IF_NULL
        | bc_op::JMP_IF_NOT_NULL
        | bc_op::JMP_BACK => Some(decode_offset17(word)),
        bc_op::JMP_FAR => Some(decode_offset22(word)),
        _ => None,
    }
}

#[inline]
fn next_spill_disp(spill_counter: &mut usize) -> i32 {
    let idx = *spill_counter;
    *spill_counter += 1;
    // Callee-saved pushes (`rbx`, `r12`, `r13`, `r14`, `r15`) occupy `[rbp - 40 .. rbp]`.
    -40 - ((idx as i32 + 1) * 8)
}

fn load_const_val(bc: &ComptimeBc, word: u32) -> Option<ComptimeVal> {
    match decode_mode(word) {
        bc_mode::IMM => {
            let v = sext_imm12(decode_imm12(word)) as i64;
            Some(ComptimeVal::from_i64_small_unchecked(v))
        }
        bc_mode::CONST => bc.consts.get(decode_imm12(word) as usize).copied(),
        _ => {
            let d = bc.desc_index(word);
            let cidx = *bc.wide_descs.get(d)? as usize;
            bc.consts.get(cidx).copied()
        }
    }
}

fn scalar_type_of_const(val: ComptimeVal) -> Option<ScalarType> {
    if val.as_i64_small().is_some() {
        Some(ScalarType::I64)
    } else if val.as_f64_bits_inline().is_some() {
        Some(ScalarType::F64)
    } else if val.as_bool().is_some() {
        Some(ScalarType::Bool)
    } else if val.is_unit() {
        Some(ScalarType::Unit)
    } else {
        None
    }
}

// ============================================================================
// Natural Loop Discovery, Liveness & Fixed-Point Scalar Type Inference
// ============================================================================

fn discover_and_plan_loops(bc: &ComptimeBc, spill_counter: &mut usize) -> Vec<LoopPlan> {
    let len = bc.code.len();
    let mut succs: Vec<Vec<usize>> = vec![Vec::new(); len];
    let mut backedges_by_header: BTreeMap<usize, Vec<usize>> = BTreeMap::new();

    for (pc, &word) in bc.code.iter().enumerate() {
        if let Some(off) = jump_offset(word) {
            let tgt_i = (pc as isize) + (off as isize);
            if tgt_i < 0 || (tgt_i as usize) > len {
                return Vec::new();
            }
            let tgt = tgt_i as usize;
            succs[pc].push(tgt);
            if off <= 0 && tgt <= pc && tgt < len {
                backedges_by_header.entry(tgt).or_default().push(pc);
            }
        }
        if can_fall_through(word) {
            let next = pc + 1;
            if !succs[pc].contains(&next) {
                succs[pc].push(next);
            }
        }
    }

    // Forward reachability from `pc = 0`.
    let mut reachable = vec![false; len];
    let mut q = VecDeque::new();
    reachable[0] = true;
    q.push_back(0usize);
    while let Some(pc) = q.pop_front() {
        for &s in &succs[pc] {
            if s < len && !reachable[s] {
                reachable[s] = true;
                q.push_back(s);
            }
        }
    }

    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); len];
    for (pc, s_list) in succs.iter().enumerate() {
        if !reachable[pc] {
            continue;
        }
        for &s in s_list {
            if s < len {
                preds[s].push(pc);
            }
        }
    }

    let mut candidates: Vec<(usize, Vec<usize>)> = Vec::new();
    for (header_pc, latches) in backedges_by_header {
        if !reachable[header_pc] {
            continue;
        }
        let mut body_set: BTreeSet<usize> = BTreeSet::new();
        body_set.insert(header_pc);
        let mut work = VecDeque::new();
        let mut any_latch = false;
        for latch_pc in latches {
            if reachable[latch_pc] {
                any_latch = true;
                if body_set.insert(latch_pc) {
                    work.push_back(latch_pc);
                }
            }
        }
        if !any_latch {
            continue;
        }
        while let Some(u) = work.pop_front() {
            if u == header_pc {
                continue;
            }
            for &p in &preds[u] {
                if body_set.insert(p) {
                    work.push_back(p);
                }
            }
        }

        let single_entry = body_set.iter().all(|&u| {
            u == header_pc || (u > header_pc && preds[u].iter().all(|p| body_set.contains(p)))
        });
        if !single_entry {
            continue;
        }
        let nested_backedge = body_set.iter().any(|&u| {
            succs[u]
                .iter()
                .any(|&s| body_set.contains(&s) && s <= u && s != header_pc)
        });
        if nested_backedge {
            continue;
        }
        candidates.push((header_pc, body_set.into_iter().collect()));
    }

    candidates.sort_by_key(|(h, body)| (body.len(), *h));
    let pre_slot_hints = collect_pre_loop_slot_hints(bc);

    let mut accepted_pcs: BTreeSet<usize> = BTreeSet::new();
    let mut plans = Vec::new();
    for (header_pc, body_pcs) in candidates {
        if body_pcs.iter().any(|pc| accepted_pcs.contains(pc)) {
            continue;
        }
        if let Some(plan) = analyze_loop_candidate(
            bc,
            &preds,
            header_pc,
            body_pcs,
            &pre_slot_hints,
            spill_counter,
        ) {
            accepted_pcs.extend(plan.body_pcs.iter().copied());
            plans.push(plan);
        }
    }
    plans.sort_by_key(|p| p.header_pc);
    plans
}

fn collect_pre_loop_slot_hints(bc: &ComptimeBc) -> BTreeMap<u32, ScalarType> {
    let mut reg_hints = [None::<ScalarType>; GP_REG_COUNT];
    let mut slot_hints: BTreeMap<u32, ScalarType> = BTreeMap::new();
    for &word in &bc.code {
        let op = decode_op(word);
        let dst = decode_dst(word) as usize;
        match op {
            bc_op::LOAD => {
                reg_hints[dst] = load_const_val(bc, word).and_then(scalar_type_of_const);
            }
            bc_op::LOAD_TRUE | bc_op::LOAD_FALSE => {
                reg_hints[dst] = Some(ScalarType::Bool);
            }
            bc_op::STORE_SLOT | bc_op::ASSIGN_SLOT => {
                let slot = decode_slot_index(bc, word) as u32;
                if let Some(ty) = reg_hints[dst] {
                    slot_hints.entry(slot).or_insert(ty);
                }
            }
            bc_op::LOAD_SLOT => {
                let slot = decode_slot_index(bc, word) as u32;
                reg_hints[dst] = slot_hints.get(&slot).copied();
            }
            bc_op::MOV => {
                reg_hints[dst] = reg_hints[decode_src1(word) as usize];
            }
            _ => {}
        }
    }
    slot_hints
}

#[allow(clippy::too_many_lines)]
fn analyze_loop_candidate(
    bc: &ComptimeBc,
    preds: &[Vec<usize>],
    header_pc: usize,
    body_pcs: Vec<usize>,
    pre_slot_hints: &BTreeMap<u32, ScalarType>,
    spill_counter: &mut usize,
) -> Option<LoopPlan> {
    if body_pcs.is_empty() || body_pcs[0] != header_pc {
        return None;
    }
    let pc_to_idx: BTreeMap<usize, usize> = body_pcs
        .iter()
        .copied()
        .enumerate()
        .map(|(idx, pc)| (pc, idx))
        .collect();

    let mut slot_set: BTreeSet<u32> = BTreeSet::new();
    let mut slot_modified_set: BTreeSet<u32> = BTreeSet::new();
    let mut reg_modified = [false; GP_REG_COUNT];
    let mut exit_pcs: BTreeSet<usize> = BTreeSet::new();

    // 1. Validate that every instruction in the loop body is eligible for unboxed execution.
    for &pc in &body_pcs {
        let word = bc.code[pc];
        let op = decode_op(word);
        let dst = decode_dst(word) as usize;
        match op {
            bc_op::NOP | bc_op::SAFEPOINT => {}
            bc_op::MOV => {
                reg_modified[dst] = true;
            }
            bc_op::SWAP => {
                reg_modified[dst] = true;
                reg_modified[decode_src1(word) as usize] = true;
            }
            bc_op::LOAD_SLOT => {
                let slot = decode_slot_index(bc, word) as u32;
                slot_set.insert(slot);
                reg_modified[dst] = true;
            }
            bc_op::STORE_SLOT | bc_op::ASSIGN_SLOT => {
                let slot = decode_slot_index(bc, word) as u32;
                slot_set.insert(slot);
                slot_modified_set.insert(slot);
            }
            bc_op::LOAD => {
                let val = load_const_val(bc, word)?;
                scalar_type_of_const(val)?;
                reg_modified[dst] = true;
            }
            bc_op::LOAD_TRUE | bc_op::LOAD_FALSE | bc_op::NOT => {
                reg_modified[dst] = true;
            }
            bc_op::LOAD_UNIT => {
                reg_modified[dst] = true;
            }
            bc_op::INT_ADD
            | bc_op::INT_SUB
            | bc_op::INT_MUL
            | bc_op::INT_DIV
            | bc_op::INT_REM
            | bc_op::INT_NEG => {
                let dom = IntDomain::inline_domain(decode_sub(word))?;
                // Specialized I64 slots rebox as I64. Pointer-sized arithmetic
                // needs its own tag and the baseline target-width guard.
                if signed_small_tag(dom) != Some(layout::IMM_I64_SMALL_TAG) {
                    return None;
                }
                reg_modified[dst] = true;
            }
            bc_op::FLOAT_ADD
            | bc_op::FLOAT_SUB
            | bc_op::FLOAT_MUL
            | bc_op::FLOAT_DIV
            | bc_op::FLOAT_NEG => {
                let fdom = FloatDomain::from_u8(decode_sub(word));
                if !matches!(fdom, FloatDomain::Auto | FloatDomain::F64) {
                    return None;
                }
                reg_modified[dst] = true;
            }
            bc_op::CMP_EQ
            | bc_op::CMP_NE
            | bc_op::CMP_LT
            | bc_op::CMP_LE
            | bc_op::CMP_GT
            | bc_op::CMP_GE => {
                reg_modified[dst] = true;
            }
            bc_op::JMP | bc_op::JMP_FAR | bc_op::JMP_BACK | bc_op::JMP_IF | bc_op::JMP_IF_NOT => {
                let off = jump_offset(word)?;
                let target = ((pc as isize) + (off as isize)) as usize;
                if !pc_to_idx.contains_key(&target) {
                    exit_pcs.insert(target);
                }
                if can_fall_through(word) && !pc_to_idx.contains_key(&(pc + 1)) {
                    exit_pcs.insert(pc + 1);
                }
            }
            bc_op::RETURN | bc_op::RETURN_UNIT => {
                exit_pcs.insert(pc);
            }
            _ => return None,
        }
        if can_fall_through(word) && !pc_to_idx.contains_key(&(pc + 1)) {
            exit_pcs.insert(pc + 1);
        }
    }

    if slot_set.len() > MAX_TRACKED_SLOTS {
        return None;
    }

    // 2. Compute upward-exposed (`live_in`) slots & registers at `header_pc`.
    let (live_in_slots, live_in_regs_mask) =
        compute_loop_upward_exposed(bc, header_pc, &body_pcs, &pc_to_idx);

    // 3. Seed & iteratively refine `ScalarType` for slots and live-in registers.
    let mut slot_types: BTreeMap<u32, ScalarType> = BTreeMap::new();
    for &slot in &slot_set {
        if let Some(&hint) = pre_slot_hints.get(&slot) {
            slot_types.insert(slot, hint);
        }
    }

    let mut reg_live_in = [None::<ScalarType>; GP_REG_COUNT];
    for (r, slot) in reg_live_in.iter_mut().enumerate() {
        if (live_in_regs_mask & (1u32 << r)) != 0 {
            *slot = Some(ScalarType::I64);
        }
    }

    for _pass in 0..8 {
        let mut changed = false;
        let mut cur_regs = reg_live_in;
        for &pc in &body_pcs {
            let word = bc.code[pc];
            let op = decode_op(word);
            let dst = decode_dst(word) as usize;
            let s1 = decode_src1(word) as usize;
            let s2 = decode_src2(word) as usize;
            match op {
                bc_op::LOAD => {
                    cur_regs[dst] = load_const_val(bc, word).and_then(scalar_type_of_const);
                }
                bc_op::LOAD_TRUE | bc_op::LOAD_FALSE | bc_op::NOT => {
                    cur_regs[dst] = Some(ScalarType::Bool);
                }
                bc_op::LOAD_UNIT => {
                    cur_regs[dst] = Some(ScalarType::Unit);
                }
                bc_op::LOAD_SLOT => {
                    let slot = decode_slot_index(bc, word) as u32;
                    cur_regs[dst] = slot_types.get(&slot).copied();
                }
                bc_op::STORE_SLOT | bc_op::ASSIGN_SLOT => {
                    let slot = decode_slot_index(bc, word) as u32;
                    if let Some(ty) = cur_regs[dst]
                        && slot_types.get(&slot) != Some(&ty)
                    {
                        slot_types.insert(slot, ty);
                        changed = true;
                    }
                }
                bc_op::MOV => {
                    cur_regs[dst] = cur_regs[s1];
                }
                bc_op::SWAP => {
                    cur_regs.swap(dst, s1);
                }
                bc_op::INT_ADD
                | bc_op::INT_SUB
                | bc_op::INT_MUL
                | bc_op::INT_DIV
                | bc_op::INT_REM
                | bc_op::INT_NEG => {
                    cur_regs[dst] = Some(ScalarType::I64);
                    if cur_regs[s1].is_none() {
                        backprop_slot(
                            bc,
                            preds,
                            &pc_to_idx,
                            pc,
                            s1 as u8,
                            ScalarType::I64,
                            &mut slot_types,
                            &mut changed,
                        );
                    }
                    if op != bc_op::INT_NEG && cur_regs[s2].is_none() {
                        backprop_slot(
                            bc,
                            preds,
                            &pc_to_idx,
                            pc,
                            s2 as u8,
                            ScalarType::I64,
                            &mut slot_types,
                            &mut changed,
                        );
                    }
                }
                bc_op::FLOAT_ADD
                | bc_op::FLOAT_SUB
                | bc_op::FLOAT_MUL
                | bc_op::FLOAT_DIV
                | bc_op::FLOAT_NEG => {
                    cur_regs[dst] = Some(ScalarType::F64);
                    if cur_regs[s1].is_none() {
                        backprop_slot(
                            bc,
                            preds,
                            &pc_to_idx,
                            pc,
                            s1 as u8,
                            ScalarType::F64,
                            &mut slot_types,
                            &mut changed,
                        );
                    }
                    if op != bc_op::FLOAT_NEG && cur_regs[s2].is_none() {
                        backprop_slot(
                            bc,
                            preds,
                            &pc_to_idx,
                            pc,
                            s2 as u8,
                            ScalarType::F64,
                            &mut slot_types,
                            &mut changed,
                        );
                    }
                }
                bc_op::CMP_EQ
                | bc_op::CMP_NE
                | bc_op::CMP_LT
                | bc_op::CMP_LE
                | bc_op::CMP_GT
                | bc_op::CMP_GE => {
                    cur_regs[dst] = Some(ScalarType::Bool);
                    if let (Some(k), None) = (cur_regs[s1], cur_regs[s2]) {
                        backprop_slot(
                            bc,
                            preds,
                            &pc_to_idx,
                            pc,
                            s2 as u8,
                            k,
                            &mut slot_types,
                            &mut changed,
                        );
                    } else if let (None, Some(k)) = (cur_regs[s1], cur_regs[s2]) {
                        backprop_slot(
                            bc,
                            preds,
                            &pc_to_idx,
                            pc,
                            s1 as u8,
                            k,
                            &mut slot_types,
                            &mut changed,
                        );
                    }
                }
                _ => {}
            }
        }
        if !changed {
            break;
        }
    }

    for &slot in &slot_set {
        slot_types.get(&slot)?;
    }

    // 4. Fixed-point forward dataflow verifying consistent per-PC `reg_in` types.
    let loop_len = body_pcs.len();
    let mut reg_in: Vec<[Option<ScalarType>; GP_REG_COUNT]> = vec![[None; GP_REG_COUNT]; loop_len];
    let mut visited = vec![false; loop_len];
    let mut exit_reg_types: BTreeMap<usize, [Option<ScalarType>; GP_REG_COUNT]> = BTreeMap::new();

    visited[0] = true;
    reg_in[0] = reg_live_in;
    let mut work = VecDeque::new();
    work.push_back(0usize);

    while let Some(idx) = work.pop_front() {
        let pc = body_pcs[idx];
        let word = bc.code[pc];
        let mut state = reg_in[idx];
        let op = decode_op(word);
        let dst = decode_dst(word) as usize;
        let s1 = decode_src1(word) as usize;
        let s2 = decode_src2(word) as usize;

        if matches!(op, bc_op::RETURN | bc_op::RETURN_UNIT) {
            merge_exit_state(&mut exit_reg_types, pc, &state)?;
            continue;
        }

        match op {
            bc_op::NOP | bc_op::SAFEPOINT | bc_op::JMP | bc_op::JMP_FAR | bc_op::JMP_BACK => {}
            bc_op::JMP_IF | bc_op::JMP_IF_NOT => {
                if state[dst] != Some(ScalarType::Bool) {
                    return None;
                }
            }
            bc_op::LOAD => {
                state[dst] = Some(scalar_type_of_const(load_const_val(bc, word)?)?);
            }
            bc_op::LOAD_TRUE | bc_op::LOAD_FALSE => {
                state[dst] = Some(ScalarType::Bool);
            }
            bc_op::LOAD_UNIT => {
                state[dst] = Some(ScalarType::Unit);
            }
            bc_op::NOT => {
                if state[s1] != Some(ScalarType::Bool) {
                    return None;
                }
                state[dst] = Some(ScalarType::Bool);
            }
            bc_op::MOV => {
                state[dst] = Some(state[s1]?);
            }
            bc_op::SWAP => {
                let _ = state[dst]?;
                let _ = state[s1]?;
                state.swap(dst, s1);
            }
            bc_op::LOAD_SLOT => {
                let slot = decode_slot_index(bc, word) as u32;
                state[dst] = Some(*slot_types.get(&slot)?);
            }
            bc_op::STORE_SLOT | bc_op::ASSIGN_SLOT => {
                let slot = decode_slot_index(bc, word) as u32;
                let expected = *slot_types.get(&slot)?;
                if state[dst] != Some(expected) {
                    return None;
                }
            }
            bc_op::INT_ADD | bc_op::INT_SUB | bc_op::INT_MUL | bc_op::INT_DIV | bc_op::INT_REM => {
                if state[s1] != Some(ScalarType::I64) || state[s2] != Some(ScalarType::I64) {
                    return None;
                }
                state[dst] = Some(ScalarType::I64);
            }
            bc_op::INT_NEG => {
                if state[s1] != Some(ScalarType::I64) {
                    return None;
                }
                state[dst] = Some(ScalarType::I64);
            }
            bc_op::FLOAT_ADD | bc_op::FLOAT_SUB | bc_op::FLOAT_MUL | bc_op::FLOAT_DIV => {
                if state[s1] != Some(ScalarType::F64) || state[s2] != Some(ScalarType::F64) {
                    return None;
                }
                state[dst] = Some(ScalarType::F64);
            }
            bc_op::FLOAT_NEG => {
                if state[s1] != Some(ScalarType::F64) {
                    return None;
                }
                state[dst] = Some(ScalarType::F64);
            }
            bc_op::CMP_EQ
            | bc_op::CMP_NE
            | bc_op::CMP_LT
            | bc_op::CMP_LE
            | bc_op::CMP_GT
            | bc_op::CMP_GE => {
                let ta = state[s1]?;
                let tb = state[s2]?;
                if ta != tb {
                    return None;
                }
                if ta == ScalarType::Bool && !matches!(op, bc_op::CMP_EQ | bc_op::CMP_NE) {
                    return None;
                }
                state[dst] = Some(ScalarType::Bool);
            }
            _ => return None,
        }

        let mut next_targets: Vec<usize> = Vec::with_capacity(2);
        if let Some(off) = jump_offset(word) {
            next_targets.push(((pc as isize) + (off as isize)) as usize);
        }
        if can_fall_through(word) {
            next_targets.push(pc + 1);
        }

        for tgt in next_targets {
            if let Some(&tidx) = pc_to_idx.get(&tgt) {
                if !visited[tidx] {
                    visited[tidx] = true;
                    reg_in[tidx] = state;
                    work.push_back(tidx);
                } else {
                    let mut changed = false;
                    for r in 0..GP_REG_COUNT {
                        match (reg_in[tidx][r], state[r]) {
                            (Some(a), Some(b)) if a != b => {
                                // Only fail if `r` is actually used at or after `tgt`; drop dead mismatched defs.
                                reg_in[tidx][r] = None;
                                changed = true;
                            }
                            (Some(_), None) => {
                                reg_in[tidx][r] = None;
                                changed = true;
                            }
                            _ => {}
                        }
                    }
                    if changed {
                        work.push_back(tidx);
                    }
                }
            } else {
                merge_exit_state(&mut exit_reg_types, tgt, &state)?;
            }
        }
    }

    // Make sure all exit PCs have a state recorded.
    for &epc in &exit_pcs {
        exit_reg_types.entry(epc).or_insert([None; GP_REG_COUNT]);
    }

    // 5. Allocate GP & XMM physical registers (slots get priority since they live across iterations!).
    let mut gp_next = 0usize;
    let mut xmm_next = 0usize;
    let mut alloc_phys = |ty: ScalarType, spill_counter: &mut usize| -> (PhysLoc, Option<i32>) {
        match ty {
            ScalarType::I64 | ScalarType::Bool => {
                if gp_next < LOOP_GP_POOL.len() {
                    let reg = LOOP_GP_POOL[gp_next];
                    gp_next += 1;
                    (PhysLoc::Gp(reg), None)
                } else {
                    (PhysLoc::Spill(next_spill_disp(spill_counter)), None)
                }
            }
            ScalarType::F64 => {
                let save = Some(next_spill_disp(spill_counter));
                if xmm_next < LOOP_XMM_POOL.len() {
                    let reg = LOOP_XMM_POOL[xmm_next];
                    xmm_next += 1;
                    (PhysLoc::Xmm(reg), save)
                } else {
                    (PhysLoc::Spill(next_spill_disp(spill_counter)), save)
                }
            }
            ScalarType::Unit => (PhysLoc::ConstUnit, None),
        }
    };

    let mut slots = Vec::with_capacity(slot_set.len());
    let mut slot_map = BTreeMap::new();
    for slot_idx in slot_set {
        let ty = slot_types[&slot_idx];
        let (loc, f64_save_disp) = alloc_phys(ty, spill_counter);
        let idx = slots.len();
        slot_map.insert(slot_idx, idx);
        slots.push(SlotVar {
            slot_idx,
            ty,
            live_in: live_in_slots.contains(&slot_idx),
            modified: slot_modified_set.contains(&slot_idx),
            loc,
            f64_save_disp,
        });
    }

    let mut needed_reg_types: BTreeSet<(u8, ScalarType)> = BTreeSet::new();
    for (r, &opt) in reg_live_in.iter().enumerate() {
        if let Some(ty) = opt {
            needed_reg_types.insert((r as u8, ty));
        }
    }
    for state in &reg_in {
        for (r, &opt) in state.iter().enumerate() {
            if let Some(ty) = opt {
                needed_reg_types.insert((r as u8, ty));
            }
        }
    }
    for state in exit_reg_types.values() {
        for (r, &opt) in state.iter().enumerate() {
            if let Some(ty) = opt {
                needed_reg_types.insert((r as u8, ty));
            }
        }
    }
    // Also ensure destination regs written inside the loop have physical storage.
    for &pc in &body_pcs {
        let word = bc.code[pc];
        let op = decode_op(word);
        let dst = decode_dst(word);
        match op {
            bc_op::INT_ADD
            | bc_op::INT_SUB
            | bc_op::INT_MUL
            | bc_op::INT_DIV
            | bc_op::INT_REM
            | bc_op::INT_NEG => {
                needed_reg_types.insert((dst, ScalarType::I64));
            }
            bc_op::FLOAT_ADD
            | bc_op::FLOAT_SUB
            | bc_op::FLOAT_MUL
            | bc_op::FLOAT_DIV
            | bc_op::FLOAT_NEG => {
                needed_reg_types.insert((dst, ScalarType::F64));
            }
            bc_op::LOAD_TRUE
            | bc_op::LOAD_FALSE
            | bc_op::NOT
            | bc_op::CMP_EQ
            | bc_op::CMP_NE
            | bc_op::CMP_LT
            | bc_op::CMP_LE
            | bc_op::CMP_GT
            | bc_op::CMP_GE => {
                needed_reg_types.insert((dst, ScalarType::Bool));
            }
            bc_op::LOAD_UNIT => {
                needed_reg_types.insert((dst, ScalarType::Unit));
            }
            bc_op::LOAD => {
                if let Some(ty) = load_const_val(bc, word).and_then(scalar_type_of_const) {
                    needed_reg_types.insert((dst, ty));
                }
            }
            bc_op::LOAD_SLOT => {
                let slot = decode_slot_index(bc, word) as u32;
                needed_reg_types.insert((dst, slot_types[&slot]));
            }
            _ => {}
        }
    }

    let mut reg_locs = BTreeMap::new();
    for (r, ty) in needed_reg_types {
        let (loc, f64_save_disp) = alloc_phys(ty, spill_counter);
        reg_locs.insert((r, ty), RegTypedLoc { loc, f64_save_disp });
    }

    let slot_dirty_disp = next_spill_disp(spill_counter);
    let reg_dirty_disp = next_spill_disp(spill_counter);

    Some(LoopPlan {
        header_pc,
        body_pcs,
        pc_to_idx,
        slots,
        slot_map,
        reg_locs,
        reg_in,
        exit_reg_types,
        reg_live_in,
        reg_modified,
        slot_dirty_disp,
        reg_dirty_disp,
    })
}

fn merge_exit_state(
    map: &mut BTreeMap<usize, [Option<ScalarType>; GP_REG_COUNT]>,
    exit_pc: usize,
    state: &[Option<ScalarType>; GP_REG_COUNT],
) -> Option<()> {
    match map.get_mut(&exit_pc) {
        None => {
            map.insert(exit_pc, *state);
        }
        Some(existing) => {
            for r in 0..GP_REG_COUNT {
                if existing[r] != state[r] {
                    existing[r] = None;
                }
            }
        }
    }
    Some(())
}

#[allow(clippy::too_many_arguments)]
fn backprop_slot(
    bc: &ComptimeBc,
    preds: &[Vec<usize>],
    pc_to_idx: &BTreeMap<usize, usize>,
    pc: usize,
    reg: u8,
    ty: ScalarType,
    slot_types: &mut BTreeMap<u32, ScalarType>,
    changed: &mut bool,
) {
    for &p in &preds[pc] {
        if !pc_to_idx.contains_key(&p) {
            continue;
        }
        let w = bc.code[p];
        if decode_op(w) == bc_op::LOAD_SLOT && decode_dst(w) == reg {
            let slot = decode_slot_index(bc, w) as u32;
            if slot_types.get(&slot) != Some(&ty) {
                slot_types.insert(slot, ty);
                *changed = true;
            }
        }
    }
}

fn compute_loop_upward_exposed(
    bc: &ComptimeBc,
    header_pc: usize,
    body_pcs: &[usize],
    pc_to_idx: &BTreeMap<usize, usize>,
) -> (BTreeSet<u32>, u32) {
    let mut live_slots = BTreeSet::new();
    let mut live_regs = 0u32;

    let mut seen = vec![false; body_pcs.len()];
    let mut killed_slots_in: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); body_pcs.len()];
    let mut killed_regs_in: Vec<u32> = vec![u32::MAX; body_pcs.len()];
    let mut q = VecDeque::new();
    let start_idx = pc_to_idx[&header_pc];
    seen[start_idx] = true;
    killed_regs_in[start_idx] = 0;
    q.push_back(start_idx);

    while let Some(idx) = q.pop_front() {
        let pc = body_pcs[idx];
        let word = bc.code[pc];
        let mut ks = killed_slots_in[idx].clone();
        let mut kr = killed_regs_in[idx];

        let (use_s, def_s, use_r, def_r) = inst_use_def(bc, word);
        if let Some(s) = use_s
            && !ks.contains(&s)
        {
            live_slots.insert(s);
        }
        live_regs |= use_r & !kr;
        if let Some(s) = def_s {
            ks.insert(s);
        }
        kr |= def_r;

        let mut propagate = |tgt: usize| {
            if let Some(&tidx) = pc_to_idx.get(&tgt) {
                if !seen[tidx] {
                    seen[tidx] = true;
                    killed_slots_in[tidx] = ks.clone();
                    killed_regs_in[tidx] = kr;
                    q.push_back(tidx);
                } else {
                    let old_len = killed_slots_in[tidx].len();
                    killed_slots_in[tidx].retain(|s| ks.contains(s));
                    let merged_r = killed_regs_in[tidx] & kr;
                    if killed_slots_in[tidx].len() != old_len || merged_r != killed_regs_in[tidx] {
                        killed_regs_in[tidx] = merged_r;
                        q.push_back(tidx);
                    }
                }
            }
        };

        if let Some(off) = jump_offset(word) {
            let tgt = ((pc as isize) + (off as isize)) as usize;
            propagate(tgt);
        }
        if can_fall_through(word) {
            propagate(pc + 1);
        }
    }
    (live_slots, live_regs)
}

fn inst_use_def(bc: &ComptimeBc, word: u32) -> (Option<u32>, Option<u32>, u32, u32) {
    let rbit = |r: u8| -> u32 { 1u32 << (r & 31) };
    let op = decode_op(word);
    let dst = decode_dst(word);
    let s1 = decode_src1(word);
    let s2 = decode_src2(word);
    match op {
        bc_op::NOP
        | bc_op::SAFEPOINT
        | bc_op::JMP
        | bc_op::JMP_FAR
        | bc_op::JMP_BACK
        | bc_op::RETURN_UNIT => (None, None, 0, 0),
        bc_op::LOAD_SLOT => (Some(decode_slot_index(bc, word) as u32), None, 0, rbit(dst)),
        bc_op::STORE_SLOT | bc_op::ASSIGN_SLOT => {
            (None, Some(decode_slot_index(bc, word) as u32), rbit(dst), 0)
        }
        bc_op::LOAD | bc_op::LOAD_TRUE | bc_op::LOAD_FALSE | bc_op::LOAD_UNIT => {
            (None, None, 0, rbit(dst))
        }
        bc_op::MOV | bc_op::INT_NEG | bc_op::FLOAT_NEG | bc_op::NOT => {
            (None, None, rbit(s1), rbit(dst))
        }
        bc_op::SWAP => {
            let m = rbit(dst) | rbit(s1);
            (None, None, m, m)
        }
        bc_op::INT_ADD
        | bc_op::INT_SUB
        | bc_op::INT_MUL
        | bc_op::INT_DIV
        | bc_op::INT_REM
        | bc_op::FLOAT_ADD
        | bc_op::FLOAT_SUB
        | bc_op::FLOAT_MUL
        | bc_op::FLOAT_DIV
        | bc_op::CMP_EQ
        | bc_op::CMP_NE
        | bc_op::CMP_LT
        | bc_op::CMP_LE
        | bc_op::CMP_GT
        | bc_op::CMP_GE => (None, None, rbit(s1) | rbit(s2), rbit(dst)),
        bc_op::JMP_IF | bc_op::JMP_IF_NOT | bc_op::RETURN => (None, None, rbit(dst), 0),
        _ => (None, None, u32::MAX, 0),
    }
}

// ============================================================================
// Specialized Unboxed Native Loop Emission
// ============================================================================

struct ExitStub {
    lbl: Label,
    target_pc: usize,
    reg_state: [Option<ScalarType>; GP_REG_COUNT],
}

struct DeoptStub {
    lbl: Label,
    deopt_pc: usize,
    reg_state: [Option<ScalarType>; GP_REG_COUNT],
    is_budget: bool,
}

#[allow(clippy::too_many_lines)]
fn emit_specialized_loop(
    asm: &mut Assembler,
    bc: &ComptimeBc,
    plan: &LoopPlan,
    baseline_labels: &[Label],
    finished_lbl: Label,
    epilogue_lbl: Label,
) -> Result<(), JitError> {
    let fallback_lbl = baseline_labels[plan.header_pc];

    // 1. Guard `allow_osr_loops != 0` and `*deopt_ptr < MAX_DEOPTS`.
    asm.movzx_rm8(GpReg::Rax, GpReg::R12, JitRuntimeCtx::OFF_ALLOW_OSR_LOOPS);
    asm.test_rr(GpReg::Rax, GpReg::Rax);
    asm.jcc(Cond::E, fallback_lbl);

    asm.mov_rm64(GpReg::Rax, GpReg::R12, JitRuntimeCtx::OFF_DEOPT_PTR);
    asm.mov_rm32(GpReg::Rax, GpReg::Rax, 0);
    asm.cmp_ri32(GpReg::Rax, MAX_DEOPTS as i32);
    asm.jcc(Cond::Ae, fallback_lbl);

    // 2. Guard all body-local modified slots are currently direct values (NOT `UNINIT`/`SlotRef`).
    //    (Non-live-in body locals could still be promoted `SlotCell`s if aliased earlier!)
    for sv in &plan.slots {
        if (sv.slot_idx as usize) < (bc.body_local_count as usize) && sv.modified && !sv.live_in {
            let disp = ((sv.slot_idx as usize) * 8) as i32;
            asm.mov_rm64(GpReg::Rax, GpReg::R14, disp);
            asm.cmp_ri32(GpReg::Rax, layout::TAG_UNINIT as i32);
            asm.jcc(Cond::E, fallback_lbl);
            asm.and_ri32(GpReg::Rax, layout::IMM_LOW7_MASK as i32);
            asm.cmp_ri32(GpReg::Rax, layout::IMM_SLOT_REF_TAG as i32);
            asm.jcc(Cond::E, fallback_lbl);
        }
    }

    // 3. Guard & unbox all `live_in` slots and registers into dedicated GP/XMM regs!
    for sv in &plan.slots {
        if sv.live_in {
            let disp = ((sv.slot_idx as usize) * 8) as i32;
            asm.mov_rm64(GpReg::Rax, GpReg::R14, disp);
            emit_guard_and_unbox_value(asm, sv.ty, sv.loc, fallback_lbl);
        }
    }
    for (r, &opt) in plan.reg_live_in.iter().enumerate() {
        if let Some(ty) = opt {
            asm.mov_rm64(GpReg::Rax, GpReg::R13, (r * 8) as i32);
            let loc = plan.reg_locs[&(r as u8, ty)].loc;
            emit_guard_and_unbox_value(asm, ty, loc, fallback_lbl);
        }
    }

    // Initialize dirty masks (`1` for every `live_in` var).
    let mut init_slot_dirty = 0u64;
    for (idx, sv) in plan.slots.iter().enumerate() {
        if sv.live_in {
            init_slot_dirty |= 1u64 << idx;
        }
    }
    asm.mov_ri64(GpReg::Rax, init_slot_dirty);
    asm.mov_mr64(GpReg::Rbp, plan.slot_dirty_disp, GpReg::Rax);

    let mut init_reg_dirty = 0u64;
    for (r, slot) in plan.reg_live_in.iter().enumerate() {
        if slot.is_some() {
            init_reg_dirty |= 1u64 << r;
        }
    }
    asm.mov_ri64(GpReg::Rax, init_reg_dirty);
    asm.mov_mr64(GpReg::Rbp, plan.reg_dirty_disp, GpReg::Rax);

    // 4. Emit the unboxed loop body!
    let fast_pc_labels: Vec<Label> = (0..plan.body_pcs.len()).map(|_| asm.new_label()).collect();
    let mut exit_stubs: BTreeMap<usize, ExitStub> = BTreeMap::new();
    let mut deopt_stubs: Vec<DeoptStub> = Vec::new();

    for (&exit_pc, &reg_state) in &plan.exit_reg_types {
        exit_stubs.insert(
            exit_pc,
            ExitStub {
                lbl: asm.new_label(),
                target_pc: exit_pc,
                reg_state,
            },
        );
    }

    for (rel, &pc) in plan.body_pcs.iter().enumerate() {
        let next_emitted = plan.body_pcs.get(rel + 1).copied();
        asm.bind(fast_pc_labels[rel]);
        let word = bc.code[pc];
        let op = decode_op(word);
        let dst = decode_dst(word);
        let s1 = decode_src1(word);
        let s2 = decode_src2(word);
        let cur_regs = &plan.reg_in[rel];

        if matches!(op, bc_op::RETURN | bc_op::RETURN_UNIT) {
            asm.jmp(exit_stubs[&pc].lbl);
            continue;
        }

        match op {
            bc_op::NOP => {}

            bc_op::SAFEPOINT => {
                let budget_lbl = asm.new_label();
                asm.sub_m64_i32(GpReg::R12, JitRuntimeCtx::OFF_STEPS_REMAINING, 1);
                asm.jcc(Cond::L, budget_lbl);
                deopt_stubs.push(DeoptStub {
                    lbl: budget_lbl,
                    deopt_pc: pc,
                    reg_state: *cur_regs,
                    is_budget: true,
                });
            }

            bc_op::LOAD => {
                let cv = load_const_val(bc, word)
                    .ok_or(JitError::UnsupportedBytecode("missing LOAD constant"))?;
                if let Some(v) = cv.as_i64_small() {
                    asm.mov_ri64(GpReg::Rax, v as u64);
                    store_reg_val(asm, plan, dst, ScalarType::I64, GpReg::Rax, XmmReg::Xmm6);
                } else if let Some(bits) = cv.as_f64_bits_inline() {
                    asm.mov_ri64(GpReg::Rax, bits);
                    asm.movq_xr(XmmReg::Xmm6, GpReg::Rax);
                    store_reg_val(asm, plan, dst, ScalarType::F64, GpReg::Rax, XmmReg::Xmm6);
                } else if let Some(b) = cv.as_bool() {
                    asm.mov_ri64(GpReg::Rax, u64::from(b));
                    store_reg_val(asm, plan, dst, ScalarType::Bool, GpReg::Rax, XmmReg::Xmm6);
                }
            }

            bc_op::LOAD_TRUE => {
                asm.mov_ri64(GpReg::Rax, 1);
                store_reg_val(asm, plan, dst, ScalarType::Bool, GpReg::Rax, XmmReg::Xmm6);
            }

            bc_op::LOAD_FALSE => {
                asm.mov_ri64(GpReg::Rax, 0);
                store_reg_val(asm, plan, dst, ScalarType::Bool, GpReg::Rax, XmmReg::Xmm6);
            }

            bc_op::LOAD_UNIT => {
                mark_reg_dirty(asm, plan, dst);
            }

            bc_op::LOAD_SLOT => {
                let slot = decode_slot_index(bc, word) as u32;
                let sv = &plan.slots[plan.slot_map[&slot]];
                let reg_loc = plan.reg_locs[&(dst, sv.ty)].loc;
                emit_move_loc(asm, reg_loc, sv.loc, sv.ty);
                mark_reg_dirty(asm, plan, dst);
            }

            bc_op::STORE_SLOT | bc_op::ASSIGN_SLOT => {
                let slot = decode_slot_index(bc, word) as u32;
                let sidx = plan.slot_map[&slot];
                let sv = &plan.slots[sidx];
                let reg_loc = plan.reg_locs[&(dst, sv.ty)].loc;
                emit_move_loc(asm, sv.loc, reg_loc, sv.ty);
                if !sv.live_in {
                    mark_slot_dirty(asm, plan, sidx);
                }
            }

            bc_op::MOV => {
                let ty = cur_regs
                    .get(s1 as usize)
                    .copied()
                    .flatten()
                    .ok_or(JitError::UnsupportedBytecode("missing MOV source reg type"))?;
                let sloc = plan
                    .reg_locs
                    .get(&(s1, ty))
                    .ok_or(JitError::UnsupportedBytecode("missing MOV source reg loc"))?
                    .loc;
                let dloc = plan
                    .reg_locs
                    .get(&(dst, ty))
                    .ok_or(JitError::UnsupportedBytecode("missing MOV dst reg loc"))?
                    .loc;
                emit_move_loc(asm, dloc, sloc, ty);
                mark_reg_dirty(asm, plan, dst);
            }

            bc_op::SWAP => {
                if dst != s1 {
                    let ta = cur_regs
                        .get(dst as usize)
                        .copied()
                        .flatten()
                        .ok_or(JitError::UnsupportedBytecode("missing SWAP dst reg type"))?;
                    let tb = cur_regs
                        .get(s1 as usize)
                        .copied()
                        .flatten()
                        .ok_or(JitError::UnsupportedBytecode("missing SWAP src reg type"))?;
                    load_reg_any(asm, plan, dst, ta, GpReg::Rax, XmmReg::Xmm6);
                    load_reg_any(asm, plan, s1, tb, GpReg::Rcx, XmmReg::Xmm7);
                    store_reg_val(asm, plan, dst, tb, GpReg::Rcx, XmmReg::Xmm7);
                    store_reg_val(asm, plan, s1, ta, GpReg::Rax, XmmReg::Xmm6);
                }
            }

            bc_op::INT_ADD | bc_op::INT_SUB | bc_op::INT_MUL | bc_op::INT_DIV | bc_op::INT_REM => {
                let deopt_lbl = asm.new_label();
                load_reg_gp(asm, plan, s1, ScalarType::I64, GpReg::Rax);
                load_reg_gp(asm, plan, s2, ScalarType::I64, GpReg::Rcx);
                match op {
                    bc_op::INT_ADD => {
                        asm.add_rr(GpReg::Rax, GpReg::Rcx);
                        asm.jcc(Cond::O, deopt_lbl);
                    }
                    bc_op::INT_SUB => {
                        asm.sub_rr(GpReg::Rax, GpReg::Rcx);
                        asm.jcc(Cond::O, deopt_lbl);
                    }
                    bc_op::INT_MUL => {
                        asm.imul_rr(GpReg::Rax, GpReg::Rcx);
                        asm.jcc(Cond::O, deopt_lbl);
                    }
                    bc_op::INT_DIV => {
                        asm.test_rr(GpReg::Rcx, GpReg::Rcx);
                        asm.jcc(Cond::E, deopt_lbl);
                        asm.cqo();
                        asm.idiv_r(GpReg::Rcx);
                    }
                    bc_op::INT_REM => {
                        asm.test_rr(GpReg::Rcx, GpReg::Rcx);
                        asm.jcc(Cond::E, deopt_lbl);
                        let not_neg1 = asm.new_label();
                        let rem_done = asm.new_label();
                        asm.cmp_ri32(GpReg::Rcx, -1);
                        asm.jcc(Cond::Ne, not_neg1);
                        asm.mov_ri64(GpReg::Rax, 0);
                        asm.jmp(rem_done);
                        asm.bind(not_neg1);
                        asm.cqo();
                        asm.idiv_r(GpReg::Rcx);
                        asm.mov_rr(GpReg::Rax, GpReg::Rdx);
                        asm.bind(rem_done);
                    }
                    _ => unreachable!(),
                }
                // Check 57-bit signed range `[-2^56, 2^56 - 1]`: `((rax >> 56) + 1) <= 1` unsigned!
                asm.mov_rr(GpReg::Rdx, GpReg::Rax);
                asm.sar_ri8(GpReg::Rdx, 56);
                asm.add_ri32(GpReg::Rdx, 1);
                asm.cmp_ri32(GpReg::Rdx, 1);
                asm.jcc(Cond::A, deopt_lbl);

                store_reg_val(asm, plan, dst, ScalarType::I64, GpReg::Rax, XmmReg::Xmm6);
                deopt_stubs.push(DeoptStub {
                    lbl: deopt_lbl,
                    deopt_pc: pc,
                    reg_state: *cur_regs,
                    is_budget: false,
                });
            }

            bc_op::INT_NEG => {
                let deopt_lbl = asm.new_label();
                load_reg_gp(asm, plan, s1, ScalarType::I64, GpReg::Rax);
                asm.neg_r(GpReg::Rax);
                asm.jcc(Cond::O, deopt_lbl);
                asm.mov_rr(GpReg::Rdx, GpReg::Rax);
                asm.sar_ri8(GpReg::Rdx, 56);
                asm.add_ri32(GpReg::Rdx, 1);
                asm.cmp_ri32(GpReg::Rdx, 1);
                asm.jcc(Cond::A, deopt_lbl);
                store_reg_val(asm, plan, dst, ScalarType::I64, GpReg::Rax, XmmReg::Xmm6);
                deopt_stubs.push(DeoptStub {
                    lbl: deopt_lbl,
                    deopt_pc: pc,
                    reg_state: *cur_regs,
                    is_budget: false,
                });
            }

            bc_op::FLOAT_ADD | bc_op::FLOAT_SUB | bc_op::FLOAT_MUL | bc_op::FLOAT_DIV => {
                load_reg_xmm(asm, plan, s1, XmmReg::Xmm6);
                load_reg_xmm(asm, plan, s2, XmmReg::Xmm7);
                match op {
                    bc_op::FLOAT_ADD => asm.addsd(XmmReg::Xmm6, XmmReg::Xmm7),
                    bc_op::FLOAT_SUB => asm.subsd(XmmReg::Xmm6, XmmReg::Xmm7),
                    bc_op::FLOAT_MUL => asm.mulsd(XmmReg::Xmm6, XmmReg::Xmm7),
                    bc_op::FLOAT_DIV => asm.divsd(XmmReg::Xmm6, XmmReg::Xmm7),
                    _ => unreachable!(),
                }
                store_reg_val(asm, plan, dst, ScalarType::F64, GpReg::Rax, XmmReg::Xmm6);
            }

            bc_op::FLOAT_NEG => {
                load_reg_xmm(asm, plan, s1, XmmReg::Xmm6);
                asm.movq_rx(GpReg::Rax, XmmReg::Xmm6);
                asm.mov_ri64(GpReg::Rcx, 1u64 << 63);
                asm.xor_rr(GpReg::Rax, GpReg::Rcx);
                asm.movq_xr(XmmReg::Xmm6, GpReg::Rax);
                store_reg_val(asm, plan, dst, ScalarType::F64, GpReg::Rax, XmmReg::Xmm6);
            }

            bc_op::NOT => {
                load_reg_gp(asm, plan, s1, ScalarType::Bool, GpReg::Rax);
                asm.xor_ri32(GpReg::Rax, 1);
                store_reg_val(asm, plan, dst, ScalarType::Bool, GpReg::Rax, XmmReg::Xmm6);
            }

            bc_op::CMP_EQ
            | bc_op::CMP_NE
            | bc_op::CMP_LT
            | bc_op::CMP_LE
            | bc_op::CMP_GT
            | bc_op::CMP_GE => {
                let ty = cur_regs
                    .get(s1 as usize)
                    .copied()
                    .flatten()
                    .ok_or(JitError::UnsupportedBytecode("missing CMP source reg type"))?;
                match ty {
                    ScalarType::I64 | ScalarType::Bool | ScalarType::Unit => {
                        if ty == ScalarType::Unit {
                            let is_eq = op == bc_op::CMP_EQ;
                            asm.mov_ri64(GpReg::Rax, u64::from(is_eq));
                            store_reg_val(
                                asm,
                                plan,
                                dst,
                                ScalarType::Bool,
                                GpReg::Rax,
                                XmmReg::Xmm6,
                            );
                        } else {
                            let cond = match op {
                                bc_op::CMP_EQ => Cond::E,
                                bc_op::CMP_NE => Cond::Ne,
                                bc_op::CMP_LT => Cond::L,
                                bc_op::CMP_LE => Cond::Le,
                                bc_op::CMP_GT => Cond::G,
                                bc_op::CMP_GE => Cond::Ge,
                                _ => unreachable!(),
                            };
                            load_reg_gp(asm, plan, s1, ty, GpReg::Rax);
                            load_reg_gp(asm, plan, s2, ty, GpReg::Rcx);
                            asm.cmp_rr(GpReg::Rax, GpReg::Rcx);
                            asm.mov_ri64(GpReg::Rax, 0);
                            asm.mov_ri64(GpReg::Rcx, 1);
                            asm.cmovcc(cond, GpReg::Rax, GpReg::Rcx);
                            store_reg_val(
                                asm,
                                plan,
                                dst,
                                ScalarType::Bool,
                                GpReg::Rax,
                                XmmReg::Xmm6,
                            );
                        }
                    }
                    ScalarType::F64 => {
                        let deopt_lbl = asm.new_label();
                        let cond = match op {
                            bc_op::CMP_EQ => Cond::E,
                            bc_op::CMP_NE => Cond::Ne,
                            bc_op::CMP_LT => Cond::B,
                            bc_op::CMP_LE => Cond::Be,
                            bc_op::CMP_GT => Cond::A,
                            bc_op::CMP_GE => Cond::Ae,
                            _ => unreachable!(),
                        };
                        load_reg_xmm(asm, plan, s1, XmmReg::Xmm6);
                        load_reg_xmm(asm, plan, s2, XmmReg::Xmm7);
                        asm.ucomisd(XmmReg::Xmm6, XmmReg::Xmm7);
                        asm.jcc(Cond::P, deopt_lbl);
                        asm.mov_ri64(GpReg::Rax, 0);
                        asm.mov_ri64(GpReg::Rcx, 1);
                        asm.cmovcc(cond, GpReg::Rax, GpReg::Rcx);
                        store_reg_val(asm, plan, dst, ScalarType::Bool, GpReg::Rax, XmmReg::Xmm6);
                        deopt_stubs.push(DeoptStub {
                            lbl: deopt_lbl,
                            deopt_pc: pc,
                            reg_state: *cur_regs,
                            is_budget: false,
                        });
                    }
                }
            }

            bc_op::JMP | bc_op::JMP_FAR => {
                let off =
                    jump_offset(word).ok_or(JitError::UnsupportedBytecode("invalid JMP offset"))?;
                let tgt = ((pc as isize) + (off as isize)) as usize;
                if let Some(&tidx) = plan.pc_to_idx.get(&tgt) {
                    asm.jmp(fast_pc_labels[tidx]);
                } else {
                    let stub = exit_stubs
                        .get(&tgt)
                        .ok_or(JitError::UnsupportedBytecode("missing JMP exit stub"))?;
                    asm.jmp(stub.lbl);
                }
            }

            bc_op::JMP_BACK => {
                let off = decode_offset17(word);
                let tgt = ((pc as isize) + (off as isize)) as usize;
                let budget_lbl = asm.new_label();
                asm.sub_m64_i32(GpReg::R12, JitRuntimeCtx::OFF_STEPS_REMAINING, 1);
                asm.jcc(Cond::L, budget_lbl);
                asm.mov_rm64(GpReg::Rax, GpReg::R12, JitRuntimeCtx::OFF_HOTNESS_PTR);
                asm.add_m64_i32(GpReg::Rax, 0, 1);
                if let Some(&tidx) = plan.pc_to_idx.get(&tgt) {
                    deopt_stubs.push(DeoptStub {
                        lbl: budget_lbl,
                        deopt_pc: tgt,
                        reg_state: plan.reg_in[tidx],
                        is_budget: true,
                    });
                    asm.jmp(fast_pc_labels[tidx]);
                } else {
                    deopt_stubs.push(DeoptStub {
                        lbl: budget_lbl,
                        deopt_pc: tgt,
                        reg_state: *cur_regs,
                        is_budget: true,
                    });
                    asm.jmp(exit_stubs[&tgt].lbl);
                }
            }

            bc_op::JMP_IF | bc_op::JMP_IF_NOT => {
                let off = decode_offset17(word);
                let tgt = ((pc as isize) + (off as isize)) as usize;
                load_reg_gp(asm, plan, dst, ScalarType::Bool, GpReg::Rax);
                asm.test_rr(GpReg::Rax, GpReg::Rax);
                let cond = if op == bc_op::JMP_IF {
                    Cond::Ne
                } else {
                    Cond::E
                };
                let target_lbl = if let Some(&tidx) = plan.pc_to_idx.get(&tgt) {
                    fast_pc_labels[tidx]
                } else {
                    exit_stubs[&tgt].lbl
                };
                asm.jcc(cond, target_lbl);
            }

            _ => unreachable!("validated by analyze_loop_candidate"),
        }

        // Handle fallthrough to non-adjacent or external PC.
        if can_fall_through(word) {
            let fall_pc = pc + 1;
            if next_emitted != Some(fall_pc) {
                if let Some(&tidx) = plan.pc_to_idx.get(&fall_pc) {
                    asm.jmp(fast_pc_labels[tidx]);
                } else {
                    asm.jmp(exit_stubs[&fall_pc].lbl);
                }
            }
        }
    }

    // 5. Emit normal Loop Exit Stubs (re-box all dirty modified slots & registers -> jump to baseline).
    for stub in exit_stubs.values() {
        asm.bind(stub.lbl);
        emit_box_all_state(
            asm,
            plan,
            &stub.reg_state,
            stub.target_pc as u32,
            epilogue_lbl,
        )?;
        if stub.target_pc >= bc.code.len() {
            asm.jmp(finished_lbl);
        } else {
            asm.jmp(baseline_labels[stub.target_pc]);
        }
    }

    // 6. Emit Deopt & BudgetExhausted Stubs!
    for stub in &deopt_stubs {
        asm.bind(stub.lbl);
        emit_box_all_state(
            asm,
            plan,
            &stub.reg_state,
            stub.deopt_pc as u32,
            epilogue_lbl,
        )?;
        if stub.is_budget {
            emit_exit(
                asm,
                JitExitKind::BudgetExhausted,
                stub.deopt_pc as u32,
                None,
                epilogue_lbl,
            );
        } else {
            asm.mov_rm64(GpReg::Rax, GpReg::R12, JitRuntimeCtx::OFF_DEOPT_PTR);
            asm.mov_rm32(GpReg::Rcx, GpReg::Rax, 0);
            asm.add_ri32(GpReg::Rcx, 1);
            asm.mov_mr32(GpReg::Rax, 0, GpReg::Rcx);
            emit_exit(
                asm,
                JitExitKind::InterpretAt,
                stub.deopt_pc as u32,
                None,
                epilogue_lbl,
            );
        }
    }
    Ok(())
}

fn emit_guard_and_unbox_value(
    asm: &mut Assembler,
    ty: ScalarType,
    dst_loc: PhysLoc,
    fail_lbl: Label,
) {
    match ty {
        ScalarType::I64 => {
            asm.mov_rr(GpReg::Rcx, GpReg::Rax);
            asm.and_ri32(GpReg::Rcx, layout::IMM_LOW7_MASK as i32);
            asm.cmp_ri32(GpReg::Rcx, layout::IMM_I64_SMALL_TAG as i32);
            asm.jcc(Cond::Ne, fail_lbl);
            asm.sar_ri8(GpReg::Rax, 7);
            match dst_loc {
                PhysLoc::Gp(g) => asm.mov_rr(g, GpReg::Rax),
                PhysLoc::Spill(disp) => asm.mov_mr64(GpReg::Rbp, disp, GpReg::Rax),
                PhysLoc::Xmm(_) | PhysLoc::ConstUnit => unreachable!(),
            }
        }
        ScalarType::Bool => {
            asm.mov_rr(GpReg::Rcx, GpReg::Rax);
            asm.and_ri32(GpReg::Rcx, layout::IMM_BOOL_MASK_NO_BIT7);
            asm.cmp_ri32(GpReg::Rcx, layout::TAG_FALSE as i32);
            asm.jcc(Cond::Ne, fail_lbl);
            asm.shr_ri8(GpReg::Rax, 7);
            asm.and_ri32(GpReg::Rax, 1);
            match dst_loc {
                PhysLoc::Gp(g) => asm.mov_rr(g, GpReg::Rax),
                PhysLoc::Spill(disp) => asm.mov_mr64(GpReg::Rbp, disp, GpReg::Rax),
                PhysLoc::Xmm(_) | PhysLoc::ConstUnit => unreachable!(),
            }
        }
        ScalarType::F64 => {
            let rot_lbl = asm.new_label();
            let done_lbl = asm.new_label();
            asm.test_ri32(GpReg::Rax, layout::ROT_F64_TAG_MASK as i32);
            asm.jcc(Cond::Ne, rot_lbl);

            asm.mov_rr(GpReg::Rcx, GpReg::Rax);
            asm.and_ri32(GpReg::Rcx, layout::IMM_LOW7_MASK as i32);
            asm.cmp_ri32(GpReg::Rcx, layout::IMM_F64_TAG as i32);
            asm.jcc(Cond::Ne, fail_lbl);
            asm.and_ri32(GpReg::Rax, !(layout::IMM_LOW7_MASK as i32));
            match dst_loc {
                PhysLoc::Xmm(x) => asm.movq_xr(x, GpReg::Rax),
                PhysLoc::Spill(disp) => asm.mov_mr64(GpReg::Rbp, disp, GpReg::Rax),
                PhysLoc::Gp(_) | PhysLoc::ConstUnit => unreachable!(),
            }
            asm.jmp(done_lbl);

            asm.bind(rot_lbl);
            asm.ror_ri8(GpReg::Rax, 4);
            match dst_loc {
                PhysLoc::Xmm(x) => asm.movq_xr(x, GpReg::Rax),
                PhysLoc::Spill(disp) => asm.mov_mr64(GpReg::Rbp, disp, GpReg::Rax),
                PhysLoc::Gp(_) | PhysLoc::ConstUnit => unreachable!(),
            }
            asm.bind(done_lbl);
        }
        ScalarType::Unit => {
            asm.cmp_ri32(GpReg::Rax, layout::TAG_UNIT as i32);
            asm.jcc(Cond::Ne, fail_lbl);
        }
    }
}

fn emit_test_dirty_bit(asm: &mut Assembler, mask_reg: GpReg, bit_idx: usize, zero_lbl: Label) {
    if bit_idx < 31 {
        asm.test_ri32(mask_reg, 1i32 << bit_idx);
    } else {
        asm.mov_rr(GpReg::Rax, mask_reg);
        asm.shr_ri8(GpReg::Rax, bit_idx as u8);
        asm.test_ri32(GpReg::Rax, 1);
    }
    asm.jcc(Cond::E, zero_lbl);
}

fn emit_box_all_state(
    asm: &mut Assembler,
    plan: &LoopPlan,
    reg_state: &[Option<ScalarType>; GP_REG_COUNT],
    exit_pc: u32,
    epilogue_lbl: Label,
) -> Result<(), JitError> {
    // Phase A (no C calls yet -> all LOOP_GP_POOL & LOOP_XMM_POOL regs intact):
    // 1. Box dirty modified `I64`, `Bool`, & `Unit` slots to `[r14 + slot*8]`.
    if plan.slots.iter().any(|s| {
        s.modified && matches!(s.ty, ScalarType::I64 | ScalarType::Bool | ScalarType::Unit)
    }) {
        asm.mov_rm64(GpReg::Rdx, GpReg::Rbp, plan.slot_dirty_disp);
        for (idx, sv) in plan.slots.iter().enumerate() {
            if !sv.modified
                || !matches!(sv.ty, ScalarType::I64 | ScalarType::Bool | ScalarType::Unit)
            {
                continue;
            }
            let skip = asm.new_label();
            emit_test_dirty_bit(asm, GpReg::Rdx, idx, skip);
            if sv.ty == ScalarType::Unit {
                asm.mov_ri64(GpReg::Rax, layout::TAG_UNIT);
            } else {
                match sv.loc {
                    PhysLoc::Gp(g) => asm.mov_rr(GpReg::Rax, g),
                    PhysLoc::Spill(disp) => asm.mov_rm64(GpReg::Rax, GpReg::Rbp, disp),
                    PhysLoc::Xmm(_) | PhysLoc::ConstUnit => unreachable!(),
                }
                asm.shl_ri8(GpReg::Rax, 7);
                let tag = if sv.ty == ScalarType::I64 {
                    layout::IMM_I64_SMALL_TAG as i32
                } else {
                    layout::TAG_FALSE as i32
                };
                asm.or_ri32(GpReg::Rax, tag);
            }
            asm.mov_mr64(GpReg::R14, ((sv.slot_idx as usize) * 8) as i32, GpReg::Rax);
            asm.bind(skip);
        }
    }

    // 2. Box dirty modified `I64`, `Bool`, & `Unit` virtual registers to `[r13 + r*8]`.
    if reg_state.iter().enumerate().any(|(r, t)| {
        plan.reg_modified[r]
            && matches!(
                t,
                Some(ScalarType::I64 | ScalarType::Bool | ScalarType::Unit)
            )
    }) {
        asm.mov_rm64(GpReg::Rdx, GpReg::Rbp, plan.reg_dirty_disp);
        for (r, &opt) in reg_state.iter().enumerate() {
            let Some(ty @ (ScalarType::I64 | ScalarType::Bool | ScalarType::Unit)) = opt else {
                continue;
            };
            if !plan.reg_modified[r] {
                continue;
            }
            let skip = asm.new_label();
            emit_test_dirty_bit(asm, GpReg::Rdx, r, skip);
            if ty == ScalarType::Unit {
                asm.mov_ri64(GpReg::Rax, layout::TAG_UNIT);
            } else {
                match plan.reg_locs[&(r as u8, ty)].loc {
                    PhysLoc::Gp(g) => asm.mov_rr(GpReg::Rax, g),
                    PhysLoc::Spill(disp) => asm.mov_rm64(GpReg::Rax, GpReg::Rbp, disp),
                    PhysLoc::Xmm(_) | PhysLoc::ConstUnit => unreachable!(),
                }
                asm.shl_ri8(GpReg::Rax, 7);
                let tag = if ty == ScalarType::I64 {
                    layout::IMM_I64_SMALL_TAG as i32
                } else {
                    layout::TAG_FALSE as i32
                };
                asm.or_ri32(GpReg::Rax, tag);
            }
            asm.mov_mr64(GpReg::R13, (r * 8) as i32, GpReg::Rax);
            asm.bind(skip);
        }
    }

    // 3. Save all modified `F64` values onto native stack save slots before any subnormal C call.
    for sv in &plan.slots {
        if sv.modified && sv.ty == ScalarType::F64 {
            let save_disp = sv
                .f64_save_disp
                .ok_or(JitError::UnsupportedBytecode("missing F64 slot save disp"))?;
            match sv.loc {
                PhysLoc::Xmm(x) => asm.movsd_mx(GpReg::Rbp, save_disp, x),
                PhysLoc::Spill(disp) => {
                    asm.mov_rm64(GpReg::Rax, GpReg::Rbp, disp);
                    asm.mov_mr64(GpReg::Rbp, save_disp, GpReg::Rax);
                }
                PhysLoc::Gp(_) | PhysLoc::ConstUnit => {
                    return Err(JitError::UnsupportedBytecode(
                        "non-F64 phys loc for F64 slot",
                    ));
                }
            }
        }
    }
    for (r, &opt) in reg_state.iter().enumerate() {
        if plan.reg_modified[r] && opt == Some(ScalarType::F64) {
            let rl = plan
                .reg_locs
                .get(&(r as u8, ScalarType::F64))
                .ok_or(JitError::UnsupportedBytecode("missing F64 reg loc"))?;
            let save_disp = rl
                .f64_save_disp
                .ok_or(JitError::UnsupportedBytecode("missing F64 reg save disp"))?;
            match rl.loc {
                PhysLoc::Xmm(x) => asm.movsd_mx(GpReg::Rbp, save_disp, x),
                PhysLoc::Spill(disp) => {
                    asm.mov_rm64(GpReg::Rax, GpReg::Rbp, disp);
                    asm.mov_mr64(GpReg::Rbp, save_disp, GpReg::Rax);
                }
                PhysLoc::Gp(_) | PhysLoc::ConstUnit => {
                    return Err(JitError::UnsupportedBytecode(
                        "non-F64 phys loc for F64 reg",
                    ));
                }
            }
        }
    }

    // Phase B: Box modified `F64` slots & registers (`RotatedF64` -> `IMM_F64` -> `box_f64_fn`).
    for (idx, sv) in plan.slots.iter().enumerate() {
        if !sv.modified || sv.ty != ScalarType::F64 {
            continue;
        }
        let save_disp = sv
            .f64_save_disp
            .ok_or(JitError::UnsupportedBytecode("missing F64 slot save disp"))?;
        emit_box_f64_to_mem(
            asm,
            plan.slot_dirty_disp,
            idx,
            save_disp,
            GpReg::R14,
            ((sv.slot_idx as usize) * 8) as i32,
            exit_pc,
            epilogue_lbl,
        );
    }
    for (r, &opt) in reg_state.iter().enumerate() {
        if !plan.reg_modified[r] || opt != Some(ScalarType::F64) {
            continue;
        }
        let rl = plan
            .reg_locs
            .get(&(r as u8, ScalarType::F64))
            .ok_or(JitError::UnsupportedBytecode("missing F64 reg loc"))?;
        let save_disp = rl
            .f64_save_disp
            .ok_or(JitError::UnsupportedBytecode("missing F64 reg save disp"))?;
        emit_box_f64_to_mem(
            asm,
            plan.reg_dirty_disp,
            r,
            save_disp,
            GpReg::R13,
            (r * 8) as i32,
            exit_pc,
            epilogue_lbl,
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_box_f64_to_mem(
    asm: &mut Assembler,
    dirty_disp: i32,
    dirty_bit: usize,
    save_disp: i32,
    dst_base: GpReg,
    dst_disp: i32,
    exit_pc: u32,
    epilogue_lbl: Label,
) {
    let skip = asm.new_label();
    let try_imm = asm.new_label();
    let slow = asm.new_label();

    asm.mov_rm64(GpReg::Rdx, GpReg::Rbp, dirty_disp);
    emit_test_dirty_bit(asm, GpReg::Rdx, dirty_bit, skip);

    asm.mov_rm64(GpReg::Rax, GpReg::Rbp, save_disp);
    asm.mov_rr(GpReg::Rcx, GpReg::Rax);
    asm.rol_ri8(GpReg::Rcx, 4);
    asm.test_ri32(GpReg::Rcx, layout::ROT_F64_TAG_MASK as i32);
    asm.jcc(Cond::E, try_imm);
    asm.mov_mr64(dst_base, dst_disp, GpReg::Rcx);
    asm.jmp(skip);

    asm.bind(try_imm);
    asm.test_ri32(GpReg::Rax, layout::IMM_LOW7_MASK as i32);
    asm.jcc(Cond::Ne, slow);
    asm.or_ri32(GpReg::Rax, layout::IMM_F64_TAG as i32);
    asm.mov_mr64(dst_base, dst_disp, GpReg::Rax);
    asm.jmp(skip);

    asm.bind(slow);
    // Rare subnormal f64 with low7 != 0: call `ctx.box_f64_fn(ctx.arena_ptr, bits)`.
    asm.mov_rr(GpReg::Rsi, GpReg::Rax);
    asm.mov_rm64(GpReg::Rdi, GpReg::R12, JitRuntimeCtx::OFF_ARENA_PTR);
    asm.mov_rm64(GpReg::Rax, GpReg::R12, JitRuntimeCtx::OFF_BOX_F64_FN);
    asm.call_r(GpReg::Rax);
    asm.cmp_ri32(GpReg::Rax, layout::TAG_UNINIT as i32);
    let ok = asm.new_label();
    asm.jcc(Cond::Ne, ok);
    emit_exit(asm, JitExitKind::InterpretAt, exit_pc, None, epilogue_lbl);
    asm.bind(ok);
    asm.mov_mr64(dst_base, dst_disp, GpReg::Rax);

    asm.bind(skip);
}

fn emit_move_loc(asm: &mut Assembler, dst: PhysLoc, src: PhysLoc, ty: ScalarType) {
    if dst == src
        || matches!(
            (dst, src),
            (PhysLoc::ConstUnit, _) | (_, PhysLoc::ConstUnit)
        )
    {
        return;
    }
    match (dst, src, ty) {
        (PhysLoc::Gp(d), PhysLoc::Gp(s), _) => asm.mov_rr(d, s),
        (PhysLoc::Gp(d), PhysLoc::Spill(disp), _) => asm.mov_rm64(d, GpReg::Rbp, disp),
        (PhysLoc::Spill(disp), PhysLoc::Gp(s), _) => asm.mov_mr64(GpReg::Rbp, disp, s),
        (PhysLoc::Xmm(d), PhysLoc::Xmm(s), _) => asm.movsd_xx(d, s),
        (PhysLoc::Xmm(d), PhysLoc::Spill(disp), _) => asm.movsd_xm(d, GpReg::Rbp, disp),
        (PhysLoc::Spill(disp), PhysLoc::Xmm(s), _) => asm.movsd_mx(GpReg::Rbp, disp, s),
        (PhysLoc::Spill(d), PhysLoc::Spill(s), _) => {
            asm.mov_rm64(GpReg::Rax, GpReg::Rbp, s);
            asm.mov_mr64(GpReg::Rbp, d, GpReg::Rax);
        }
        _ => unreachable!(),
    }
}

fn load_reg_gp(asm: &mut Assembler, plan: &LoopPlan, reg: u8, ty: ScalarType, dst: GpReg) {
    match plan.reg_locs[&(reg, ty)].loc {
        PhysLoc::Gp(g) => {
            if g != dst {
                asm.mov_rr(dst, g);
            }
        }
        PhysLoc::Spill(disp) => asm.mov_rm64(dst, GpReg::Rbp, disp),
        PhysLoc::Xmm(_) | PhysLoc::ConstUnit => unreachable!(),
    }
}

fn load_reg_xmm(asm: &mut Assembler, plan: &LoopPlan, reg: u8, dst: XmmReg) {
    match plan.reg_locs[&(reg, ScalarType::F64)].loc {
        PhysLoc::Xmm(x) => {
            if x != dst {
                asm.movsd_xx(dst, x);
            }
        }
        PhysLoc::Spill(disp) => asm.movsd_xm(dst, GpReg::Rbp, disp),
        PhysLoc::Gp(_) | PhysLoc::ConstUnit => unreachable!(),
    }
}

fn load_reg_any(
    asm: &mut Assembler,
    plan: &LoopPlan,
    reg: u8,
    ty: ScalarType,
    gp: GpReg,
    xmm: XmmReg,
) {
    if ty == ScalarType::F64 {
        load_reg_xmm(asm, plan, reg, xmm);
    } else {
        load_reg_gp(asm, plan, reg, ty, gp);
    }
}

fn store_reg_val(
    asm: &mut Assembler,
    plan: &LoopPlan,
    dst: u8,
    ty: ScalarType,
    gp_val: GpReg,
    xmm_val: XmmReg,
) {
    match (plan.reg_locs[&(dst, ty)].loc, ty) {
        (PhysLoc::Gp(g), ScalarType::I64 | ScalarType::Bool) => {
            if g != gp_val {
                asm.mov_rr(g, gp_val);
            }
        }
        (PhysLoc::Spill(disp), ScalarType::I64 | ScalarType::Bool) => {
            asm.mov_mr64(GpReg::Rbp, disp, gp_val);
        }
        (PhysLoc::Xmm(x), ScalarType::F64) => {
            if x != xmm_val {
                asm.movsd_xx(x, xmm_val);
            }
        }
        (PhysLoc::Spill(disp), ScalarType::F64) => {
            asm.movsd_mx(GpReg::Rbp, disp, xmm_val);
        }
        (PhysLoc::ConstUnit, ScalarType::Unit) => {}
        _ => unreachable!(),
    }
    mark_reg_dirty(asm, plan, dst);
}

fn mark_slot_dirty(asm: &mut Assembler, plan: &LoopPlan, sidx: usize) {
    asm.mov_rm64(GpReg::Rdx, GpReg::Rbp, plan.slot_dirty_disp);
    if sidx < 31 {
        asm.or_ri32(GpReg::Rdx, 1i32 << sidx);
    } else {
        asm.mov_ri64(GpReg::Rax, 1u64 << sidx);
        asm.or_rr(GpReg::Rdx, GpReg::Rax);
    }
    asm.mov_mr64(GpReg::Rbp, plan.slot_dirty_disp, GpReg::Rdx);
}

fn mark_reg_dirty(asm: &mut Assembler, plan: &LoopPlan, dst: u8) {
    if plan.reg_live_in[dst as usize].is_none() {
        asm.mov_rm64(GpReg::Rdx, GpReg::Rbp, plan.reg_dirty_disp);
        if dst < 31 {
            asm.or_ri32(GpReg::Rdx, 1i32 << dst);
        } else {
            asm.mov_ri64(GpReg::Rax, 1u64 << dst);
            asm.or_rr(GpReg::Rdx, GpReg::Rax);
        }
        asm.mov_mr64(GpReg::Rbp, plan.reg_dirty_disp, GpReg::Rdx);
    }
}

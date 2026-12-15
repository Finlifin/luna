//! Mechanical static string / key dispatch DAG LLVM codegen (Proposal 0007 §6.4).
//!
//! Eliminates linear `memcmp` chains on static string matching and reflection-driven
//! key dispatch (`IirInstView::Match` on `str`, `if s == "a" ... else if s == "b"`, and
//! `inline for` `if not matched and s == "field" { matched = true; ... }` chains):
//! 1. Extracts `{ ptr, len }` from the `str` scrutinee once.
//! 2. Emits a single `switch len` (`str_len_sw`) partitioning candidates by exact byte length.
//! 3. Within each multi-entry length bucket, recursively splits on the most-discriminating
//!    byte position via `switch i8` (`str_disc_sw`).
//! 4. At each leaf string of length `L`, compares remaining unchecked bytes using unaligned
//!    (`align 1`) fixed-width integer loads (`i8`/`i16`/`i32`/`i64`, with 2 overlapping loads
//!    for lengths `3/5/6/7/9..=16`, and chunked `i64` XOR-OR for `17..=32`) — guaranteeing
//!    zero out-of-bounds reads (`off + width <= L == scrut_len`) and zero loads for `L == 0`.
//! 5. Emits each reachable arm body **once** in a shared basic block, preserving exact arm
//!    order, `or` patterns, guards, catch-all bindings, and OSDC liveness.

use std::collections::BTreeMap;

use body_ir::{PatId, PatView};
use rustc_hash::{FxHashMap, FxHashSet};

use super::*;
use crate::unit::IirMatchArm;

/// One candidate entry in a static string dispatch DAG.
#[derive(Clone)]
struct StrDispatchEntry {
    /// Exact UTF-8 bytes of the literal key.
    bytes: Vec<u8>,
    /// Ordered list of `(arm_index, guard_inst, bind_local)` matching this literal in source order.
    targets: Vec<(usize, IirId, Option<LocalIdx>)>,
}

/// Extracted catch-all fallback target for string dispatch.
#[derive(Clone, Copy)]
enum StrFallback {
    /// Unreachable / match trap (no catch-all arm).
    Trap,
    /// Empty unit fallback (e.g. `if` chain with no `else` or `matched` run).
    EmptyUnit,
    /// Catch-all arm body with optional `LocalIdx` binding the scrutinee `str`.
    Arm {
        arm_idx: usize,
        bind_local: Option<LocalIdx>,
    },
    /// Raw expression fallback (used by `if / else if / else`).
    Expr(IirId),
}

/// Extracted `if not matched and key == "lit" { matched = true; ... }` item inside a `Block`.
#[derive(Clone)]
struct MatchedStrIfItem {
    matched_local: LocalIdx,
    key_local: LocalIdx,
    lit_bytes: Vec<u8>,
    /// Leading pure `Let` bindings inside the enclosing `inline for` / `inline if` block that
    /// must run inside the matched arm block before `then_br`.
    prelude_stmts: Vec<IirId>,
    then_br: IirId,
}

/// Reachable arm body with optional pure prelude statements executed right before `body`.
#[derive(Clone)]
struct StrArmBody {
    arm_idx: usize,
    prelude: Vec<IirId>,
    body: IirId,
}

impl<'a, S: LlvmBuilderSink> IirToLlvmEmitter<'a, S> {
    #[inline]
    pub(super) fn str_dispatch_enabled(&self) -> bool {
        self.bitvec_opt_config.enabled
            && self.bitvec_opt_config.enable_scan_simd
            && self.bitvec_opt_config.profile_override != Some(bitvec_opt::TargetProfile::Generic)
    }

    #[inline]
    pub(super) fn target_is_little_endian(&self) -> bool {
        !matches!(
            self.fcu.target_arch.as_str(),
            "s390x" | "sparc" | "sparc64" | "powerpc" | "powerpc64" | "mips" | "mips64" | "m68k"
        )
    }

    /// Hook 1: Attempt to emit `IirInstView::Match` on a `str` scrutinee via a length-bucketed
    /// discriminating-byte + fixed-width integer compare DAG.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_emit_str_match_dag(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        arms: &[IirMatchArm],
        scrut_val: LlvmValId,
        scrut_ty_term: TermId,
        inst_ty_term: TermId,
        inst_ty: LlvmTypeId,
    ) -> Result<Option<LlvmValId>, EmitError> {
        if !self.str_dispatch_enabled() || arms.is_empty() {
            return Ok(None);
        }
        let eff_ty = unwrap_value_term(self.fcu, scrut_ty_term);
        if !matches!(
            self.fcu.pool.view(eff_ty),
            TermData::Primitive(Primitive::Str)
        ) {
            return Ok(None);
        }

        // Parse arms in source order up to the first unguarded catch-all arm.
        let mut lit_order: Vec<Vec<u8>> = Vec::new();
        let mut lit_map: FxHashMap<Vec<u8>, usize> = FxHashMap::default();
        let mut entries: Vec<StrDispatchEntry> = Vec::new();
        let mut fallback = StrFallback::Trap;
        let mut fallback_guarded_chain: Vec<(usize, IirId, Option<LocalIdx>)> = Vec::new();

        for (ai, arm) in arms.iter().enumerate() {
            if self.pat_moves_non_copy_emit(ctx.unit, arm.pattern) {
                return Ok(None);
            }
            if let Some(bind_local) = self.extract_str_catchall_pat(ctx.unit, arm.pattern) {
                if arm.guard.is_some() {
                    fallback_guarded_chain.push((ai, arm.guard, bind_local));
                    continue;
                }
                fallback = StrFallback::Arm {
                    arm_idx: ai,
                    bind_local,
                };
                break;
            }
            // If a guarded catch-all appeared BEFORE a literal arm, bail out so arm ordering
            // with respect to the guarded catch-all is never disturbed.
            if !fallback_guarded_chain.is_empty() {
                return Ok(None);
            }
            let Some((lits, bind_local)) = self.extract_str_lit_pat(ctx.unit, arm.pattern) else {
                return Ok(None);
            };
            if lits.is_empty() {
                return Ok(None);
            }
            for bytes in lits {
                let idx = if let Some(&existing) = lit_map.get(&bytes) {
                    existing
                } else {
                    let idx = entries.len();
                    lit_map.insert(bytes.clone(), idx);
                    lit_order.push(bytes.clone());
                    entries.push(StrDispatchEntry {
                        bytes,
                        targets: Vec::new(),
                    });
                    idx
                };
                // If an earlier unguarded arm already matched this exact literal, later arms for
                // the same literal are unreachable and ignored.
                let already_unguarded = entries[idx].targets.iter().any(|(_, g, _)| !g.is_some());
                if !already_unguarded {
                    entries[idx].targets.push((ai, arm.guard, bind_local));
                }
            }
        }

        // Only emit the DAG when we have at least 2 distinct string literals and no guarded catch-all.
        if !fallback_guarded_chain.is_empty() || entries.len() < 2 {
            return Ok(None);
        }

        // Collect all reachable arm indices so each arm body is emitted exactly once.
        let mut arm_bodies: Vec<StrArmBody> = Vec::new();
        let mut seen_arms: FxHashSet<usize> = FxHashSet::default();
        for e in &entries {
            for &(ai, _, _) in &e.targets {
                if seen_arms.insert(ai) {
                    arm_bodies.push(StrArmBody {
                        arm_idx: ai,
                        prelude: Vec::new(),
                        body: arms[ai].body,
                    });
                }
            }
        }
        if let StrFallback::Arm { arm_idx, .. } = fallback
            && seen_arms.insert(arm_idx)
        {
            arm_bodies.push(StrArmBody {
                arm_idx,
                prelude: Vec::new(),
                body: arms[arm_idx].body,
            });
        }

        let res = self.emit_str_dispatch_dag(
            ctx,
            scrut_val,
            &entries,
            &arm_bodies,
            fallback,
            inst_ty_term,
            inst_ty,
        )?;
        Ok(Some(res))
    }

    /// Hook 2: Attempt to emit an `if s == "a" { ... } else if s == "b" { ... } else { ... }`
    /// chain as a static string dispatch DAG.
    pub(super) fn try_emit_str_if_else_chain(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        cond: IirId,
        then_br: IirId,
        else_br: IirId,
        inst_ty_term: TermId,
        inst_ty: LlvmTypeId,
    ) -> Result<Option<LlvmValId>, EmitError> {
        if !self.str_dispatch_enabled() || !else_br.is_some() {
            return Ok(None);
        }
        let Some((key_local, first_lit)) = self.extract_local_str_eq_lit(ctx, cond, None) else {
            return Ok(None);
        };

        let mut entries: Vec<StrDispatchEntry> = Vec::new();
        let mut lit_seen: FxHashSet<Vec<u8>> = FxHashSet::default();
        let mut arm_bodies: Vec<StrArmBody> = Vec::new();

        lit_seen.insert(first_lit.clone());
        entries.push(StrDispatchEntry {
            bytes: first_lit,
            targets: vec![(0, IirId::NONE, None)],
        });
        arm_bodies.push(StrArmBody {
            arm_idx: 0,
            prelude: Vec::new(),
            body: then_br,
        });

        let mut cur_else = else_br;
        while cur_else.is_some() {
            let unwrapped = self.unwrap_transparent_expr(ctx.unit, cur_else);
            let Some(IirInstView::If {
                cond: ec,
                then_br: et,
                else_br: ee,
            }) = ctx.unit.inst_view(unwrapped)
            else {
                break;
            };
            let Some((loc, lit)) = self.extract_local_str_eq_lit(ctx, ec, None) else {
                break;
            };
            if loc != key_local {
                break;
            }
            if lit_seen.insert(lit.clone()) {
                let arm_idx = arm_bodies.len();
                entries.push(StrDispatchEntry {
                    bytes: lit,
                    targets: vec![(arm_idx, IirId::NONE, None)],
                });
                arm_bodies.push(StrArmBody {
                    arm_idx,
                    prelude: Vec::new(),
                    body: et,
                });
            }
            cur_else = ee;
        }

        if entries.len() < 2 {
            return Ok(None);
        }

        let str_ll_ty = self.lower_type(TermId::STR);
        let scrut_val =
            self.sink
                .build_load(str_ll_ty, ctx.local_slots[key_local.index()], "str_key");
        let fallback = if cur_else.is_some() {
            StrFallback::Expr(cur_else)
        } else {
            StrFallback::EmptyUnit
        };

        let res = self.emit_str_dispatch_dag(
            ctx,
            scrut_val,
            &entries,
            &arm_bodies,
            fallback,
            inst_ty_term,
            inst_ty,
        )?;
        Ok(Some(res))
    }

    /// Hook 3: Emits a `Block { stmts, result }` while lifting any contiguous run of `>= 2`
    /// `if not matched and key_s == "lit" { matched = true; ... }` statements (such as
    /// `inline for` reflection field dispatchers, including nested `inline if` / `const` blocks
    /// and trailing unit-typed `result` items) into a static string dispatch DAG.
    pub(super) fn emit_block_with_str_dispatch_runs(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        stmts: &[IirId],
        result: IirId,
        inst_ty: LlvmTypeId,
    ) -> Result<LlvmValId, EmitError> {
        let include_result = self.str_dispatch_enabled()
            && result.is_some()
            && self.extract_matched_str_if_item(ctx, result).is_some();
        let total_len = stmts.len() + usize::from(include_result);
        let can_lift = self.str_dispatch_enabled() && total_len >= 2;
        let item_at = |idx: usize| -> IirId {
            if idx < stmts.len() {
                stmts[idx]
            } else {
                result
            }
        };

        let mut i = 0usize;
        while i < total_len {
            if ctx.terminated {
                break;
            }
            if can_lift && let Some(first) = self.extract_matched_str_if_item(ctx, item_at(i)) {
                let mut run = vec![first.clone()];
                let mut seen_lits: FxHashSet<Vec<u8>> = FxHashSet::default();
                seen_lits.insert(first.lit_bytes.clone());
                let mut j = i + 1;
                let mut last_matched_end = j;
                while j < total_len {
                    let candidate = item_at(j);
                    if self.is_empty_unit_branch(ctx.unit, candidate) {
                        j += 1;
                        continue;
                    }
                    let Some(next) = self.extract_matched_str_if_item(ctx, candidate) else {
                        break;
                    };
                    if next.matched_local != first.matched_local
                        || next.key_local != first.key_local
                    {
                        break;
                    }
                    // Duplicate literal in the same `matched` run is unreachable after the first;
                    // bail out of extending if duplicate so we stay 100% conservative.
                    if !seen_lits.insert(next.lit_bytes.clone()) {
                        break;
                    }
                    run.push(next);
                    j += 1;
                    last_matched_end = j;
                }

                if run.len() >= 2 {
                    self.emit_matched_str_run(ctx, &run)?;
                    i = last_matched_end;
                    continue;
                }
            }
            let _ = self.emit_inst(ctx, item_at(i))?;
            i += 1;
        }

        if !ctx.terminated && result.is_some() && !include_result {
            self.emit_inst(ctx, result)
        } else if !ctx.terminated {
            Ok(self.sink.const_null(inst_ty))
        } else {
            Ok(self.sink.const_undef(inst_ty))
        }
    }

    fn emit_matched_str_run(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        run: &[MatchedStrIfItem],
    ) -> Result<(), EmitError> {
        let matched_loc = run[0].matched_local;
        let key_loc = run[0].key_local;
        let i1_ty = self.sink.define_type(LlvmTypeDesc::Int(1));
        let unit_ll_ty = self.lower_type(TermId::UNIT);

        let matched_val = self
            .sink
            .build_load(i1_ty, ctx.local_slots[matched_loc.index()], "sm_m");
        let dispatch_lbl = self.fresh_label("str_mrun_disp");
        let done_lbl = self.fresh_label("str_mrun_done");
        let dispatch_bb = self.sink.append_block(ctx.func, &dispatch_lbl);
        let done_bb = self.sink.append_block(ctx.func, &done_lbl);

        // Only enter the dispatch DAG when `matched == false`!
        self.sink.build_cond_br(matched_val, done_bb, dispatch_bb);

        self.sink.position_at_end(dispatch_bb);
        ctx.current_bb = dispatch_bb;
        ctx.terminated = false;

        let str_ll_ty = self.lower_type(TermId::STR);
        let scrut_val = self
            .sink
            .build_load(str_ll_ty, ctx.local_slots[key_loc.index()], "sm_key");

        let mut entries = Vec::with_capacity(run.len());
        let mut arm_bodies = Vec::with_capacity(run.len());
        for (idx, item) in run.iter().enumerate() {
            entries.push(StrDispatchEntry {
                bytes: item.lit_bytes.clone(),
                targets: vec![(idx, IirId::NONE, None)],
            });
            arm_bodies.push(StrArmBody {
                arm_idx: idx,
                prelude: item.prelude_stmts.clone(),
                body: item.then_br,
            });
        }

        let _ = self.emit_str_dispatch_dag(
            ctx,
            scrut_val,
            &entries,
            &arm_bodies,
            StrFallback::EmptyUnit,
            TermId::UNIT,
            unit_ll_ty,
        )?;
        if !ctx.terminated {
            self.sink.build_br(done_bb);
        }

        self.sink.position_at_end(done_bb);
        ctx.current_bb = done_bb;
        ctx.terminated = false;
        Ok(())
    }

    // ── Core Length-Bucketed + Discriminating-Byte + Fixed-Width DAG Emitter ─

    #[allow(clippy::too_many_arguments)]
    fn emit_str_dispatch_dag(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        scrut_val: LlvmValId,
        entries: &[StrDispatchEntry],
        arm_bodies: &[StrArmBody],
        fallback: StrFallback,
        inst_ty_term: TermId,
        inst_ty: LlvmTypeId,
    ) -> Result<LlvmValId, EmitError> {
        let ptr_bits = self.fcu.target_pointer_bits;
        let usize_ty = self.sink.define_type(LlvmTypeDesc::Int(ptr_bits));
        let scrut_ptr = self.sink.build_extract_value(scrut_val, 0, "str_ptr");
        let scrut_len = self.sink.build_extract_value(scrut_val, 1, "str_len");

        let merge_lbl = self.fresh_label("str_merge");
        let merge_bb = self.sink.append_block(ctx.func, &merge_lbl);
        let fallback_lbl = self.fresh_label("str_fallback");
        let fallback_bb = self.sink.append_block(ctx.func, &fallback_lbl);

        // Allocate one shared basic block per unique arm body.
        let mut arm_bbs: FxHashMap<usize, LlvmBlockId> = FxHashMap::default();
        for ab in arm_bodies {
            let ai = ab.arm_idx;
            let lbl = self.fresh_label(&format!("str_arm{ai}"));
            arm_bbs.insert(ai, self.sink.append_block(ctx.func, &lbl));
        }

        // Partition entries by exact byte length (`BTreeMap` for deterministic IR order).
        let mut by_len: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (ei, e) in entries.iter().enumerate() {
            by_len.entry(e.bytes.len()).or_default().push(ei);
        }

        // Emit top-level `switch len` (`str_len_sw`)!
        let mut len_cases: Vec<(LlvmValId, LlvmBlockId)> = Vec::with_capacity(by_len.len());
        let mut len_bbs: Vec<(usize, Vec<usize>, LlvmBlockId)> = Vec::with_capacity(by_len.len());
        for (len, idxs) in by_len {
            let lbl = self.fresh_label(&format!("str_len{len}"));
            let bb = self.sink.append_block(ctx.func, &lbl);
            let len_c = self.sink.const_int(usize_ty, len as u64, false);
            len_cases.push((len_c, bb));
            len_bbs.push((len, idxs, bb));
        }
        self.sink.build_switch(scrut_len, fallback_bb, &len_cases);

        // Emit each length bucket's discriminating-byte trie + fixed-width leaf compares.
        for (len, idxs, bucket_bb) in len_bbs {
            self.sink.position_at_end(bucket_bb);
            ctx.current_bb = bucket_bb;
            ctx.terminated = false;
            let mut checked = vec![false; len];
            self.emit_str_bucket_node(
                ctx,
                scrut_val,
                scrut_ptr,
                len,
                entries,
                &idxs,
                &mut checked,
                &arm_bbs,
                fallback_bb,
            )?;
        }

        // Emit each reachable arm body ONCE and collect incoming PHI values.
        let mut incoming: Vec<(LlvmValId, LlvmBlockId)> = Vec::new();
        for ab in arm_bodies {
            let Some(&bb) = arm_bbs.get(&ab.arm_idx) else {
                continue;
            };
            self.sink.position_at_end(bb);
            ctx.current_bb = bb;
            ctx.terminated = false;
            for &ps in &ab.prelude {
                if ctx.terminated {
                    break;
                }
                let _ = self.emit_inst(ctx, ps)?;
            }
            if ctx.terminated {
                continue;
            }
            let val = self.emit_inst(ctx, ab.body)?;
            if !ctx.terminated {
                let end_bb = ctx.current_bb;
                self.sink.build_br(merge_bb);
                incoming.push((val, end_bb));
            }
        }

        // Emit fallback block.
        self.sink.position_at_end(fallback_bb);
        ctx.current_bb = fallback_bb;
        ctx.terminated = false;
        match fallback {
            StrFallback::Trap => {
                self.sink.build_unreachable();
                ctx.terminated = true;
            }
            StrFallback::EmptyUnit => {
                let end_bb = ctx.current_bb;
                self.sink.build_br(merge_bb);
                incoming.push((self.sink.const_null(inst_ty), end_bb));
            }
            StrFallback::Arm {
                arm_idx,
                bind_local,
            } => {
                if let Some(loc) = bind_local
                    && loc.index() < ctx.local_slots.len()
                {
                    self.sink
                        .build_store(scrut_val, ctx.local_slots[loc.index()]);
                    self.emit_osdc_set_local_live(ctx, loc);
                }
                let target_bb = arm_bbs[&arm_idx];
                self.sink.build_br(target_bb);
                ctx.terminated = true;
            }
            StrFallback::Expr(expr) => {
                let val = self.emit_inst(ctx, expr)?;
                if !ctx.terminated {
                    let end_bb = ctx.current_bb;
                    self.sink.build_br(merge_bb);
                    incoming.push((val, end_bb));
                }
            }
        }

        // Position at `merge_bb` and build PHI if reachable.
        self.sink.position_at_end(merge_bb);
        ctx.current_bb = merge_bb;
        if incoming.is_empty() {
            self.sink.build_unreachable();
            ctx.terminated = true;
            Ok(self.sink.const_undef(inst_ty))
        } else {
            ctx.terminated = false;
            if self.is_void_term(inst_ty_term) {
                Ok(self.sink.const_null(inst_ty))
            } else {
                Ok(self.sink.build_phi(inst_ty, &incoming, "str_match_res"))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_str_bucket_node(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        scrut_val: LlvmValId,
        scrut_ptr: LlvmValId,
        len: usize,
        entries: &[StrDispatchEntry],
        bucket: &[usize],
        checked: &mut [bool],
        arm_bbs: &FxHashMap<usize, LlvmBlockId>,
        fallback_bb: LlvmBlockId,
    ) -> Result<(), EmitError> {
        if bucket.is_empty() {
            self.sink.build_br(fallback_bb);
            ctx.terminated = true;
            return Ok(());
        }

        if bucket.len() == 1 {
            let entry = &entries[bucket[0]];
            let eq = self.emit_fixed_width_str_eq(scrut_ptr, &entry.bytes, checked);
            if let Some(eq_val) = eq {
                let hit_lbl = self.fresh_label("str_hit");
                let hit_bb = self.sink.append_block(ctx.func, &hit_lbl);
                self.sink.build_cond_br(eq_val, hit_bb, fallback_bb);
                self.sink.position_at_end(hit_bb);
                ctx.current_bb = hit_bb;
                ctx.terminated = false;
            }
            return self.emit_str_entry_targets(
                ctx,
                scrut_val,
                &entry.targets,
                arm_bbs,
                fallback_bb,
            );
        }

        // Choose the unchecked byte position in `0..len` that maximizes distinct byte values
        // (breaking ties by smallest maximum sub-bucket size, then smallest offset).
        let mut best_pos: Option<usize> = None;
        let mut best_score: (usize, usize) = (0, usize::MAX); // (distinct_count, max_group)
        for pos in 0..len {
            if checked[pos] {
                continue;
            }
            let mut counts = [0usize; 256];
            let mut distinct = 0usize;
            let mut max_grp = 0usize;
            for &ei in bucket {
                let b = entries[ei].bytes[pos] as usize;
                if counts[b] == 0 {
                    distinct += 1;
                }
                counts[b] += 1;
                if counts[b] > max_grp {
                    max_grp = counts[b];
                }
            }
            if distinct > 1
                && (distinct > best_score.0 || (distinct == best_score.0 && max_grp < best_score.1))
            {
                best_score = (distinct, max_grp);
                best_pos = Some(pos);
            }
        }

        let Some(pos) = best_pos else {
            // Unreachable when entries are distinct; safely fall back.
            self.sink.build_br(fallback_bb);
            ctx.terminated = true;
            return Ok(());
        };

        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        let ptr_bits = self.fcu.target_pointer_bits;
        let usize_ty = self.sink.define_type(LlvmTypeDesc::Int(ptr_bits));
        let byte_ptr = if pos == 0 {
            scrut_ptr
        } else {
            let off_v = self.sink.const_int(usize_ty, pos as u64, false);
            self.sink.build_gep(i8_ty, scrut_ptr, &[off_v], "str_bp")
        };
        let disc_byte = self.sink.build_load_aligned(i8_ty, byte_ptr, 1, "str_disc");

        let mut groups: BTreeMap<u8, Vec<usize>> = BTreeMap::new();
        for &ei in bucket {
            groups.entry(entries[ei].bytes[pos]).or_default().push(ei);
        }

        let mut cases: Vec<(LlvmValId, LlvmBlockId)> = Vec::with_capacity(groups.len());
        let mut sub_bbs: Vec<(Vec<usize>, LlvmBlockId)> = Vec::with_capacity(groups.len());
        for (b, sub) in groups {
            let lbl = self.fresh_label(&format!("str_disc_{pos}_{b:02x}"));
            let bb = self.sink.append_block(ctx.func, &lbl);
            let b_c = self.sink.const_int(i8_ty, b as u64, false);
            cases.push((b_c, bb));
            sub_bbs.push((sub, bb));
        }

        self.sink.build_switch(disc_byte, fallback_bb, &cases);

        checked[pos] = true;
        for (sub, bb) in sub_bbs {
            self.sink.position_at_end(bb);
            ctx.current_bb = bb;
            ctx.terminated = false;
            self.emit_str_bucket_node(
                ctx,
                scrut_val,
                scrut_ptr,
                len,
                entries,
                &sub,
                checked,
                arm_bbs,
                fallback_bb,
            )?;
        }
        checked[pos] = false;
        Ok(())
    }

    fn emit_str_entry_targets(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        scrut_val: LlvmValId,
        targets: &[(usize, IirId, Option<LocalIdx>)],
        arm_bbs: &FxHashMap<usize, LlvmBlockId>,
        fallback_bb: LlvmBlockId,
    ) -> Result<(), EmitError> {
        for (ti, &(arm_idx, guard, bind_local)) in targets.iter().enumerate() {
            if let Some(loc) = bind_local
                && loc.index() < ctx.local_slots.len()
            {
                self.sink
                    .build_store(scrut_val, ctx.local_slots[loc.index()]);
                self.emit_osdc_set_local_live(ctx, loc);
            }
            let target_bb = arm_bbs[&arm_idx];
            if guard.is_some() {
                let gval = self.emit_inst(ctx, guard)?;
                if ctx.terminated {
                    return Ok(());
                }
                let next_bb = if ti + 1 < targets.len() {
                    let lbl = self.fresh_label("str_gfail");
                    self.sink.append_block(ctx.func, &lbl)
                } else {
                    fallback_bb
                };
                self.sink.build_cond_br(gval, target_bb, next_bb);
                if ti + 1 < targets.len() {
                    self.sink.position_at_end(next_bb);
                    ctx.current_bb = next_bb;
                    ctx.terminated = false;
                } else {
                    ctx.terminated = true;
                }
            } else {
                self.sink.build_br(target_bb);
                ctx.terminated = true;
                return Ok(());
            }
        }
        Ok(())
    }

    /// Emits fixed-width unaligned (`align 1`) integer equality comparison for `target` bytes
    /// against `scrut_ptr[0..target.len()]`. Returns `None` if every byte was already verified
    /// by discriminating `switch i8` nodes (including `target.is_empty()`).
    fn emit_fixed_width_str_eq(
        &mut self,
        scrut_ptr: LlvmValId,
        target: &[u8],
        checked: &[bool],
    ) -> Option<LlvmValId> {
        let len = target.len();
        if len == 0 || checked.iter().all(|&c| c) {
            return None;
        }
        // If only a single unchecked byte remains, compare that 1 byte directly!
        let unchecked: Vec<usize> = (0..len).filter(|&i| !checked[i]).collect();
        if unchecked.len() == 1 {
            let pos = unchecked[0];
            return Some(self.emit_unaligned_chunk_eq(scrut_ptr, pos, &target[pos..pos + 1]));
        }

        match len {
            1 => Some(self.emit_unaligned_chunk_eq(scrut_ptr, 0, target)),
            2 => Some(self.emit_unaligned_chunk_eq(scrut_ptr, 0, target)),
            3 => {
                // Two overlapping align-1 `i16` loads at +0 and +1 (100% in bounds: 1+2 <= 3).
                let c0 = self.emit_unaligned_chunk_xor(scrut_ptr, 0, &target[0..2]);
                let c1 = self.emit_unaligned_chunk_xor(scrut_ptr, 1, &target[1..3]);
                let i16_ty = self.sink.define_type(LlvmTypeDesc::Int(16));
                let both = self.sink.build_or(c0, c1, "str_x2");
                let zero = self.sink.const_int(i16_ty, 0, false);
                Some(self.sink.build_icmp(LlvmCmpPred::Eq, both, zero, "str_eq3"))
            }
            4 => Some(self.emit_unaligned_chunk_eq(scrut_ptr, 0, target)),
            5..=7 => {
                // Two overlapping align-1 `i32` loads at +0 and +(len-4).
                let off1 = len - 4;
                let c0 = self.emit_unaligned_chunk_xor(scrut_ptr, 0, &target[0..4]);
                let c1 = self.emit_unaligned_chunk_xor(scrut_ptr, off1, &target[off1..len]);
                let i32_ty = self.sink.define_type(LlvmTypeDesc::Int(32));
                let both = self.sink.build_or(c0, c1, "str_x4");
                let zero = self.sink.const_int(i32_ty, 0, false);
                Some(self.sink.build_icmp(LlvmCmpPred::Eq, both, zero, "str_eq7"))
            }
            8 => Some(self.emit_unaligned_chunk_eq(scrut_ptr, 0, target)),
            9..=16 => {
                // Two overlapping align-1 `i64` loads at +0 and +(len-8).
                let off1 = len - 8;
                let c0 = self.emit_unaligned_chunk_xor(scrut_ptr, 0, &target[0..8]);
                let c1 = self.emit_unaligned_chunk_xor(scrut_ptr, off1, &target[off1..len]);
                let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                let both = self.sink.build_or(c0, c1, "str_x8");
                let zero = self.sink.const_int(i64_ty, 0, false);
                Some(
                    self.sink
                        .build_icmp(LlvmCmpPred::Eq, both, zero, "str_eq16"),
                )
            }
            17..=32 => {
                // Unrolled align-1 `i64` XOR-OR accumulation with overlapping final 8 bytes.
                let i64_ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                let mut acc = self.emit_unaligned_chunk_xor(scrut_ptr, 0, &target[0..8]);
                let mut off = 8usize;
                while off + 8 < len {
                    let x = self.emit_unaligned_chunk_xor(scrut_ptr, off, &target[off..off + 8]);
                    acc = self.sink.build_or(acc, x, "str_xw");
                    off += 8;
                }
                let tail_off = len - 8;
                let tail_x =
                    self.emit_unaligned_chunk_xor(scrut_ptr, tail_off, &target[tail_off..len]);
                acc = self.sink.build_or(acc, tail_x, "str_xwt");
                let zero = self.sink.const_int(i64_ty, 0, false);
                Some(self.sink.build_icmp(LlvmCmpPred::Eq, acc, zero, "str_eq32"))
            }
            _ => {
                // Long string (`> 32` bytes): delegate to `build_str_eq` (length already matched!).
                let ptr_bits = self.fcu.target_pointer_bits;
                let usize_ty = self.sink.define_type(LlvmTypeDesc::Int(ptr_bits));
                let str_ty = self.lower_type(TermId::STR);
                let gname = self.fresh_label("str_lit");
                let gptr = self.sink.const_string_global(&gname, target);
                let len_v = self.sink.const_int(usize_ty, len as u64, false);
                let lit_str = self.sink.const_struct(str_ty, &[gptr, len_v], false);
                let undef = self.sink.const_undef(str_ty);
                let s0 = self.sink.build_insert_value(undef, scrut_ptr, 0, "sl_s0");
                let s1 = self.sink.build_insert_value(s0, len_v, 1, "sl_s1");
                Some(self.sink.build_str_eq(s1, lit_str, "str_eqlong"))
            }
        }
    }

    fn pack_chunk_int(&self, chunk: &[u8]) -> u64 {
        let le = self.target_is_little_endian();
        match chunk.len() {
            1 => chunk[0] as u64,
            2 => {
                let arr = [chunk[0], chunk[1]];
                if le {
                    u16::from_le_bytes(arr) as u64
                } else {
                    u16::from_be_bytes(arr) as u64
                }
            }
            4 => {
                let arr = [chunk[0], chunk[1], chunk[2], chunk[3]];
                if le {
                    u32::from_le_bytes(arr) as u64
                } else {
                    u32::from_be_bytes(arr) as u64
                }
            }
            8 => {
                let arr = [
                    chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
                ];
                if le {
                    u64::from_le_bytes(arr)
                } else {
                    u64::from_be_bytes(arr)
                }
            }
            _ => unreachable!("fixed chunk width must be 1, 2, 4, or 8"),
        }
    }

    fn load_unaligned_chunk(
        &mut self,
        base_ptr: LlvmValId,
        off: usize,
        width_bytes: usize,
    ) -> (LlvmValId, LlvmTypeId) {
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        let ptr_bits = self.fcu.target_pointer_bits;
        let usize_ty = self.sink.define_type(LlvmTypeDesc::Int(ptr_bits));
        let int_ty = self
            .sink
            .define_type(LlvmTypeDesc::Int((width_bytes * 8) as u32));
        let ptr = if off == 0 {
            base_ptr
        } else {
            let off_v = self.sink.const_int(usize_ty, off as u64, false);
            self.sink.build_gep(i8_ty, base_ptr, &[off_v], "str_cp")
        };
        let loaded = self.sink.build_load_aligned(int_ty, ptr, 1, "str_w");
        (loaded, int_ty)
    }

    fn emit_unaligned_chunk_xor(
        &mut self,
        base_ptr: LlvmValId,
        off: usize,
        chunk: &[u8],
    ) -> LlvmValId {
        let (loaded, int_ty) = self.load_unaligned_chunk(base_ptr, off, chunk.len());
        let expected = self
            .sink
            .const_int(int_ty, self.pack_chunk_int(chunk), false);
        self.sink.build_xor(loaded, expected, "str_xor")
    }

    fn emit_unaligned_chunk_eq(
        &mut self,
        base_ptr: LlvmValId,
        off: usize,
        chunk: &[u8],
    ) -> LlvmValId {
        let (loaded, int_ty) = self.load_unaligned_chunk(base_ptr, off, chunk.len());
        let expected = self
            .sink
            .const_int(int_ty, self.pack_chunk_int(chunk), false);
        self.sink
            .build_icmp(LlvmCmpPred::Eq, loaded, expected, "str_weq")
    }

    // ── Pattern & IIR Extraction Helpers (Strictly Name-Independent) ─────────

    fn extract_str_catchall_pat(&self, unit: &IirUnit, pat: PatId) -> Option<Option<LocalIdx>> {
        if !pat.is_some() {
            return None;
        }
        match unit.patterns.view(pat) {
            PatView::Wild => Some(None),
            PatView::Binding { local, inner } | PatView::Observe { local, inner } => {
                if !inner.is_some() {
                    Some(Some(local))
                } else {
                    match unit.patterns.view(inner) {
                        PatView::Wild => Some(Some(local)),
                        _ => None,
                    }
                }
            }
            PatView::Remap { pattern, .. } => self.extract_str_catchall_pat(unit, pattern),
            _ => None,
        }
    }

    fn extract_str_lit_pat(
        &self,
        unit: &IirUnit,
        pat: PatId,
    ) -> Option<(Vec<Vec<u8>>, Option<LocalIdx>)> {
        if !pat.is_some() {
            return None;
        }
        match unit.patterns.view(pat) {
            PatView::LitTerm(term) => match self.fcu.pool.view(term) {
                TermData::ValString(sym) => {
                    Some((vec![self.fcu.pool.sym_str(sym).as_bytes().to_vec()], None))
                }
                _ => None,
            },
            PatView::Or(alts) => {
                let mut out = Vec::new();
                for alt in alts.iter() {
                    let (mut sub, bind) = self.extract_str_lit_pat(unit, alt)?;
                    if bind.is_some() {
                        return None;
                    }
                    out.append(&mut sub);
                }
                Some((out, None))
            }
            PatView::Binding { local, inner } | PatView::Observe { local, inner } => {
                if !inner.is_some() {
                    return None;
                }
                let (lits, inner_bind) = self.extract_str_lit_pat(unit, inner)?;
                if inner_bind.is_some() {
                    return None;
                }
                Some((lits, Some(local)))
            }
            PatView::Remap { pattern, .. } => self.extract_str_lit_pat(unit, pattern),
            _ => None,
        }
    }

    pub(super) fn unwrap_transparent_expr(&self, unit: &IirUnit, mut id: IirId) -> IirId {
        for _ in 0..8 {
            match unit.inst_view(id) {
                Some(IirInstView::Discard(inner)) | Some(IirInstView::UnsafeScope(inner)) => {
                    id = inner;
                }
                Some(IirInstView::CleanupScope { body, drops, .. }) if drops.is_empty() => {
                    id = body;
                }
                Some(IirInstView::Block { stmts, result }) => {
                    if stmts.is_empty() && result.is_some() {
                        id = result;
                    } else if stmts.len() == 1
                        && (!result.is_some()
                            || matches!(
                                unit.inst_view(result),
                                Some(IirInstView::Unit)
                                    | Some(IirInstView::LitConstTerm(TermId::UNIT))
                            ))
                    {
                        id = stmts[0];
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }
        id
    }

    fn extract_str_const_bytes(
        &self,
        ctx: &FnEmitCtx<'_>,
        id: IirId,
        local_consts: Option<&FxHashMap<LocalIdx, Vec<u8>>>,
        depth: usize,
    ) -> Option<Vec<u8>> {
        if depth > 4 {
            return None;
        }
        let unit = ctx.unit;
        let id = self.unwrap_transparent_expr(unit, id);
        match unit.inst_view(id)? {
            IirInstView::LitStr(sym) => Some(self.fcu.pool.sym_str(sym).as_bytes().to_vec()),
            IirInstView::LitConstTerm(term) => match self.fcu.pool.view(term) {
                TermData::ValString(sym) => Some(self.fcu.pool.sym_str(sym).as_bytes().to_vec()),
                _ => None,
            },
            IirInstView::Local(loc) => {
                if let Some(map) = local_consts
                    && let Some(bytes) = map.get(&loc)
                {
                    return Some(bytes.clone());
                }
                if let Some(&def_id) = ctx.immutable_locals.pure_defs.get(&loc) {
                    return self.extract_str_const_bytes(ctx, def_id, local_consts, depth + 1);
                }
                None
            }
            _ => None,
        }
    }

    fn extract_str_local(&self, unit: &IirUnit, id: IirId) -> Option<LocalIdx> {
        let id = self.unwrap_transparent_expr(unit, id);
        let IirInstView::Local(loc) = unit.inst_view(id)? else {
            return None;
        };
        if loc.index() >= unit.locals.len() {
            return None;
        }
        let ty = unwrap_value_term(self.fcu, unit.locals[loc.index()].ty.core);
        matches!(self.fcu.pool.view(ty), TermData::Primitive(Primitive::Str)).then_some(loc)
    }

    fn extract_local_str_eq_lit(
        &self,
        ctx: &FnEmitCtx<'_>,
        id: IirId,
        local_consts: Option<&FxHashMap<LocalIdx, Vec<u8>>>,
    ) -> Option<(LocalIdx, Vec<u8>)> {
        let unit = ctx.unit;
        let id = self.unwrap_transparent_expr(unit, id);
        let (left, right) = match unit.inst_view(id)? {
            IirInstView::IntBinary {
                op: IntegerOp::Equal,
                left,
                right,
            } => (left, right),
            IirInstView::ScalarCmp {
                op: ScalarCmpOp::Eq,
                left,
                right,
            } => (left, right),
            _ => return None,
        };
        let l_const = self.extract_str_const_bytes(ctx, left, local_consts, 0);
        let r_const = self.extract_str_const_bytes(ctx, right, local_consts, 0);
        if l_const.is_none()
            && let (Some(loc), Some(lit)) = (self.extract_str_local(unit, left), r_const.clone())
        {
            return Some((loc, lit));
        }
        if r_const.is_none()
            && let (Some(lit), Some(loc)) = (l_const, self.extract_str_local(unit, right))
        {
            return Some((loc, lit));
        }
        None
    }

    pub(super) fn is_empty_unit_branch(&self, unit: &IirUnit, id: IirId) -> bool {
        if !id.is_some() {
            return true;
        }
        let id = self.unwrap_transparent_expr(unit, id);
        matches!(
            unit.inst_view(id),
            Some(IirInstView::Unit) | Some(IirInstView::LitConstTerm(TermId::UNIT))
        ) || matches!(
            unit.inst_view(id),
            Some(IirInstView::Block { ref stmts, result })
                if stmts.is_empty() && self.is_empty_unit_branch(unit, result)
        )
    }

    fn is_pure_prelude_value(&self, unit: &IirUnit, id: IirId, depth: usize) -> bool {
        if depth > 6 {
            return false;
        }
        let id = self.unwrap_transparent_expr(unit, id);
        match unit.inst_view(id) {
            Some(
                IirInstView::Unit
                | IirInstView::LitBool(_)
                | IirInstView::LitChar(_)
                | IirInstView::LitF16(_)
                | IirInstView::LitBf16(_)
                | IirInstView::LitF32(_)
                | IirInstView::LitF64(_)
                | IirInstView::LitI64(_)
                | IirInstView::LitU64(_)
                | IirInstView::LitStr(_)
                | IirInstView::LitSym(_)
                | IirInstView::LitConstTerm(_)
                | IirInstView::Local(_)
                | IirInstView::FnRef { .. }
                | IirInstView::StaticAddr(_)
                | IirInstView::OptionalAbsent,
            ) => true,
            Some(IirInstView::OptionalPresent(inner))
            | Some(IirInstView::UnaryConv { operand: inner, .. }) => {
                self.is_pure_prelude_value(unit, inner, depth + 1)
            }
            _ => false,
        }
    }

    fn extract_matched_str_if_item(
        &self,
        ctx: &FnEmitCtx<'_>,
        stmt: IirId,
    ) -> Option<MatchedStrIfItem> {
        let mut prelude_stmts = Vec::new();
        let mut local_consts = FxHashMap::default();
        self.extract_matched_str_if_item_rec(ctx, stmt, &mut prelude_stmts, &mut local_consts, 0)
    }

    fn extract_matched_str_if_item_rec(
        &self,
        ctx: &FnEmitCtx<'_>,
        stmt: IirId,
        prelude_stmts: &mut Vec<IirId>,
        local_consts: &mut FxHashMap<LocalIdx, Vec<u8>>,
        depth: usize,
    ) -> Option<MatchedStrIfItem> {
        if depth > 8 {
            return None;
        }
        let unit = ctx.unit;
        let id = self.unwrap_transparent_expr(unit, stmt);
        if let Some(IirInstView::Block { ref stmts, result }) = unit.inst_view(id) {
            let mut items: Vec<IirId> = stmts
                .iter()
                .copied()
                .filter(|&s| !self.is_empty_unit_branch(unit, s))
                .collect();
            if !self.is_empty_unit_branch(unit, result) {
                items.push(result);
            }
            let last = items.pop()?;
            for s in items {
                let su = self.unwrap_transparent_expr(unit, s);
                match unit.inst_view(su)? {
                    IirInstView::Let { binding, value }
                        if self.is_pure_prelude_value(unit, value, 0) =>
                    {
                        if let Some(bytes) =
                            self.extract_str_const_bytes(ctx, value, Some(local_consts), 0)
                        {
                            local_consts.insert(binding, bytes);
                        }
                        prelude_stmts.push(su);
                    }
                    IirInstView::LetPattern {
                        pattern,
                        value,
                        guard,
                        otherwise,
                        drop_wilds,
                    } if !guard.is_some()
                        && !otherwise.is_some()
                        && !drop_wilds
                        && self.is_pure_prelude_value(unit, value, 0) =>
                    {
                        if let PatView::Binding { local, inner } = unit.patterns.view(pattern)
                            && (!inner.is_some()
                                || matches!(unit.patterns.view(inner), PatView::Wild))
                            && let Some(bytes) =
                                self.extract_str_const_bytes(ctx, value, Some(local_consts), 0)
                        {
                            local_consts.insert(local, bytes);
                        }
                        prelude_stmts.push(su);
                    }
                    _ if self.is_pure_prelude_value(unit, su, 0) => {}
                    _ => return None,
                }
            }
            return self.extract_matched_str_if_item_rec(
                ctx,
                last,
                prelude_stmts,
                local_consts,
                depth + 1,
            );
        }

        let IirInstView::If {
            cond,
            then_br,
            else_br,
        } = unit.inst_view(id)?
        else {
            return None;
        };
        if !self.is_empty_unit_branch(unit, else_br) {
            return None;
        }

        // Expect `not matched and key_s == "lit"` (either `And` or short-circuit `If`).
        let cond = self.unwrap_transparent_expr(unit, cond);
        let (lhs, rhs) = match unit.inst_view(cond)? {
            IirInstView::And(l, r) => (l, r),
            IirInstView::If {
                cond: ic,
                then_br: it,
                else_br: ie,
            } if matches!(
                unit.inst_view(self.unwrap_transparent_expr(unit, ie)),
                Some(IirInstView::LitBool(false))
                    | Some(IirInstView::LitConstTerm(TermId::VAL_FALSE))
            ) =>
            {
                (ic, it)
            }
            _ => return None,
        };
        let lhs = self.unwrap_transparent_expr(unit, lhs);
        let IirInstView::Not(not_inner) = unit.inst_view(lhs)? else {
            return None;
        };
        let IirInstView::Local(matched_local) =
            unit.inst_view(self.unwrap_transparent_expr(unit, not_inner))?
        else {
            return None;
        };
        if matched_local.index() >= unit.locals.len()
            || unwrap_value_term(self.fcu, unit.locals[matched_local.index()].ty.core)
                != TermId::BOOL
        {
            return None;
        }

        let (key_local, lit_bytes) = self.extract_local_str_eq_lit(ctx, rhs, Some(local_consts))?;

        // Issue 0170: Reject lifting whenever `matched_local` escapes by address or is captured
        // anywhere in the unit (prior `matched.ref`, composite `RefBox { p: matched.ref }`,
        // closure capture, or effect handler mutation), and when `key_local` escapes with non-empty
        // prelude statements.
        if self.unit_local_may_escape_or_be_captured(unit, matched_local) {
            return None;
        }
        if !prelude_stmts.is_empty() && self.unit_local_may_escape_or_be_captured(unit, key_local) {
            return None;
        }
        for &ps in prelude_stmts.iter() {
            if self.subtree_assigns_local(unit, ps, matched_local)
                || self.subtree_assigns_local(unit, ps, key_local)
            {
                return None;
            }
        }

        // Verify `then_br` unconditionally sets `matched = true` first and never reassigns
        // `matched` (so skipping subsequent `if not matched` items is 100% semantically exact).
        if !self.then_branch_sets_matched_true_once(unit, then_br, matched_local) {
            return None;
        }

        Some(MatchedStrIfItem {
            matched_local,
            key_local,
            lit_bytes,
            prelude_stmts: prelude_stmts.clone(),
            then_br,
        })
    }

    fn then_branch_sets_matched_true_once(
        &self,
        unit: &IirUnit,
        then_br: IirId,
        matched_local: LocalIdx,
    ) -> bool {
        // Peel transparent wrappers AND `CleanupScope` (keeping the full `then_br` intact when emitting).
        let mut unwrapped = then_br;
        for _ in 0..8 {
            unwrapped = self.unwrap_transparent_expr(unit, unwrapped);
            if let Some(IirInstView::CleanupScope { body, .. }) = unit.inst_view(unwrapped) {
                unwrapped = body;
            } else {
                break;
            }
        }
        let first_stmt = match unit.inst_view(unwrapped) {
            Some(IirInstView::Block { ref stmts, result }) => {
                if let Some(&s0) = stmts.first() {
                    // Check none of the remaining statements or result assign `matched_local`.
                    for &s in &stmts[1..] {
                        if self.subtree_assigns_local(unit, s, matched_local) {
                            return false;
                        }
                    }
                    if result.is_some() && self.subtree_assigns_local(unit, result, matched_local) {
                        return false;
                    }
                    s0
                } else {
                    result
                }
            }
            _ => unwrapped,
        };
        let first_stmt = self.unwrap_transparent_expr(unit, first_stmt);
        match unit.inst_view(first_stmt) {
            Some(IirInstView::AssignLocal { root, value }) if root == matched_local => {
                matches!(
                    unit.inst_view(self.unwrap_transparent_expr(unit, value)),
                    Some(IirInstView::LitBool(true))
                        | Some(IirInstView::LitConstTerm(TermId::VAL_TRUE))
                )
            }
            _ => false,
        }
    }

    fn subtree_assigns_local(&self, unit: &IirUnit, root: IirId, target: LocalIdx) -> bool {
        let mut mutated = FxHashSet::default();
        super::scan_loop_emit::collect_mutated_locals_in_subtree_pub(unit, root, &mut mutated);
        mutated.contains(&target)
    }

    /// Exhaustive whole-unit escape & capture check (Issue 0170): scans EVERY instruction in
    /// `unit.ops` flatly (impossible to miss any wrapper variant!) and returns `true` if `target`
    /// has its address taken through any projection chain, is captured by any `Closure`, or is
    /// mutated inside any `EffectHandle` handler arm.
    pub(super) fn unit_local_may_escape_or_be_captured(
        &self,
        unit: &IirUnit,
        target: LocalIdx,
    ) -> bool {
        for idx in 0..unit.ops.len() {
            let Some(view) = unit.inst_view(IirId::from_usize(idx)) else {
                continue;
            };
            match view {
                IirInstView::AddressOf(mut inner) => {
                    for _ in 0..16 {
                        match unit.inst_view(inner) {
                            Some(IirInstView::Local(l)) => {
                                if l == target {
                                    return true;
                                }
                                break;
                            }
                            Some(
                                IirInstView::Field { value: next, .. }
                                | IirInstView::AnonField { value: next, .. }
                                | IirInstView::PtrField { pointer: next, .. }
                                | IirInstView::PtrAnonField { pointer: next, .. }
                                | IirInstView::PtrElem { pointer: next, .. }
                                | IirInstView::UnsafeScope(next)
                                | IirInstView::CleanupScope { body: next, .. }
                                | IirInstView::Block { result: next, .. },
                            ) => {
                                inner = next;
                            }
                            _ => break,
                        }
                    }
                }
                IirInstView::Closure { body, captures, .. } => {
                    if captures.iter().any(|c| {
                        c.binding == target
                            || matches!(unit.inst_view(c.initializer), Some(IirInstView::Local(l)) if l == target)
                    }) || self.subtree_assigns_local(unit, body, target)
                    {
                        return true;
                    }
                }
                IirInstView::EffectHandle { handlers, .. } => {
                    for h in &handlers {
                        for arm in &h.arms {
                            if self.subtree_assigns_local(unit, arm.body, target)
                                || self.subtree_assigns_local(unit, arm.guard, target)
                            {
                                return true;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        false
    }
}

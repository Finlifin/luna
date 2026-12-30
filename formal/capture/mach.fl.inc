-- Private to the instrumented driver. Option words use zero for absence and
-- widen present values before adding one, preserving even a full u32 payload.
fn neo_mach_word(word: ?u32) -> u64 {
    let value? = word else { return 0u64; }
    value.as(u64) + 1u64
}

fn neo_mach(f: *MachFunc, arch: u8) {
    let cc = f.call_conv.* match {
        .flurry_fast => 0u8,
        .cold_cc => 1u8,
        .sysv64 => 2u8,
        .win64 => 3u8,
        .c_abi => 4u8,
    }
    let root = if f.spl_root.* is node? do { neo_mach_word(node.raw_u32()) } else { 0u64 }
    std.fmt.eprintln(
        "NEO m.header {} {} {} {} {} {} {} {} {}",
        arch, f.name.*.raw_u32(), cc, neo_mach_word(f.budget.*.certified_max_bytes),
        f.ssa_valid.*.select(1u8, 0u8), f.epoch.*, root, f.undo_boundary.depth.*, f.undo_log.len(),
    );
    std.fmt.eprintln(
        "NEO m.columns {} {} {} {} {} {} {}",
        f.inst_count(), f.operands.len(), f.vreg_classes.len(), f.vreg_def_inst.len(),
        f.vreg_remat_const.len(), f.vreg_orig_alias.len(), f.vreg_assigned.len(),
    );
    std.fmt.eprintln(
        "NEO m.cfg {} {} {} {} {} {} {}",
        f.blocks.len(), f.block_insts.len(), f.block_params.len(), f.block_succs.len(),
        f.block_preds.len(), f.edge_args.len(), f.spl_nodes.len(),
    );
    std.fmt.eprintln(
        "NEO m.storage {} {} {} {}",
        f.imm64_pool.len(), f.spill_slots.len(), f.edits.len(), f.edge_copies.len(),
    );

    for i in 0usize..f.inst_count() {
        let row = f.inst_row(MachInstId.from_index(i).unwrap()).unwrap();
        std.fmt.eprintln(
            "NEO m.hot {} {} {} {} {} {} {}", i,
            row.opcode, row.flags'bitvec.as(u16), row.sched_class, row.mem_chain,
            row.operands.start(), row.operands.len(),
        );
    }
    for i in 0usize..f.operands.len() {
        let op = f.operands.get(i).unwrap();
        std.fmt.eprintln(
            "NEO m.operand {} {} {} {} {} {}", i,
            op.role'bitvec.as(u8), op.reg_class'bitvec.as(u8), op.payload, op.aux_u8, op.flags,
        );
    }
    for i in 0usize..f.vreg_classes.len() {
        let cls = f.vreg_classes.get(i).unwrap();
        std.fmt.eprintln("NEO m.class {} {}", i, cls'bitvec.as(u8));
    }
    for i in 0usize..f.vreg_def_inst.len() {
        let n = if f.vreg_def_inst.get(i).unwrap() is inst? do {
            neo_mach_word(inst.raw_u32())
        } else { 0u64 }
        std.fmt.eprintln("NEO m.def {} {}", i, n);
    }
    for i in 0usize..f.vreg_remat_const.len() {
        std.fmt.eprintln("NEO m.remat {} {}", i, neo_mach_word(f.vreg_remat_const.get(i).unwrap()));
    }
    for i in 0usize..f.vreg_orig_alias.len() {
        let n = if f.vreg_orig_alias.get(i).unwrap() is reg? do {
            neo_mach_word(reg.raw_u32())
        } else { 0u64 }
        std.fmt.eprintln("NEO m.alias {} {}", i, n);
    }
    for i in 0usize..f.vreg_assigned.len() {
        let n = if f.vreg_assigned.get(i).unwrap() is loc? do {
            neo_mach_word(loc.raw_u32())
        } else { 0u64 }
        std.fmt.eprintln("NEO m.assigned {} {}", i, n);
    }
    for i in 0usize..f.blocks.len() {
        let b = f.blocks.get(i).unwrap();
        std.fmt.eprintln(
            "NEO m.block {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {}", i,
            b.insts.start(), b.insts.len(), b.params.start(), b.params.len(),
            b.succs.start(), b.succs.len(), b.preds.start(), b.preds.len(),
            b.edge_args.start(), b.edge_args.len(), b.exec_weight, b.loop_depth,
            b.is_cold.select(1u8, 0u8), b.is_loop_header.select(1u8, 0u8), b.align_bytes,
        );
    }
    for i in 0usize..f.block_insts.len() {
        std.fmt.eprintln("NEO m.inst {} {}", i, f.block_insts.get(i).unwrap().raw_u32());
    }
    for i in 0usize..f.block_params.len() {
        std.fmt.eprintln("NEO m.param {} {}", i, f.block_params.get(i).unwrap().raw_u32());
    }
    for i in 0usize..f.block_succs.len() {
        std.fmt.eprintln("NEO m.succ {} {}", i, f.block_succs.get(i).unwrap().raw_u32());
    }
    for i in 0usize..f.block_preds.len() {
        std.fmt.eprintln("NEO m.pred {} {}", i, f.block_preds.get(i).unwrap().raw_u32());
    }
    for i in 0usize..f.edge_args.len() {
        std.fmt.eprintln("NEO m.arg {} {}", i, f.edge_args.get(i).unwrap().raw_u32());
    }
    for i in 0usize..f.spl_nodes.len() {
        let node = f.spl_nodes.get(i).unwrap();
        node match {
            .leaf_block(b) => std.fmt.eprintln("NEO m.spl {} 0 {}", i, b.raw_u32()),
            .break_edge(b) => std.fmt.eprintln("NEO m.spl {} 1 {}", i, b.raw_u32()),
            .continue_edge(b) => std.fmt.eprintln("NEO m.spl {} 2 {}", i, b.raw_u32()),
            .seq_pair { first, second } =>
                std.fmt.eprintln("NEO m.spl {} 3 {} {}", i, first.raw_u32(), second.raw_u32()),
            .gamma_branch { header, then_node, else_node, merge } => {
                let n = if merge is b? do { neo_mach_word(b.raw_u32()) } else { 0u64 }
                std.fmt.eprintln(
                    "NEO m.spl {} 4 {} {} {} {}", i,
                    header.raw_u32(), then_node.raw_u32(), else_node.raw_u32(), n,
                );
            },
            .theta_loop { header, body, exit, trip_hint } =>
                std.fmt.eprintln(
                    "NEO m.spl {} 5 {} {} {} {}", i,
                    header.raw_u32(), body.raw_u32(), exit.raw_u32(), trip_hint,
                ),
            .early_exit { block, is_error_ret } =>
                std.fmt.eprintln("NEO m.spl {} 6 {} {}", i, block.raw_u32(), is_error_ret.select(1u8, 0u8)),
        }
    }
    for i in 0usize..f.imm64_pool.len() {
        std.fmt.eprintln("NEO m.imm {} {}", i, f.imm64_pool.get(i).unwrap());
    }
    for i in 0usize..f.spill_slots.len() {
        let slot = f.spill_slots.get(i).unwrap();
        let kind = slot.kind match {
            .local_var => 0u8,
            .spill => 1u8,
            .osdc_drop_node => 2u8,
            .osdc_drop_frame => 3u8,
            .callee_save => 4u8,
            .outgoing_arg => 5u8,
            .parmov_scratch => 6u8,
        }
        std.fmt.eprintln(
            "NEO m.slot {} {} {} {} {} {} {} {} {}", i,
            slot.size_bytes, slot.align_bytes, kind, slot.discard_if_unused.select(1u8, 0u8),
            slot.hot_group, slot.frame_offset()'bitvec.as(u32), slot.live_start, slot.live_end,
        );
    }
    for i in 0usize..f.edits.len() {
        let edit = f.edits.get(i).unwrap();
        std.fmt.eprintln(
            "NEO m.edit {} {} {} {} {} {} {}", i,
            edit.block.raw_u32(), edit.pos_in_block, edit.before_inst.select(1u8, 0u8),
            edit.src.raw_u32(), edit.dst.raw_u32(), edit.reg_class'bitvec.as(u8),
        );
    }
    for i in 0usize..f.edge_copies.len() {
        let copy = f.edge_copies.get(i).unwrap();
        std.fmt.eprintln(
            "NEO m.copy {} {} {} {} {} {} {}", i,
            copy.from_block.raw_u32(), copy.to_block.raw_u32(), copy.succ_pos,
            copy.src.raw_u32(), copy.dst.raw_u32(), copy.reg_class'bitvec.as(u8),
        );
    }
}

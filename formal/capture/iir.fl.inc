
-- Capture the committed IirUnit before code generation. A physical key is
-- attached to its instruction, except for the unit's own unbound key.
fn neo_iir_physical(site: ?luna_iir.IirInstId, key: luna_iir.PhysicalCodegenKey) {
    let loc = if site is id? do { id.raw_u32() } else { u32.MAX }
    let env = key.env_abi_kind match {
        .empty_env => 0u32,
        .pointer_slots => 1u32,
        .value_slots => 2u32,
    }
    std.fmt.eprintln("NEO i.physical {} {} {}", loc, key.decl.raw_u32(), env);
    let abi = key.erased_abi_args.bytes;
    let dispatch = key.dispatch_hash.bytes;
    for i in 0usize..abi.len() {
        std.fmt.eprintln("NEO i.digest {} {} {} {}", loc, i, abi[i].*, dispatch[i].*);
    }
}

fn neo_iir(f: *IirUnit) {
    let root = if f.root.* is id? do { id.raw_u32() } else { u32.MAX }
    let simd = if f.simd_storage.* is id? do { id.raw_u32() } else { u32.MAX }
    let spawn = if f.async_spawn_task.* is id? do { id.raw_u32() } else { u32.MAX }
    std.fmt.eprintln(
        "NEO i.header {} {} {} {} {} {} {} {}",
        f.owner_pkg.*.raw_u16(),
        f.owner_module.*.raw_u32(),
        f.symbol.*.raw_u32(),
        root,
        simd,
        spawn,
        f.unsafe_function.*.select(1u32, 0u32),
        f.non_direct_effect_verified.*.select(1u32, 0u32),
    );
    let key = f.key.*;
    std.fmt.eprintln(
        "NEO i.mono {} {} {} {}",
        key.decl.raw_u32(),
        key.env_shape.raw_u32(),
        key.type_args.len(),
        key.receiver.is_some().select(1u32, 0u32),
    );
    if key.receiver is r? do {
        std.fmt.eprintln("NEO i.receiver {} {} {}", r.iface.raw_u32(), r.subject.core.raw_u32(), r.subject.env.raw_u32());
    }
    neo_iir_physical(null, f.physical_key.*);
    std.fmt.eprintln(
        "NEO i.signature {} {} {} {} {} {}",
        f.return_ty.*.term().raw_u32(),
        f.return_env.*.raw_u32(),
        f.error_row.*.term().raw_u32(),
        f.error_row_env.*.raw_u32(),
        f.effect_row.*.term().raw_u32(),
        f.effect_row_env.*.raw_u32(),
    );
    let link = f.link_attrs.*;
    let cc = link.call_conv match {
        .flurry_fast => 0u32,
        .c_abi => 1u32,
        .system_abi => 2u32,
        .stdcall => 3u32,
        .win64 => 4u32,
        .sysv64 => 5u32,
        .cold_cc => 6u32,
    }
    std.fmt.eprintln(
        "NEO i.link {} {} {} {} {} {} {}",
        cc,
        link.is_cold.select(1u32, 0u32),
        link.no_mangle.select(1u32, 0u32),
        link.export_c.select(1u32, 0u32),
        link.is_test.select(1u32, 0u32),
        link.is_variadic.select(1u32, 0u32),
        link.is_weak.select(1u32, 0u32),
    );
    let b = f.behavior.*;
    std.fmt.eprintln(
        "NEO i.behavior {} {} {} {} {} {} {}",
        b.terminates.select(1u32, 0u32),
        b.no_trap_or_unwind.select(1u32, 0u32),
        b.no_free.select(1u32, 0u32),
        b.no_sync.select(1u32, 0u32),
        b.readonly_mem.select(1u32, 0u32),
        b.readnone_mem.select(1u32, 0u32),
        b.has_capturing_effect.select(1u32, 0u32),
    );
    -- Lengths of the runtime, drop, pattern and verification side tables.
    std.fmt.eprintln(
        "NEO i.pending {} {} {} {} {} {} {} {} {} {}",
        f.env_params.len(),
        f.deliveries.len(),
        f.pattern_count(),
        f.instance_drops.len(),
        f.drop_types.len(),
        f.match_leaf_drops.len(),
        f.match_leaf_words.len(),
        f.switch_tag_calls.len(),
        f.switch_tag_env_insts.len(),
        f.callsite_behaviors.len(),
    );
    let extra = f.extra_slice();
    std.fmt.eprintln(
        "NEO i.count {} {} {} {} {} {} {} {} {} {}",
        f.inst_count(),
        extra.len(),
        f.locals.len(),
        f.params.len(),
        f.local_is_copy.len(),
        f.nominals.len(),
        f.statics.len(),
        f.c_barriers.len(),
        f.cold_calls.len(),
        f.callees.len(),
    );
    for i in 0usize..f.inst_count() {
        let id = luna_iir.IirInstId.from_index(i).unwrap();
        let span = f.span_of(id).unwrap();
        std.fmt.eprintln(
            "NEO i.hot {} {} {} {} {} {} {}",
            i,
            f.op_of(id).unwrap().code(),
            f.raw_data_of(id).unwrap(),
            f.ty_of(id).unwrap().term().raw_u32(),
            f.env_of(id).unwrap().raw_u32(),
            span.rel_start(),
            span.rel_len(),
        );
        if f.callee_for(id) is callee? do {
            neo_iir_physical(id, callee);
        }
    }
    for i in 0usize..extra.len() {
        std.fmt.eprintln("NEO i.extra {} {}", i, extra[i].*);
    }
    for i in 0usize..f.locals.len() {
        let local = f.locals.get(i).unwrap();
        std.fmt.eprintln("NEO i.local {} {} {}", i, local.core.raw_u32(), local.env.raw_u32());
    }
    for i in 0usize..f.params.len() {
        let param = f.params.get(i).unwrap();
        let local = if param.local is slot? do { slot.raw_u32() } else { u32.MAX }
        std.fmt.eprintln(
            "NEO i.param {} {} {} {} {} {}",
            i,
            local,
            param.ty.term().raw_u32(),
            param.env.raw_u32(),
            param.by_move.select(1u32, 0u32),
            param.ptr_attrs'bitvec.as(u32),
        );
    }
    for i in 0usize..f.local_is_copy.len() {
        std.fmt.eprintln("NEO i.copy {} {}", i, f.local_is_copy.get(i).unwrap().select(1u32, 0u32));
    }
    for i in 0usize..f.nominals.len() {
        std.fmt.eprintln("NEO i.nominal {} {}", i, f.nominals.get(i).unwrap().raw_u32());
    }
    for i in 0usize..f.statics.len() {
        std.fmt.eprintln("NEO i.static {} {}", i, f.statics.get(i).unwrap().raw_u32());
    }
    for i in 0usize..f.c_barriers.len() {
        std.fmt.eprintln("NEO i.barrier {} {}", i, f.c_barriers.get(i).unwrap().raw_u32());
    }
    for i in 0usize..f.cold_calls.len() {
        std.fmt.eprintln("NEO i.cold {} {}", i, f.cold_calls.get(i).unwrap().raw_u32());
    }
    for i in 0usize..f.env_params.len() {
        let e = f.env_params.get(i).unwrap();
        std.fmt.eprintln(
            "NEO i.env {} {} {} {} {}",
            i, e.local.raw_u32(), e.hole_index, e.by_pointer.select(1u32, 0u32), e.ty.raw_u32(),
        );
    }
    for i in 0usize..f.deliveries.len() {
        let d = f.deliveries.get(i).unwrap();
        let h = d.target_hole;
        d.source match {
            .omitted_default_global => std.fmt.eprintln("NEO i.delivery {} {} 0 0 0", i, h),
            .from_env_param(j) => std.fmt.eprintln("NEO i.delivery {} {} 1 {} 0", i, h, j),
            .from_local_addr(j) => std.fmt.eprintln("NEO i.delivery {} {} 2 {} 0", i, h, j),
            .from_local_value(j) => std.fmt.eprintln("NEO i.delivery {} {} 3 {} 0", i, h, j),
            .from_local_field { local, field } =>
                std.fmt.eprintln("NEO i.delivery {} {} 4 {} {}", i, h, local, field),
            .from_global_static(g) => std.fmt.eprintln("NEO i.delivery {} {} 5 {} 0", i, h, g.raw_u32()),
            .from_global_val(g) => std.fmt.eprintln("NEO i.delivery {} {} 6 {} 0", i, h, g.raw_u32()),
        }
    }
    for i in 0usize..f.match_leaf_words.len() {
        std.fmt.eprintln("NEO i.word {} {}", i, f.match_leaf_words.get(i).unwrap());
    }
    for i in 0usize..f.match_leaf_drops.len() {
        let d = f.match_leaf_drops.get(i).unwrap();
        std.fmt.eprintln(
            "NEO i.leaf {} {} {} {} {} {} {} {}",
            i, d.leaf_body.raw_u32(), d.scrutinee.raw_u32(), d.consumes_whole.select(1u32, 0u32),
            d.consumed_fields.start(), d.consumed_fields.len(), d.bound_locals.start(), d.bound_locals.len(),
        );
    }
    for i in 0usize..f.drop_types.len() {
        let ty = f.drop_types.get(i).unwrap();
        std.fmt.eprintln("NEO i.type {} {} {}", i, ty.core.raw_u32(), ty.env.raw_u32());
    }
    for i in 0usize..f.instance_drops.len() {
        let d = f.instance_drops.get(i).unwrap();
        let site = if d.instruction is id? do { id.raw_u32() } else { u32.MAX }
        std.fmt.eprintln(
            "NEO i.drop {} {} {} {} {} {} {} {}",
            i, site, d.method.raw_u32(), d.subject.core.raw_u32(), d.subject.env.raw_u32(),
            d.type_args.start(), d.type_args.len(), d.projected.select(1u32, 0u32),
        );
    }
    for i in 0usize..f.switch_tag_env_insts.len() {
        std.fmt.eprintln("NEO i.carried {} {}", i, f.switch_tag_env_insts.get(i).unwrap().raw_u32());
    }
    for i in 0usize..f.switch_tag_calls.len() {
        let v = f.switch_tag_calls.get(i).unwrap();
        let site = if v.switch_inst is id? do { id.raw_u32() } else { u32.MAX }
        std.fmt.eprintln(
            "NEO i.view {} {} {} {} {} {} {} {} {}",
            i, site, v.decision_idx, v.method.raw_u32(), v.iface.raw_u32(), v.is_default.select(1u32, 0u32),
            v.subject.core.raw_u32(), v.subject.env.raw_u32(), v.tag_term.raw_u32(),
        );
        std.fmt.eprintln(
            "NEO i.viewArgs {} {} {} {} {} {}",
            i, v.type_args.start(), v.type_args.len(), v.carried_insts.start(), v.carried_insts.len(),
            v.callee.is_some().select(1u32, 0u32),
        );
        if v.callee is callee? do {
            neo_iir_physical(v.switch_inst, callee);
        }
    }
    for i in 0usize..f.callsite_behaviors.len() {
        std.fmt.eprintln("NEO i.call {} {}", i, f.callsite_behaviors.get(i).unwrap());
    }
}

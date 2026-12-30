-- The capture overlay exposes the private arg_types column on FlowGraph.
-- Preserve even dead rows, unused extra words and holes in the type table.
fn neo_flow(f: *FlowGraph) {
    let root = if f.root_region.* is r? do { r.raw_u32() } else { u32.MAX }
    let sret = if f.sret_param.* is sp? do { sp.raw_u32() } else { u32.MAX }
    std.fmt.eprintln(
        "NEO f.header {} {} {} {} {} {}",
        f.symbol.*.raw_u32(), f.epoch.*, root, sret, f.sret_bytes.*, f.tx_depth(),
    );
    std.fmt.eprintln(
        "NEO f.lengths {} {} {} {} {} {}",
        f.node_count(), f.region_count(), f.extra_len(), f.env_column_len(),
        f.arg_types.len(), f.state_chain_count(),
    );

    -- The Flow model uses the erased ABI digest from the IIR physical key.
    let key = f.physical_key.*;
    let bytes = key.erased_abi_args.bytes;
    for i in 0usize..16usize {
        std.fmt.eprintln("NEO f.key {} {}", i, bytes[i].*);
    }
    for i in 0usize..f.node_count() {
        let id = luna_flow_ir.FlowNodeId.from_index(i).unwrap();
        let h = f.hot_row(id).unwrap();
        let c = f.cold_row(id).unwrap();
        let origin = if c.origin_inst is inst? do { inst.raw_u32() } else { u32.MAX }
        let dialect = if c.dialect_op is op? do { op.raw_u32() } else { u32.MAX }
        std.fmt.eprintln(
            "NEO f.hot {} {} {} {} {} {}",
            i, h.op.code(), h.flags.to_u16(), h.region.raw_u32(), h.result_ty.term().raw_u32(), h.data,
        );
        std.fmt.eprintln(
            "NEO f.cold {} {} {} {} {} {}",
            i, c.span.rel_start(), c.span.rel_len(), origin, dialect, c.proof_tag,
        );
    }
    for i in 0usize..f.region_count() {
        let id = luna_flow_ir.FlowRegionId.from_index(i).unwrap();
        let r = f.region_row(id).unwrap();
        let owner = if r.owner_node is node? do { node.raw_u32() } else { u32.MAX }
        let parent = if r.parent is p? do { p.raw_u32() } else { u32.MAX }
        let kind = r.kind match {
            .seq => 0u8,
            .gamma => 1u8,
            .theta => 2u8,
            .fn_region => 3u8,
            .handle => 4u8,
        }
        std.fmt.eprintln(
            "NEO f.region {} {} {} {} {}",
            i, kind, luna_flow_ir.purity_rank(r.purity_bound), owner, parent,
        );
        std.fmt.eprintln(
            "NEO f.values {} {} {} {} {}",
            i, r.args.start(), r.args.len(), r.results.start(), r.results.len(),
        );
        std.fmt.eprintln(
            "NEO f.state {} {} {} {} {} {} {}",
            i, r.state_in.start(), r.state_in.len(), r.state_out.start(), r.state_out.len(),
            r.nodes.start(), r.nodes.len(),
        );
    }
    for i in 0usize..f.extra_len() {
        std.fmt.eprintln("NEO f.extra {} {}", i, f.extra_word(i).unwrap());
    }
    for i in 0usize..f.env_column_len() {
        let id = luna_flow_ir.FlowNodeId.from_index(i).unwrap();
        std.fmt.eprintln("NEO f.env {} {}", i, f.env_of(id).unwrap().raw_u32());
    }
    for i in 0usize..f.arg_types.len() {
        let ty = f.arg_types.get(i).unwrap();
        let raw = if ty is t? do { t.term().raw_u32() } else { u32.MAX }
        std.fmt.eprintln("NEO f.arg {} {}", i, raw);
    }
    for i in 0usize..f.state_chain_count() {
        let id = luna_flow_ir.StateChainId.from_index(i).unwrap();
        let chain = f.state_chain_kind(id).unwrap();
        chain match {
            .system_io => std.fmt.eprintln("NEO f.chain {} 0 0", i),
            .volatile_mmio => std.fmt.eprintln("NEO f.chain {} 1 0", i),
            .mem_disjoint(n) => std.fmt.eprintln("NEO f.chain {} 2 {}", i, n),
            .effect_token(n) => std.fmt.eprintln("NEO f.chain {} 3 {}", i, n),
            .unwind_drop_state => std.fmt.eprintln("NEO f.chain {} 4 0", i),
        }
    }
}

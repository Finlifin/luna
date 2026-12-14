//! Mechanical pure BitVec region extraction and verified `bitvec_opt` LLVM lowering.
//!
//! Bridges verified `IirUnit` BitVec algebra expressions (`BitConcat`, `BitSlice`,
//! `And`, `Or`, `Not`, `BitEq`, widening `UnaryConv` `.as(uM)`, and multi-output
//! pure BitVec tuples) into [`bitvec_opt::synthesize_mechanical_with_budget`] and
//! [`bitvec_opt::synthesize_multi_output_mechanical`]:
//! - Extracts finite acyclic pure BitVec DAGs while strictly preserving left-to-right
//!   leaf evaluation order, side effects, dynamic bounds checks, and memory versions.
//! - Shares `InputIdentity` across references to provably single-def, non-mutated,
//!   non-address-taken locals so idioms like `xor`, `bswap`, `rotr`/`rotl`, and
//!   cross-output CSE are recognized mechanically.
//! - Emits formally SAT-verified [`bitvec_opt::TargetProgram`]s directly via
//!   [`LlvmBuilderSink`], falling back seamlessly to standard `emit_inst` whenever
//!   SAT returns `Unknown(Budget)`, target features are disabled, or no cheaper
//!   verified candidate exists.

use std::collections::BTreeMap;

use bitvec_opt::{
    BehaviorBoundary, BitValue, Budget, ChosenImplementation, CostModel, DomainConstraint,
    InputIdentity, MultiOutputRegion, Node, NodeId, OutputKind, Region, TargetOp, TargetProfile,
    TargetProgram, synthesize_mechanical_with_budget, synthesize_multi_output_mechanical,
};
use rustc_hash::{FxHashMap, FxHashSet};

use super::*;

/// Policy controlling mechanical `bitvec_opt` & SIMD byte-scan lowering during `IirToLlvmEmitter` codegen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitVecOptConfig {
    /// Master switch (default `true`).
    pub enabled: bool,
    /// Enable mechanical `<16 x i8>` SIMD first-event scan & bounded-history automaton lifting (default `true`).
    pub enable_scan_simd: bool,
    /// Optional explicit target profile override (default: inferred from `Fcu` arch & features).
    pub profile_override: Option<TargetProfile>,
    /// Optional explicit SAT verification budget override (default: bounded mechanical budget).
    pub budget_override: Option<Budget>,
}

impl Default for BitVecOptConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            enable_scan_simd: true,
            profile_override: None,
            budget_override: None,
        }
    }
}

impl BitVecOptConfig {
    /// Deterministic default bounded SAT budget for mechanical compile-time verification.
    pub const DEFAULT_MECHANICAL_BUDGET: Budget = Budget {
        max_steps: 16_384,
        steps_used: 0,
        max_conflicts: 1024,
        conflicts_used: 0,
    };

    /// Returns a config that forces immediate SAT `Unknown(Budget)` fallback (for testing).
    pub const fn exhausted_budget() -> Self {
        Self {
            enabled: true,
            enable_scan_simd: true,
            profile_override: None,
            budget_override: Some(Budget {
                max_steps: 0,
                steps_used: 0,
                max_conflicts: 0,
                conflicts_used: 0,
            }),
        }
    }

    /// Returns a config pinned to [`TargetProfile::Generic`] (disabling target-specific
    /// `bswap`/`rotr`/`andn`/`orn` and SIMD scan lowering).
    pub const fn generic_target() -> Self {
        Self {
            enabled: true,
            enable_scan_simd: false,
            profile_override: Some(TargetProfile::Generic),
            budget_override: None,
        }
    }

    /// Returns a config with scalar BitVec optimization enabled and SIMD byte-scan lifting disabled.
    pub const fn without_scan_simd() -> Self {
        Self {
            enabled: true,
            enable_scan_simd: false,
            profile_override: None,
            budget_override: None,
        }
    }
}

/// Immutable single-assignment local metadata for a single `IirUnit`.
#[derive(Clone, Debug, Default)]
pub(super) struct ImmutableLocalInfo {
    /// Locals that are never mutated, never address-taken, never dropped-in-place, and
    /// bound by at most one `Let`.
    pub(super) immutable: FxHashSet<LocalIdx>,
    /// Single `Let { binding, value }` RHS for immutable locals whose initializer is a small
    /// strictly pure BitVec expression (no calls, no memory loads, no side effects).
    pub(super) pure_defs: FxHashMap<LocalIdx, IirId>,
}

/// Computes immutable locals and small pure BitVec `let` definitions in `unit`.
///
/// Such locals have a single immutable value throughout any pure BitVec expression region,
/// allowing multiple loads of the same local to share a single [`InputIdentity`] and allowing
/// tiny pure bindings (e.g. `let bits = w'bitvec; let lo = bits[0..8]; let hi = bits[8..16];`)
/// to be folded transparently across statements without re-evaluating any side effects.
pub(super) fn compute_immutable_locals(unit: &IirUnit) -> ImmutableLocalInfo {
    let mut disqualified: FxHashSet<LocalIdx> = FxHashSet::default();
    let mut let_counts: FxHashMap<LocalIdx, u32> = FxHashMap::default();
    let mut let_values: FxHashMap<LocalIdx, IirId> = FxHashMap::default();

    for idx in 0..unit.ops.len() {
        let Some(view) = unit.inst_view(IirId::from_usize(idx)) else {
            continue;
        };
        match view {
            IirInstView::Let { binding, value } => {
                let c = let_counts.entry(binding).or_insert(0);
                *c += 1;
                if *c == 1 {
                    let_values.insert(binding, value);
                } else {
                    disqualified.insert(binding);
                    let_values.remove(&binding);
                }
            }
            IirInstView::AssignLocal { root, .. }
            | IirInstView::AssignPlace { root, .. }
            | IirInstView::BitAssign { root, .. }
            | IirInstView::BitUpdate { root, .. } => {
                disqualified.insert(root);
            }
            IirInstView::DropCall { local, .. } | IirInstView::DropTraitObject { local, .. } => {
                disqualified.insert(local);
            }
            IirInstView::AddressOf(inner) => {
                if let Some(loc) = unwrap_root_local(unit, inner) {
                    disqualified.insert(loc);
                }
            }
            _ => {}
        }
    }

    // Disqualify mutable locals (`var` bindings).
    for (i, meta) in unit.locals.iter().enumerate() {
        let loc = LocalIdx(i as u32);
        if meta.flags.contains(body_ir::LocalFlags::MUTABLE) {
            disqualified.insert(loc);
        }
    }

    let mut immutable = FxHashSet::default();
    for i in 0..unit.locals.len() {
        let loc = LocalIdx(i as u32);
        if !disqualified.contains(&loc) {
            immutable.insert(loc);
        }
    }

    let mut pure_defs = FxHashMap::default();
    for (loc, rhs) in let_values {
        if immutable.contains(&loc) && is_tiny_pure_bitvec_expr(unit, rhs, &immutable, 6) {
            pure_defs.insert(loc, rhs);
        }
    }

    ImmutableLocalInfo {
        immutable,
        pure_defs,
    }
}

fn is_tiny_pure_bitvec_expr(
    unit: &IirUnit,
    id: IirId,
    immutable: &FxHashSet<LocalIdx>,
    budget: usize,
) -> bool {
    let mut rem = budget;
    fn walk(unit: &IirUnit, id: IirId, immutable: &FxHashSet<LocalIdx>, rem: &mut usize) -> bool {
        if *rem == 0 {
            return false;
        }
        *rem -= 1;
        let Some(view) = unit.inst_view(id) else {
            return false;
        };
        match view {
            IirInstView::Local(loc) => immutable.contains(&loc),
            IirInstView::LitU64(_) | IirInstView::LitI64(_) | IirInstView::LitConstTerm(_) => true,
            IirInstView::Not(x)
            | IirInstView::BitSlice { value: x, .. }
            | IirInstView::UnaryConv {
                op: UnaryConvOp::PrimitiveConvert | UnaryConvOp::BitConvert | UnaryConvOp::TakeBits,
                operand: x,
            } => walk(unit, x, immutable, rem),
            IirInstView::And(l, r) | IirInstView::Or(l, r) | IirInstView::BitConcat(l, r) => {
                walk(unit, l, immutable, rem) && walk(unit, r, immutable, rem)
            }
            _ => false,
        }
    }
    walk(unit, id, immutable, &mut rem)
}

fn unwrap_root_local(unit: &IirUnit, mut id: IirId) -> Option<LocalIdx> {
    for _ in 0..16 {
        match unit.inst_view(id)? {
            IirInstView::Local(loc) => return Some(loc),
            IirInstView::Field { value, .. } | IirInstView::AnonField { value, .. } => {
                id = value;
            }
            _ => return None,
        }
    }
    None
}

/// Maximum number of pure DAG nodes extracted into a single mechanical `bitvec_opt` region.
const MAX_REGION_NODES: usize = 96;

/// Extraction state mapping `IirUnit` instructions into a pure `bitvec_opt` DAG while
/// recording the exact left-to-right leaf evaluation schedule.
struct RegionExtractor<'a> {
    fcu: &'a Fcu,
    unit: &'a IirUnit,
    immutable_locals: &'a ImmutableLocalInfo,
    inputs: BTreeMap<InputIdentity, u32>,
    nodes: Vec<Node>,
    widths: Vec<u32>,
    /// Left-to-right leaf evaluation order: `(identity, iir_id, expected_bit_width)`.
    ordered_evals: Vec<(InputIdentity, IirId, u32)>,
    /// Already-interned immutable local input nodes (shared across all occurrences).
    immut_local_nodes: FxHashMap<LocalIdx, NodeId>,
    /// Cycle guard for unfolding `immutable_locals.pure_defs`.
    unfolding: FxHashSet<LocalIdx>,
    /// Number of genuine compound BitVec algebra ops extracted.
    op_count: usize,
}

impl<'a> RegionExtractor<'a> {
    fn new(fcu: &'a Fcu, unit: &'a IirUnit, immutable_locals: &'a ImmutableLocalInfo) -> Self {
        Self {
            fcu,
            unit,
            immutable_locals,
            inputs: BTreeMap::new(),
            nodes: Vec::new(),
            widths: Vec::new(),
            ordered_evals: Vec::new(),
            immut_local_nodes: FxHashMap::default(),
            unfolding: FxHashSet::default(),
            op_count: 0,
        }
    }

    fn push_node(&mut self, node: Node, width: u32) -> Option<NodeId> {
        if self.nodes.len() >= MAX_REGION_NODES {
            return None;
        }
        let id = NodeId(self.nodes.len());
        self.nodes.push(node);
        self.widths.push(width);
        Some(id)
    }

    fn bitvec_width(&self, term: TermId) -> Option<u32> {
        let eff = unwrap_value_term(self.fcu, term);
        match self.fcu.pool.view(eff) {
            TermData::Primitive(Primitive::BitVec(w)) if w > 0 && w <= 128 => Some(w),
            _ => None,
        }
    }

    fn unsigned_int_width(&self, term: TermId) -> Option<u32> {
        let eff = unwrap_value_term(self.fcu, term);
        match self.fcu.pool.view(eff) {
            TermData::Primitive(Primitive::U8) => Some(8),
            TermData::Primitive(Primitive::U16) => Some(16),
            TermData::Primitive(Primitive::U32) => Some(32),
            TermData::Primitive(Primitive::U64) => Some(64),
            TermData::Primitive(Primitive::U128) => Some(128),
            TermData::Primitive(Primitive::Usize) => Some(self.fcu.target_pointer_bits),
            TermData::Primitive(Primitive::SizedInt {
                signed: false,
                width,
            }) if (1..=128).contains(&width) => Some(u32::from(width)),
            _ => None,
        }
    }

    fn fixed_int_width(&self, term: TermId) -> Option<u32> {
        let eff = unwrap_value_term(self.fcu, term);
        match self.fcu.pool.view(eff) {
            TermData::Primitive(p) => p.fixed_integer_layout().map(|(_, w)| w),
            _ => None,
        }
    }

    /// Extracts an `IirId` whose result is a `BitVec<W>` (or an unsigned integer `uM` widened
    /// from a `BitVec<W>`, or `bool` from `BitEq`), returning `(node_id, output_kind)`.
    fn extract_root(&mut self, id: IirId) -> Option<(NodeId, OutputKind)> {
        let ty = unwrap_value_term(self.fcu, self.unit.tys[id.index()].core);
        let view = self.unit.inst_view(id)?;
        match view {
            IirInstView::BitEq(l, r) => {
                let lw = self.bitvec_width(self.unit.tys[l.index()].core)?;
                let rw = self.bitvec_width(self.unit.tys[r.index()].core)?;
                if lw != rw {
                    return None;
                }
                let ln = self.extract_bv(l, lw)?;
                let rn = self.extract_bv(r, rw)?;
                self.op_count += 1;
                let nid = self.push_node(Node::Equal(ln, rn), 1)?;
                Some((nid, OutputKind::Bool))
            }
            IirInstView::UnaryConv {
                op: UnaryConvOp::PrimitiveConvert | UnaryConvOp::BitConvert | UnaryConvOp::TakeBits,
                operand,
            } => {
                let dst_w = self
                    .bitvec_width(ty)
                    .or_else(|| self.unsigned_int_width(ty))?;
                let src_ty = unwrap_value_term(self.fcu, self.unit.tys[operand.index()].core);
                let src_w = self.bitvec_width(src_ty)?;
                if dst_w < src_w {
                    return None;
                }
                let src_n = self.extract_bv(operand, src_w)?;
                if dst_w == src_w {
                    Some((src_n, OutputKind::BitVec(dst_w)))
                } else {
                    let nid = self.push_node(
                        Node::ZeroExtend {
                            input: src_n,
                            width: dst_w,
                        },
                        dst_w,
                    )?;
                    Some((nid, OutputKind::BitVec(dst_w)))
                }
            }
            _ => {
                let w = self.bitvec_width(ty)?;
                let nid = self.extract_bv(id, w)?;
                Some((nid, OutputKind::BitVec(w)))
            }
        }
    }

    fn extract_bv(&mut self, id: IirId, expected_w: u32) -> Option<NodeId> {
        let ty = unwrap_value_term(self.fcu, self.unit.tys[id.index()].core);
        let actual_w = self.bitvec_width(ty).or_else(|| self.fixed_int_width(ty))?;
        if actual_w != expected_w {
            return None;
        }
        let view = self.unit.inst_view(id)?;
        match view {
            IirInstView::BitConcat(hi, lo) => {
                let hw = self.bitvec_width(self.unit.tys[hi.index()].core)?;
                let lw = self.bitvec_width(self.unit.tys[lo.index()].core)?;
                if hw.checked_add(lw) != Some(expected_w) {
                    return None;
                }
                let hn = self.extract_bv(hi, hw)?;
                let ln = self.extract_bv(lo, lw)?;
                self.op_count += 1;
                self.push_node(Node::Concat(hn, ln), expected_w)
            }
            IirInstView::BitSlice { value, start, end } => {
                let vw = self.bitvec_width(self.unit.tys[value.index()].core)?;
                if start >= end || end > vw || end - start != expected_w {
                    return None;
                }
                let vn = self.extract_bv(value, vw)?;
                self.op_count += 1;
                self.push_node(
                    Node::Extract {
                        input: vn,
                        start: bitvec_opt::ExtractStart::Const(start),
                        width: expected_w,
                    },
                    expected_w,
                )
            }
            IirInstView::And(l, r) if self.bitvec_width(ty).is_some() => {
                let ln = self.extract_bv(l, expected_w)?;
                let rn = self.extract_bv(r, expected_w)?;
                self.op_count += 1;
                self.push_node(Node::And(ln, rn), expected_w)
            }
            IirInstView::Or(l, r) if self.bitvec_width(ty).is_some() => {
                let ln = self.extract_bv(l, expected_w)?;
                let rn = self.extract_bv(r, expected_w)?;
                self.op_count += 1;
                self.push_node(Node::Or(ln, rn), expected_w)
            }
            IirInstView::Not(inner) if self.bitvec_width(ty).is_some() => {
                let x = self.extract_bv(inner, expected_w)?;
                self.op_count += 1;
                self.push_node(Node::Not(x), expected_w)
            }
            IirInstView::LitU64(v) if self.bitvec_width(ty).is_some() => {
                let bv = BitValue::from_u128(expected_w, v as u128).ok()?;
                self.push_node(
                    Node::Constant {
                        width: expected_w,
                        bits: bv,
                    },
                    expected_w,
                )
            }
            IirInstView::LitI64(v) if self.bitvec_width(ty).is_some() && v >= 0 => {
                let bv = BitValue::from_u128(expected_w, v as u128).ok()?;
                self.push_node(
                    Node::Constant {
                        width: expected_w,
                        bits: bv,
                    },
                    expected_w,
                )
            }
            IirInstView::LitConstTerm(t) if self.bitvec_width(ty).is_some() => {
                match self.fcu.pool.view(t) {
                    TermData::ValBitVec(bv) if bv.width == expected_w => {
                        let mut acc = 0u128;
                        for (wi, &w32) in bv.words.iter().take(4).enumerate() {
                            acc |= (w32 as u128) << (wi * 32);
                        }
                        let mask = if expected_w >= 128 {
                            u128::MAX
                        } else {
                            (1u128 << expected_w) - 1
                        };
                        let val = BitValue::from_u128(expected_w, acc & mask).ok()?;
                        self.push_node(
                            Node::Constant {
                                width: expected_w,
                                bits: val,
                            },
                            expected_w,
                        )
                    }
                    _ => self.intern_leaf_input(id, expected_w),
                }
            }
            IirInstView::UnaryConv {
                op: UnaryConvOp::PrimitiveConvert | UnaryConvOp::BitConvert | UnaryConvOp::TakeBits,
                operand,
            } => {
                let src_ty = unwrap_value_term(self.fcu, self.unit.tys[operand.index()].core);
                if let Some(src_w) = self.bitvec_width(src_ty) {
                    if src_w == expected_w {
                        self.extract_bv(operand, src_w)
                    } else if src_w < expected_w {
                        let inner = self.extract_bv(operand, src_w)?;
                        self.op_count += 1;
                        self.push_node(
                            Node::ZeroExtend {
                                input: inner,
                                width: expected_w,
                            },
                            expected_w,
                        )
                    } else {
                        self.intern_leaf_input(id, expected_w)
                    }
                } else if let Some(src_w) = self.fixed_int_width(src_ty)
                    && src_w == expected_w
                {
                    // Transparent `word'bitvec` view of a same-width integer or integer literal!
                    match self.unit.inst_view(operand) {
                        Some(IirInstView::Local(loc))
                            if self.immutable_locals.immutable.contains(&loc) =>
                        {
                            return self.extract_immutable_local(loc, operand, expected_w);
                        }
                        Some(IirInstView::LitU64(v)) => {
                            let mask = if expected_w >= 128 {
                                u128::MAX
                            } else {
                                (1u128 << expected_w) - 1
                            };
                            if let Ok(bits) = BitValue::from_u128(expected_w, (v as u128) & mask) {
                                return self.push_node(
                                    Node::Constant {
                                        width: expected_w,
                                        bits,
                                    },
                                    expected_w,
                                );
                            }
                        }
                        Some(IirInstView::LitI64(v)) if v >= 0 => {
                            let mask = if expected_w >= 128 {
                                u128::MAX
                            } else {
                                (1u128 << expected_w) - 1
                            };
                            if let Ok(bits) = BitValue::from_u128(expected_w, (v as u128) & mask) {
                                return self.push_node(
                                    Node::Constant {
                                        width: expected_w,
                                        bits,
                                    },
                                    expected_w,
                                );
                            }
                        }
                        _ => {}
                    }
                    self.intern_leaf_input(id, expected_w)
                } else {
                    self.intern_leaf_input(id, expected_w)
                }
            }
            IirInstView::Local(loc) if self.immutable_locals.immutable.contains(&loc) => {
                self.extract_immutable_local(loc, id, expected_w)
            }
            _ => self.intern_leaf_input(id, expected_w),
        }
    }

    fn extract_immutable_local(
        &mut self,
        loc: LocalIdx,
        eval_id: IirId,
        width: u32,
    ) -> Option<NodeId> {
        if let Some(&existing) = self.immut_local_nodes.get(&loc) {
            return (self.widths[existing.0] == width).then_some(existing);
        }
        // Unfold tiny strictly-pure `let` bindings (e.g. `let bits = w'bitvec; let lo = bits[0..8];`)
        // so cross-statement slices, masks, and bit-views compose into a single BitVec DAG.
        if let Some(&def_rhs) = self.immutable_locals.pure_defs.get(&loc)
            && self.unfolding.insert(loc)
        {
            let unfolded = self.extract_bv(def_rhs, width);
            self.unfolding.remove(&loc);
            if let Some(nid) = unfolded {
                self.immut_local_nodes.insert(loc, nid);
                return Some(nid);
            }
        }
        let identity = InputIdentity::pure(format!("loc{}", loc.0), loc.0 as u64);
        self.inputs.insert(identity.clone(), width);
        self.ordered_evals.push((identity.clone(), eval_id, width));
        let nid = self.push_node(Node::Input { width, identity }, width)?;
        self.immut_local_nodes.insert(loc, nid);
        Some(nid)
    }

    fn intern_leaf_input(&mut self, eval_id: IirId, width: u32) -> Option<NodeId> {
        // Unique identity per IIR site so distinct memory versions / side effects never alias!
        let order = self.ordered_evals.len() as u32;
        let identity = InputIdentity::new(
            format!("iir{}_{}", eval_id.0, order),
            eval_id.0 as u64,
            order as u64 + 1,
            order,
        );
        self.inputs.insert(identity.clone(), width);
        self.ordered_evals.push((identity.clone(), eval_id, width));
        self.push_node(Node::Input { width, identity }, width)
    }
}

impl<'a, S: LlvmBuilderSink> IirToLlvmEmitter<'a, S> {
    pub(super) fn resolved_bitvec_target_profile(&self) -> TargetProfile {
        if let Some(ov) = self.bitvec_opt_config.profile_override {
            return ov;
        }
        let explicitly_disabled = |feat: &str| {
            self.fcu
                .target_features
                .iter()
                .any(|(name, enabled)| name == feat && !enabled)
        };
        if explicitly_disabled("bitvec_target_ops") {
            return TargetProfile::Generic;
        }
        match self.fcu.target_arch.as_str() {
            "x86_64" | "x86" => {
                if explicitly_disabled("bmi1") || explicitly_disabled("bswap") {
                    TargetProfile::Generic
                } else {
                    TargetProfile::X86_64BmiBswap
                }
            }
            "aarch64" => TargetProfile::Aarch64,
            _ => TargetProfile::Generic,
        }
    }

    fn resolved_bitvec_budget(&self) -> Budget {
        self.bitvec_opt_config
            .budget_override
            .unwrap_or(BitVecOptConfig::DEFAULT_MECHANICAL_BUDGET)
    }

    /// Attempts to extract, mechanically optimize, formally SAT-verify, and emit a pure
    /// BitVec DAG rooted at `id`. Returns `Ok(None)` to fall back cleanly to baseline `emit_inst`.
    pub(super) fn try_emit_bitvec_region(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        id: IirId,
        inst_ty: LlvmTypeId,
    ) -> Result<Option<LlvmValId>, EmitError> {
        if !self.bitvec_opt_config.enabled || ctx.skip_bitvec_opt_id == Some(id) {
            return Ok(None);
        }

        let mut ext = RegionExtractor::new(self.fcu, ctx.unit, &ctx.immutable_locals);
        let Some((root, output_kind)) = ext.extract_root(id) else {
            return Ok(None);
        };
        if ext.op_count == 0 {
            return Ok(None);
        }

        let region = Region {
            inputs: ext.inputs,
            domain: DomainConstraint::True,
            nodes: ext.nodes,
            root,
            output_kind,
            boundary: BehaviorBoundary::default(),
        };

        let profile = self.resolved_bitvec_target_profile();
        let cost_model = CostModel::for_target(profile);
        let budget = self.resolved_bitvec_budget();

        let Ok(outcome) = synthesize_mechanical_with_budget(
            &region,
            profile,
            cost_model,
            budget,
            &mut self.bitvec_cache,
        ) else {
            return Ok(None);
        };

        let ChosenImplementation::Target(prog) = outcome.implementation else {
            return Ok(None);
        };

        // Evaluate all leaf inputs in exact original left-to-right source order BEFORE emitting
        // the pure target DAG (strictly preserving side effects, traps, and call order).
        let mut input_vals: FxHashMap<InputIdentity, LlvmValId> = FxHashMap::default();
        for (ident, leaf_id, _w) in &ext.ordered_evals {
            let v = self.emit_inst(ctx, *leaf_id)?;
            if ctx.terminated {
                return Ok(Some(self.sink.const_undef(inst_ty)));
            }
            input_vals.insert(ident.clone(), v);
        }

        let res = self.emit_bitvec_target_program(&prog, &input_vals)?;
        Ok(Some(res))
    }

    /// Attempts to extract and CSE a multi-output pure BitVec tuple/record (e.g. `(flag, payload)`
    /// or multi-slice bit decomposition sharing an input) via [`synthesize_multi_output_mechanical`].
    pub(super) fn try_emit_multi_output_bitvec_tuple(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        items: &[IirId],
        inst_ty: LlvmTypeId,
    ) -> Result<Option<LlvmValId>, EmitError> {
        if !self.bitvec_opt_config.enabled || items.len() < 2 || items.len() > 8 {
            return Ok(None);
        }

        let mut ext = RegionExtractor::new(self.fcu, ctx.unit, &ctx.immutable_locals);
        let mut outputs: Vec<(NodeId, OutputKind)> = Vec::with_capacity(items.len());
        for &item in items {
            let Some(out) = ext.extract_root(item) else {
                return Ok(None);
            };
            outputs.push(out);
        }
        if ext.op_count == 0 {
            return Ok(None);
        }

        let multi = MultiOutputRegion {
            inputs: ext.inputs,
            domain: DomainConstraint::True,
            nodes: ext.nodes,
            outputs,
            boundary: BehaviorBoundary::default(),
        };

        let profile = self.resolved_bitvec_target_profile();
        let cost_model = CostModel::for_target(profile);
        let budget = self.resolved_bitvec_budget();

        let Ok(Some(prog)) = synthesize_multi_output_mechanical(
            &multi,
            profile,
            cost_model,
            budget,
            &mut self.bitvec_cache,
        ) else {
            return Ok(None);
        };

        let mut input_vals: FxHashMap<InputIdentity, LlvmValId> = FxHashMap::default();
        for (ident, leaf_id, _w) in &ext.ordered_evals {
            let v = self.emit_inst(ctx, *leaf_id)?;
            if ctx.terminated {
                return Ok(Some(self.sink.const_undef(inst_ty)));
            }
            input_vals.insert(ident.clone(), v);
        }

        let regs = self.emit_bitvec_target_insts(&prog.instructions, &input_vals)?;
        let mut agg = self.sink.const_undef(inst_ty);
        for (fi, &(root_reg, _w)) in prog.roots.iter().enumerate() {
            agg = self
                .sink
                .build_insert_value(agg, regs[root_reg.0], fi as u32, "bv_mo");
        }
        Ok(Some(agg))
    }

    fn emit_bitvec_target_program(
        &mut self,
        prog: &TargetProgram,
        input_vals: &FxHashMap<InputIdentity, LlvmValId>,
    ) -> Result<LlvmValId, EmitError> {
        let regs = self.emit_bitvec_target_insts(&prog.instructions, input_vals)?;
        Ok(regs[prog.root.0])
    }

    fn emit_bitvec_target_insts(
        &mut self,
        instructions: &[bitvec_opt::TargetInst],
        input_vals: &FxHashMap<InputIdentity, LlvmValId>,
    ) -> Result<Vec<LlvmValId>, EmitError> {
        let mut regs: Vec<LlvmValId> = Vec::with_capacity(instructions.len());
        for inst in instructions {
            let val = match &inst.op {
                TargetOp::ZeroWidthEmpty { .. } => {
                    let i1_ty = self.sink.define_type(LlvmTypeDesc::Int(1));
                    self.sink.const_int(i1_ty, 0, false)
                }
                TargetOp::Const { width, bits } => {
                    let ty = self.sink.define_type(LlvmTypeDesc::Int((*width).max(1)));
                    let raw = bit_value_to_u128(bits);
                    self.const_int_u128(ty, (*width).max(1), raw)
                }
                TargetOp::Input { identity, .. } => *input_vals.get(identity).ok_or_else(|| {
                    EmitError::MalformedUnit(format!(
                        "bitvec_opt TargetProgram missing evaluated input {identity}"
                    ))
                })?,
                TargetOp::Copy { src, .. } => regs[src.0],
                TargetOp::And { lhs, rhs, .. } => {
                    self.sink.build_and(regs[lhs.0], regs[rhs.0], "bv_and")
                }
                TargetOp::Or { lhs, rhs, .. } => {
                    self.sink.build_or(regs[lhs.0], regs[rhs.0], "bv_or")
                }
                TargetOp::Xor { lhs, rhs, .. } => {
                    self.sink.build_xor(regs[lhs.0], regs[rhs.0], "bv_xor")
                }
                TargetOp::Not { src, .. } => self.sink.build_not(regs[src.0], "bv_not"),
                TargetOp::AndNot { lhs, inverted, .. } => {
                    let inv = self.sink.build_not(regs[inverted.0], "bv_inv");
                    self.sink.build_and(regs[lhs.0], inv, "bv_andn")
                }
                TargetOp::OrNot { lhs, inverted, .. } => {
                    let inv = self.sink.build_not(regs[inverted.0], "bv_inv");
                    self.sink.build_or(regs[lhs.0], inv, "bv_orn")
                }
                TargetOp::Equal { lhs, rhs, .. } => {
                    self.sink
                        .build_icmp(LlvmCmpPred::Eq, regs[lhs.0], regs[rhs.0], "bv_eq")
                }
                TargetOp::Concat { high, low, .. } => {
                    self.sink
                        .build_bit_concat(regs[high.0], regs[low.0], "bv_cat")
                }
                TargetOp::ExtractConst {
                    input,
                    start,
                    width,
                } => self
                    .sink
                    .build_bit_extract(regs[input.0], *start, *width, "bv_ext"),
                TargetOp::ExtractDynamic {
                    input,
                    start,
                    width,
                    ..
                } => {
                    let dst_ty = self.sink.define_type(LlvmTypeDesc::Int((*width).max(1)));
                    self.sink
                        .build_bit_extract_dyn(regs[input.0], regs[start.0], dst_ty, "bv_dext")
                }
                TargetOp::ZeroExtend {
                    input,
                    target_width,
                } => {
                    let dst_ty = self
                        .sink
                        .define_type(LlvmTypeDesc::Int((*target_width).max(1)));
                    self.sink.build_conv_signedness(
                        UnaryConvOp::PrimitiveConvert,
                        regs[input.0],
                        true,
                        dst_ty,
                        true,
                        "bv_zext",
                    )
                }
                TargetOp::Bswap16 { input } => {
                    let ty = self.sink.define_type(LlvmTypeDesc::Int(16));
                    self.sink.build_intrinsic_named(
                        DeclId(0),
                        0,
                        0,
                        "bswap",
                        &[regs[input.0]],
                        &[true],
                        ty,
                        true,
                        "bv_bswap16",
                    )
                }
                TargetOp::Bswap32 { input } => {
                    let ty = self.sink.define_type(LlvmTypeDesc::Int(32));
                    self.sink.build_intrinsic_named(
                        DeclId(0),
                        0,
                        0,
                        "bswap",
                        &[regs[input.0]],
                        &[true],
                        ty,
                        true,
                        "bv_bswap32",
                    )
                }
                TargetOp::Bswap64 { input } => {
                    let ty = self.sink.define_type(LlvmTypeDesc::Int(64));
                    self.sink.build_intrinsic_named(
                        DeclId(0),
                        0,
                        0,
                        "bswap",
                        &[regs[input.0]],
                        &[true],
                        ty,
                        true,
                        "bv_bswap64",
                    )
                }
                TargetOp::RotrConst {
                    input,
                    width,
                    amount,
                } => {
                    let ty = self.sink.define_type(LlvmTypeDesc::Int(*width));
                    let amt = self.const_int_u128(ty, *width, *amount as u128);
                    let src = regs[input.0];
                    self.sink.build_intrinsic_named(
                        DeclId(0),
                        0,
                        0,
                        "fshr",
                        &[src, src, amt],
                        &[true, true, true],
                        ty,
                        true,
                        "bv_rotr",
                    )
                }
                TargetOp::RotlConst {
                    input,
                    width,
                    amount,
                } => {
                    let ty = self.sink.define_type(LlvmTypeDesc::Int(*width));
                    let amt = self.const_int_u128(ty, *width, *amount as u128);
                    let src = regs[input.0];
                    self.sink.build_intrinsic_named(
                        DeclId(0),
                        0,
                        0,
                        "fshl",
                        &[src, src, amt],
                        &[true, true, true],
                        ty,
                        true,
                        "bv_rotl",
                    )
                }
                TargetOp::ShlConst {
                    input,
                    width,
                    amount,
                } => {
                    let ty = self.sink.define_type(LlvmTypeDesc::Int(*width));
                    let amt = self.const_int_u128(ty, *width, *amount as u128);
                    self.sink.build_shl(regs[input.0], amt, "bv_shl")
                }
                TargetOp::LshrConst {
                    input,
                    width,
                    amount,
                } => {
                    let ty = self.sink.define_type(LlvmTypeDesc::Int(*width));
                    let amt = self.const_int_u128(ty, *width, *amount as u128);
                    self.sink.build_lshr(regs[input.0], amt, "bv_lshr")
                }
                TargetOp::Shl { input, shift, .. } => {
                    self.sink.build_shl(regs[input.0], regs[shift.0], "bv_shl")
                }
                TargetOp::Lshr { input, shift, .. } => {
                    self.sink
                        .build_lshr(regs[input.0], regs[shift.0], "bv_lshr")
                }
                TargetOp::Rotr {
                    input,
                    width,
                    shift,
                } => {
                    let ty = self.sink.define_type(LlvmTypeDesc::Int(*width));
                    let src = regs[input.0];
                    self.sink.build_intrinsic_named(
                        DeclId(0),
                        0,
                        0,
                        "fshr",
                        &[src, src, regs[shift.0]],
                        &[true, true, true],
                        ty,
                        true,
                        "bv_rotr",
                    )
                }
                TargetOp::Rotl {
                    input,
                    width,
                    shift,
                } => {
                    let ty = self.sink.define_type(LlvmTypeDesc::Int(*width));
                    let src = regs[input.0];
                    self.sink.build_intrinsic_named(
                        DeclId(0),
                        0,
                        0,
                        "fshl",
                        &[src, src, regs[shift.0]],
                        &[true, true, true],
                        ty,
                        true,
                        "bv_rotl",
                    )
                }
            };
            regs.push(val);
        }
        Ok(regs)
    }
}

fn bit_value_to_u128(bits: &BitValue) -> u128 {
    let words = bits.words();
    let lo = words.first().copied().unwrap_or(0) as u128;
    let hi = words.get(1).copied().unwrap_or(0) as u128;
    lo | (hi << 64)
}

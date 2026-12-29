//! Module-scoped deterministic parallel CGU planner (`CguPlan`), content-addressed
//! `CguCacheKey` (`flurry_hash::Sha256`), and atomic `.flobj` / `.flbc` disk cache
//! (`04-downstream-no-package.md` §3.2).
//!
//! Guarantees:
//! - **Physical ABI deduplication**: logically distinct `MonoKey`s that share the same
//!   `PhysicalCodegenKey` (e.g. `Vec<u8, alloc_a>` and `Vec<u8, alloc_b>`) compile to ONE
//!   machine function inside ONE CGU!
//! - **Thread-count determinism (`threads = 1` vs `threads = N`)**: units are canonically
//!   sorted by `(is_test, owner_pkg, owner_module, symbol)` prior to sharding, making CGU
//!   assignments, `CguCacheKey`s, and `plan_hash` 100% permutation-invariant.
//! - **Test-shard isolation**: library modules (`CguKind::LibraryModule`) and test shards
//!   (`CguKind::TestShard`) are strictly separated so `luna test` reuses cached library `.flobj`s
//!   with zero recompilation when editing tests or leaf modules!
//! - **Artifact selection**: `.flobj` for `-O0`/`-O1`/debug/tests; ThinLTO `.flbc` for `-O2`/`-O3`.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use body_ir::{PatId, PatView};
use fcu::{CguId, DeclId, DeclKind, Fcu, ModuleId, PackageId, SymId, TermId};
use flurry_hash::{Sha256, hex_encode};
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::TermData;

use crate::mono::MonoKey;
use crate::unit::{IirId, IirInstView, IirUnit};

/// Default compiler codegen ABI version bumped on LLVM lowering ABI changes.
/// Atomic stores dispatch on the requested ordering and trap on invalid tags.
pub const COMPILER_CODEGEN_ABI_VERSION: u32 = 28;

/// Optimization tier for CGU codegen & artifact selection.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OptimizationLevel {
    #[default]
    O0 = 0,
    O1 = 1,
    O2 = 2,
    O3 = 3,
}

/// LTO strategy for CGU artifacts.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LtoMode {
    #[default]
    None = 0,
    ThinLto = 1,
}

/// On-disk cached CGU artifact format.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CguArtifactKind {
    /// Native object file (`.flobj`) used for `-O0`/`-O1`, debug builds, and `luna test`.
    Flobj = 0,
    /// ThinLTO bitcode with module summary index (`.flbc`) used for `-O2`/`-O3` release builds.
    Flbc = 1,
}

impl CguArtifactKind {
    #[inline]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Flobj => "flobj",
            Self::Flbc => "flbc",
        }
    }

    #[inline]
    pub const fn for_config(
        opt_level: OptimizationLevel,
        lto_mode: LtoMode,
        is_test: bool,
    ) -> Self {
        if is_test {
            return Self::Flobj;
        }
        match (opt_level, lto_mode) {
            (OptimizationLevel::O2 | OptimizationLevel::O3, LtoMode::ThinLto) => Self::Flbc,
            _ => Self::Flobj,
        }
    }
}

/// Target triple / CPU / ISA specification included in [`CguCacheKey`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TargetConfig {
    pub triple: String,
    pub cpu: String,
    pub attrs: String,
    pub pointer_bits: u32,
}

impl Default for TargetConfig {
    fn default() -> Self {
        Self {
            triple: "x86_64-unknown-linux-gnu".to_string(),
            cpu: "generic".to_string(),
            attrs: String::new(),
            pointer_bits: 64,
        }
    }
}

/// Configuration for deterministic module-scoped CGU partitioning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CguPlannerConfig {
    pub compiler_codegen_abi: u32,
    pub llvm_major_version: u16,
    pub target: TargetConfig,
    pub opt_level: OptimizationLevel,
    pub lto_mode: LtoMode,
    /// Split large library modules deterministically at this function count threshold.
    pub max_fns_per_cgu: usize,
    /// Split large library modules deterministically at this IIR instruction threshold.
    pub max_ops_per_cgu: usize,
    /// Number of test functions grouped per test-harness shard CGU.
    pub tests_per_shard: usize,
}

impl Default for CguPlannerConfig {
    fn default() -> Self {
        Self {
            compiler_codegen_abi: COMPILER_CODEGEN_ABI_VERSION,
            llvm_major_version: 19,
            target: TargetConfig::default(),
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            max_fns_per_cgu: 250,
            max_ops_per_cgu: 8_192,
            tests_per_shard: 16,
        }
    }
}

impl CguPlannerConfig {
    pub fn release_thinlto(target: TargetConfig) -> Self {
        Self {
            target,
            opt_level: OptimizationLevel::O3,
            lto_mode: LtoMode::ThinLto,
            ..Self::default()
        }
    }

    pub fn fast_test(target: TargetConfig) -> Self {
        Self {
            target,
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            ..Self::default()
        }
    }
}

/// Partitioning category of a single CGU.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CguKind {
    /// Library / application module CGU (`pkg`, `module`, deterministic `shard`).
    LibraryModule {
        pkg: PackageId,
        module: ModuleId,
        shard: u32,
    },
    /// Isolated test shard CGU so `luna test` reuses cached upstream library `.flobj`s!
    TestShard { pkg: PackageId, shard: u32 },
}

/// External callee ABI declaration referenced by a CGU across a CGU boundary.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExternalSymbolAbi {
    pub symbol: String,
    pub abi_signature_hash: [u8; 16],
}

/// Exact content-addressed 256-bit cache key for a single CGU `.flobj` or `.flbc`.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CguCacheKey(pub [u8; 32]);

impl CguCacheKey {
    /// Lowercase 64-character hexadecimal representation.
    pub fn hex(&self) -> String {
        hex_encode(&self.0)
    }

    /// Relative content-addressed path: `cgu/<hex[0..2]>/<hex>.{flobj,flbc}`.
    pub fn relative_cache_path(&self, kind: CguArtifactKind) -> PathBuf {
        let hex = self.hex();
        PathBuf::from("cgu")
            .join(&hex[0..2])
            .join(format!("{hex}.{}", kind.extension()))
    }
}

/// Deterministic descriptor for one Codegen Unit (`CGU`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CguDescriptor {
    pub id: CguId,
    pub name: String,
    pub kind: CguKind,
    pub artifact_kind: CguArtifactKind,
    /// Indices into the caller's `&[IirUnit]` slice (deduplicated by `PhysicalCodegenKey`,
    /// sorted deterministically by `symbol`).
    pub unit_indices: Vec<usize>,
    /// Bodies available only to the local optimizer, never owned by this CGU.
    pub inline_imports: Vec<usize>,
    /// Sorted `(mangled_symbol, IirUnit::content_hash)` defined in this CGU.
    pub defined_symbols: Vec<(String, [u8; 32])>,
    /// Sorted external callee ABI signatures referenced from OTHER CGUs.
    pub external_decls: Vec<ExternalSymbolAbi>,
    /// SHA-256 digest of static and vtable ownership and concrete layout dependencies.
    pub globals_hash: [u8; 32],
    /// Exact content-addressed SHA-256 cache key.
    pub cache_key: CguCacheKey,
}

/// Complete deterministic CGU partitioning plan for a set of reachable [`IirUnit`]s.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CguPlan {
    pub cgus: Vec<CguDescriptor>,
    /// Maps every defined mangled symbol to its owning [`CguId`].
    pub symbol_to_cgu: FxHashMap<String, CguId>,
    /// Number of logically distinct `MonoKey`s deduplicated onto shared `PhysicalCodegenKey`s.
    pub abi_shared_dedup_count: usize,
    /// Deterministic SHA-256 hash over the entire plan.
    pub plan_hash: [u8; 32],
}

impl CguPlan {
    pub fn cgu_for_symbol(&self, symbol: &str) -> Option<&CguDescriptor> {
        let id = *self.symbol_to_cgu.get(symbol)?;
        self.cgus.get(id.0 as usize)
    }

    pub fn cgu_for_module(&self, pkg: PackageId, module: ModuleId) -> Vec<&CguDescriptor> {
        self.cgus
            .iter()
            .filter(|c| {
                matches!(
                    c.kind,
                    CguKind::LibraryModule { pkg: p, module: m, .. } if p == pkg && m == module
                )
            })
            .collect()
    }

    pub fn test_cgus(&self) -> Vec<&CguDescriptor> {
        self.cgus
            .iter()
            .filter(|c| matches!(c.kind, CguKind::TestShard { .. }))
            .collect()
    }
}

/// Partition reachable [`IirUnit`]s deterministically into module-scoped library CGUs and
/// isolated test-shard CGUs (`04-downstream-no-package.md` §3.2).
///
/// Order-independent and thread-count-independent: any permutation of `units` produces the
/// exact same `CguPlan`, `CguDescriptor` ordering, `CguCacheKey`s, and `plan_hash`.
pub fn plan_cgus(fcu: &Fcu, units: &[IirUnit], cfg: &CguPlannerConfig) -> CguPlan {
    // 1. Canonical sort + PhysicalCodegenKey deduplication (100% permutation-invariant).
    let mut order: Vec<usize> = (0..units.len()).collect();
    order.sort_by(|&a, &b| {
        let ua = &units[a];
        let ub = &units[b];
        (
            ua.link_attrs.is_test,
            ua.owner_pkg,
            ua.owner_module,
            &ua.symbol,
            ua.content_hash,
        )
            .cmp(&(
                ub.link_attrs.is_test,
                ub.owner_pkg,
                ub.owner_module,
                &ub.symbol,
                ub.content_hash,
            ))
    });

    // The host validates full contracts before emitting a plan. A pointer-erased
    // planning key alone cannot prove that two bodies can share a definition.
    let mut seen_sym: FxHashMap<String, usize> = FxHashMap::default();
    let mut mono_to_winner: FxHashMap<
        (fcu::DeclId, Vec<u64>, crate::mono::RuntimeEnvShapeId),
        usize,
    > = FxHashMap::default();
    let mut unique_indices: Vec<usize> = Vec::with_capacity(units.len());
    let mut abi_shared_dedup_count = 0usize;

    for idx in order {
        let u = &units[idx];
        let winner = if let Some(&existing_idx) = seen_sym.get(&u.symbol) {
            abi_shared_dedup_count += 1;
            existing_idx
        } else {
            seen_sym.insert(u.symbol.clone(), idx);
            unique_indices.push(idx);
            idx
        };
        let mono_sig = mono_lookup_key(fcu, u.key);
        mono_to_winner.insert(mono_sig, winner);
    }

    // 2. Group unique physical units deterministically into LibraryModule buckets & TestShard buckets.
    // Key by `(pkg, rel_mod)` (package-relative module index) for cross-session deterministic
    // ordering/naming/hashing, while retaining the live `owner_module` in `CguKind::LibraryModule`.
    let mut lib_buckets: BTreeMap<(PackageId, ModuleId), (ModuleId, Vec<usize>)> = BTreeMap::new();
    let mut test_buckets: BTreeMap<PackageId, Vec<usize>> = BTreeMap::new();

    for idx in unique_indices {
        let u = &units[idx];
        if u.link_attrs.is_test {
            test_buckets.entry(u.owner_pkg).or_default().push(idx);
        } else {
            let mut root_mod = u.owner_module;
            while let Some(p) = fcu.modules.parent(root_mod) {
                root_mod = p;
            }
            let rel_mod = ModuleId(u.owner_module.0.saturating_sub(root_mod.0));
            lib_buckets
                .entry((u.owner_pkg, rel_mod))
                .or_insert_with(|| (u.owner_module, Vec::new()))
                .1
                .push(idx);
        }
    }

    let max_fns = cfg.max_fns_per_cgu.max(1);
    let max_ops = cfg.max_ops_per_cgu.max(1);
    let tests_per_shard = cfg.tests_per_shard.max(1);

    let mut raw_cgus: Vec<(CguKind, CguKind, String, CguArtifactKind, Vec<usize>)> = Vec::new();

    // Library module CGUs (split deterministically on max_fns / max_ops thresholds).
    for ((pkg, rel_mod), (live_module, mut mod_units)) in lib_buckets {
        mod_units.sort_by(|&a, &b| units[a].symbol.cmp(&units[b].symbol));
        let mut shard = 0u32;
        let mut cur_units: Vec<usize> = Vec::new();
        let mut cur_ops = 0usize;

        for idx in mod_units {
            let op_count = units[idx].inst_count();
            if !cur_units.is_empty() && (cur_units.len() >= max_fns || cur_ops + op_count > max_ops)
            {
                let name = format!("pkg{}_mod{}_s{shard}", pkg.0, rel_mod.0);
                let art = CguArtifactKind::for_config(cfg.opt_level, cfg.lto_mode, false);
                raw_cgus.push((
                    CguKind::LibraryModule {
                        pkg,
                        module: live_module,
                        shard,
                    },
                    CguKind::LibraryModule {
                        pkg,
                        module: rel_mod,
                        shard,
                    },
                    name,
                    art,
                    std::mem::take(&mut cur_units),
                ));
                shard += 1;
                cur_ops = 0;
            }
            cur_units.push(idx);
            cur_ops += op_count;
        }
        if !cur_units.is_empty() {
            let name = format!("pkg{}_mod{}_s{shard}", pkg.0, rel_mod.0);
            let art = CguArtifactKind::for_config(cfg.opt_level, cfg.lto_mode, false);
            raw_cgus.push((
                CguKind::LibraryModule {
                    pkg,
                    module: live_module,
                    shard,
                },
                CguKind::LibraryModule {
                    pkg,
                    module: rel_mod,
                    shard,
                },
                name,
                art,
                cur_units,
            ));
        }
    }

    // Test shard CGUs (strictly separated from library modules!).
    for (pkg, mut t_units) in test_buckets {
        t_units.sort_by(|&a, &b| units[a].symbol.cmp(&units[b].symbol));
        for (shard_idx, chunk) in t_units.chunks(tests_per_shard).enumerate() {
            let shard = shard_idx as u32;
            let name = format!("pkg{}_tests_s{shard}", pkg.0);
            let art = CguArtifactKind::for_config(cfg.opt_level, cfg.lto_mode, true);
            let k = CguKind::TestShard { pkg, shard };
            raw_cgus.push((k, k, name, art, chunk.to_vec()));
        }
    }

    // 3. Build symbol -> CguId map and compute exact external ABI dependencies + CguCacheKeys.
    let mut symbol_to_cgu: FxHashMap<String, CguId> = FxHashMap::default();
    for (i, (_, _, _, _, unit_idxs)) in raw_cgus.iter().enumerate() {
        let cid = CguId(i as u32);
        for &u_idx in unit_idxs {
            symbol_to_cgu.insert(units[u_idx].symbol.clone(), cid);
        }
    }

    let volatile = crate::volatile::VolatileBodies::collect(fcu, units);
    let mut layouts = FxHashMap::default();
    let mut cgus = Vec::with_capacity(raw_cgus.len());
    for (i, (kind, canonical_kind, name, artifact_kind, unit_indices)) in
        raw_cgus.into_iter().enumerate()
    {
        let id = CguId(i as u32);

        let mut defined_symbols: Vec<(String, [u8; 32])> = unit_indices
            .iter()
            .map(|&idx| (units[idx].symbol.clone(), units[idx].content_hash))
            .collect();
        defined_symbols.sort_by(|a, b| a.0.cmp(&b.0));

        let defined_set: FxHashSet<&str> =
            defined_symbols.iter().map(|(s, _)| s.as_str()).collect();

        // Collect external callees residing in OTHER CGUs (and record their abi_signature_hash!).
        let mut ext_map: BTreeMap<String, [u8; 16]> = BTreeMap::new();
        let mut owned_statics: Vec<String> = Vec::new();
        let mut owned_vtables: Vec<(String, u64)> = Vec::new();

        // O1 has no link-time importer. Walk direct callees in canonical
        // caller/instruction order, admitting only small, non-interposable
        // always-inline definitions. Bound compile time even for cycles.
        let mut bodies = unit_indices.clone();
        if cfg.opt_level == OptimizationLevel::O1 && cfg.lto_mode == LtoMode::None {
            let mut seen = FxHashSet::default();
            let mut budget = 768usize;
            let mut cursor = 0;
            while cursor < bodies.len() && budget != 0 && bodies.len() - unit_indices.len() < 48 {
                let caller = &units[bodies[cursor]];
                cursor += 1;
                for &callee in &caller.callees {
                    let Some(&idx) = mono_to_winner.get(&mono_lookup_key(fcu, callee)) else {
                        continue;
                    };
                    let target = &units[idx];
                    let attrs = target.link_attrs;
                    let cost = target.inst_count().max(1);
                    if attrs.inline_hint != crate::unit::InlineHint::Always
                        || attrs.abi != crate::unit::CallConv::FlurryFast
                        || attrs.is_weak
                        || attrs.is_variadic
                        || attrs.export_c
                        || attrs.is_test
                        || attrs.no_mangle
                        || attrs.cold
                        || cost > 96
                        || cost > budget
                        || defined_set.contains(target.symbol.as_str())
                        || !seen.insert(idx)
                        || crate::has_extra_target_features(
                            &fcu.target_features,
                            fcu.decls.target_features(target.key.decl).as_deref(),
                        )
                    {
                        continue;
                    }
                    bodies.push(idx);
                    budget -= cost;
                    if bodies.len() - unit_indices.len() == 48 {
                        break;
                    }
                }
            }
        }
        let imports = &bodies[unit_indices.len()..];
        for &u_idx in &bodies {
            let u = &units[u_idx];
            for &st in &u.statics {
                let sk = fcu
                    .cold_meta
                    .decl_path(st)
                    .unwrap_or_else(|| format!("decl_{}", st.0));
                owned_statics.push(format!(
                    "{sk}:mut={}:vol={}",
                    u8::from(fcu.decls.is_mutable_static(st)),
                    u8::from(fcu.decls.is_static_volatile(st)),
                ));
            }
            for vt in &u.vtables {
                let ik = fcu
                    .cold_meta
                    .decl_path(vt.interface)
                    .unwrap_or_else(|| format!("decl_{}", vt.interface.0));
                owned_vtables.push((ik, crate::mono::hash_term_canonical_u64(fcu, vt.subject_ty)));
            }
            for &callee_key in &u.callees {
                let lookup = mono_lookup_key(fcu, callee_key);
                if let Some(&target_idx) = mono_to_winner.get(&lookup) {
                    let target_unit = &units[target_idx];
                    if !defined_set.contains(target_unit.symbol.as_str()) {
                        ext_map.insert(target_unit.symbol.clone(), target_unit.abi_signature_hash);
                    }
                } else if let Some(ext_sym) = crate::symbol::fixed_name(fcu, callee_key) {
                    let mut h = Sha256::new();
                    h.update_str(&ext_sym);
                    for a in fcu.pool.term_slice(callee_key.type_args) {
                        crate::mono::hash_term_canonical(fcu, a, &mut h);
                    }
                    let d = h.finalize();
                    let mut sig16 = [0u8; 16];
                    sig16.copy_from_slice(&d[..16]);
                    ext_map.insert(ext_sym, sig16);
                }
            }
        }

        let external_decls: Vec<ExternalSymbolAbi> = ext_map
            .into_iter()
            .map(|(symbol, abi_signature_hash)| ExternalSymbolAbi {
                symbol,
                abi_signature_hash,
            })
            .collect();

        owned_statics.sort();
        owned_statics.dedup();
        owned_vtables.sort();
        owned_vtables.dedup();

        let mut gh = Sha256::new();
        gh.update(b"FLURRY_CGU_GLOBALS_V5");
        if !imports.is_empty() {
            gh.update(b"FLURRY_CGU_INLINE_IMPORTS_V1");
            gh.update_u32(imports.len() as u32);
            for &idx in imports {
                gh.update_str(&units[idx].symbol);
                gh.update(&units[idx].content_hash);
                gh.update(&units[idx].link_digest);
            }
        }
        for &idx in &bodies {
            gh.update_u8(volatile.any_callee(&units[idx]) as u8);
        }
        hash_layout_dependencies(fcu, &bodies, units, &mut layouts, &mut gh);
        gh.update_u32(owned_statics.len() as u32);
        for st in &owned_statics {
            gh.update_str(st);
        }
        gh.update_u32(owned_vtables.len() as u32);
        for (iface, subj_h) in &owned_vtables {
            gh.update_str(iface);
            gh.update_u64(*subj_h);
        }
        let globals_hash = gh.finalize();

        let cache_key = compute_cgu_cache_key(
            cfg,
            canonical_kind,
            artifact_kind,
            &defined_symbols,
            &external_decls,
            globals_hash,
        );

        cgus.push(CguDescriptor {
            id,
            name,
            kind,
            artifact_kind,
            unit_indices,
            inline_imports: imports.to_vec(),
            defined_symbols,
            external_decls,
            globals_hash,
            cache_key,
        });
    }

    let mut ph = Sha256::new();
    ph.update(b"FLURRY_CGU_PLAN_V1");
    ph.update_u32(cgus.len() as u32);
    for cgu in &cgus {
        ph.update_str(&cgu.name);
        ph.update(&cgu.cache_key.0);
    }
    let plan_hash = ph.finalize();

    CguPlan {
        cgus,
        symbol_to_cgu,
        abi_shared_dedup_count,
        plan_hash,
    }
}

// A nominal term names its declaration even when a field edit or enum variant
// insertion changes its representation or discriminant numbering. Opaque
// pointers and pattern views also hide the layout/tag table read during
// codegen. Keep these dependencies local to the consuming CGU, outside the
// link ABI.
fn hash_layout_dependencies(
    fcu: &Fcu,
    indices: &[usize],
    units: &[IirUnit],
    memo: &mut FxHashMap<TermId, [u8; 32]>,
    hash: &mut Sha256,
) {
    let mut seen_terms = FxHashSet::default();
    let mut seen_enum_decls = FxHashSet::default();
    let mut worklist: Vec<TermId> = Vec::new();
    let mut enum_decls: Vec<DeclId> = Vec::new();
    let mut dependencies: Vec<[u8; 32]> = Vec::new();

    for &index in indices {
        let unit = &units[index];
        worklist.extend(
            unit.params
                .iter()
                .map(|p| p.ty.core)
                .chain(unit.env_params.iter().map(|p| p.ty.core))
                .chain([unit.return_ty.core])
                .chain(unit.locals.iter().map(|l| l.ty.core))
                .chain(unit.tys.iter().map(|t| t.core))
                .chain(unit.nominals.iter().copied()),
        );
        for mp in &unit.match_plans {
            worklist.push(mp.scrutinee_ty.core);
            for lv in &mp.list_views {
                worklist.push(lv.size_type);
                worklist.push(lv.element_type);
                if let Some(rt) = lv.rest_type.get() {
                    worklist.push(rt);
                }
            }
            for cv in &mp.case_views {
                worklist.push(cv.payload_type);
            }
        }
        for p_idx in 0..unit.patterns.ops.len() {
            match unit.patterns.view(PatId(p_idx as u32)) {
                PatView::VariantUnit { declaration, .. } | PatView::Variant { declaration, .. } => {
                    if seen_enum_decls.insert(declaration) {
                        enum_decls.push(declaration);
                    }
                }
                PatView::ErrorResult { label, .. } => {
                    if let Some(t) = label.get() {
                        worklist.push(t);
                    }
                }
                PatView::LitTerm(t) => worklist.push(t),
                PatView::CodeEvidence(outputs) => {
                    for (_, tr) in outputs.iter() {
                        worklist.push(tr.core);
                    }
                }
                _ => {}
            }
        }
        for i in 0..unit.ops.len() {
            match unit.inst_view(IirId(i as u32)) {
                Some(IirInstView::VariantUnit { decl, .. } | IirInstView::Variant { decl, .. }) => {
                    if seen_enum_decls.insert(decl) {
                        enum_decls.push(decl);
                    }
                }
                _ => {}
            }
        }
    }

    while let Some(ty) = worklist.pop() {
        if !seen_terms.insert(ty) {
            continue;
        }
        match fcu.pool.view(ty) {
            TermData::Pointer(inner) | TermData::Lift(inner) | TermData::Optional(inner) => {
                worklist.push(inner);
            }
            TermData::Nominal { decl, args } => {
                if seen_enum_decls.insert(decl) {
                    enum_decls.push(decl);
                }
                for a in args {
                    worklist.push(a);
                }
                if let Some(hdr) = fcu.decls.nominals.get(decl.0)
                    && matches!(
                        hdr.kind,
                        DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Newtype
                    )
                {
                    for chunk in fcu.pool.extra_slice(hdr.fields).chunks_exact(2) {
                        worklist.push(TermId(chunk[1]));
                    }
                }
                dependencies.push(*memo.entry(ty).or_insert_with(|| {
                    let mut h = Sha256::new();
                    h.update(b"layout:");
                    crate::mono::hash_term_canonical(fcu, ty, &mut h);
                    h.update(&crate::symbol::layout(&crate::lower_term_to_physical_type(
                        fcu, ty,
                    )));
                    h.finalize()
                }));
            }
            TermData::NormalForm { args, .. } => {
                for a in args {
                    worklist.push(a);
                }
                dependencies.push(*memo.entry(ty).or_insert_with(|| {
                    let mut h = Sha256::new();
                    h.update(b"layout:");
                    crate::mono::hash_term_canonical(fcu, ty, &mut h);
                    h.update(&crate::symbol::layout(&crate::lower_term_to_physical_type(
                        fcu, ty,
                    )));
                    h.finalize()
                }));
            }
            TermData::Tuple(elems) => {
                for e in elems {
                    worklist.push(e);
                }
                dependencies.push(*memo.entry(ty).or_insert_with(|| {
                    let mut h = Sha256::new();
                    h.update(b"layout:");
                    crate::mono::hash_term_canonical(fcu, ty, &mut h);
                    h.update(&crate::symbol::layout(&crate::lower_term_to_physical_type(
                        fcu, ty,
                    )));
                    h.finalize()
                }));
            }
            TermData::Record(fields) => {
                for (_, fty) in fields {
                    worklist.push(fty);
                }
            }
            TermData::ErrorResult { errors, result } => {
                for e in errors {
                    worklist.push(e);
                }
                worklist.push(result);
            }
            TermData::DeferredErrorResult { errors, result } => {
                worklist.push(errors);
                worklist.push(result);
            }
            TermData::Computation { result, .. } => worklist.push(result),
            TermData::Closure { environment, .. } | TermData::ClosureContextValue(environment) => {
                for e in environment {
                    worklist.push(e);
                }
            }
            TermData::RefinedCallback { base, .. } => worklist.push(base),
            TermData::ContextualClosure { context, .. } => worklist.push(context),
            _ => {}
        }
    }

    for decl in enum_decls {
        if let Some(hdr) = fcu.decls.nominals.get(decl.0)
            && matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum)
        {
            let mut h = Sha256::new();
            h.update(b"enum-variants:");
            crate::mono::hash_decl_canonical(fcu, decl, &mut h);
            h.update_u8(hdr.kind as u8);
            h.update_u8(hdr.packed_mode);
            h.update_u32(hdr.align_override);
            let words = fcu.pool.extra_slice(hdr.variants);
            if !words.is_empty() {
                let count = words[0] as usize;
                h.update_u32(count as u32);
                let mut cursor = 1usize;
                for _ in 0..count {
                    if cursor + 3 > words.len() {
                        break;
                    }
                    let name_sym = SymId(words[cursor]);
                    let field_count = words[cursor + 2] as usize;
                    h.update_str(fcu.pool.sym_str(name_sym));
                    h.update_u32(field_count as u32);
                    for f in 0..field_count {
                        let base = cursor + 3 + f * 2;
                        if base + 1 >= words.len() {
                            break;
                        }
                        let fname = SymId(words[base]);
                        let fty = TermId(words[base + 1]);
                        h.update_str(fcu.pool.sym_str(fname));
                        crate::mono::hash_term_canonical(fcu, fty, &mut h);
                    }
                    cursor += 3 + field_count * 2;
                }
            } else {
                h.update_u32(0);
            }
            if let Some(pe) = fcu.pattern_enums.read().get(&decl) {
                h.update_bool(true);
                h.update_u32(pe.bit_width);
                h.update_bool(pe.is_dst);
                h.update_u32(pe.variants.len() as u32);
                for v in &pe.variants {
                    h.update_u32(v.bit_width);
                    h.update(&v.fixed_mask.to_le_bytes());
                    h.update(&v.fixed_value.to_le_bytes());
                    h.update_u32(v.ranges.len() as u32);
                    for &(rlo, rhi) in &v.ranges {
                        h.update(&rlo.to_le_bytes());
                        h.update(&rhi.to_le_bytes());
                    }
                    h.update_u32(v.fields.len() as u32);
                    for f in &v.fields {
                        h.update_str(fcu.pool.sym_str(f.name));
                        h.update_u32(f.bit_start);
                        h.update_u32(f.bit_width);
                        crate::mono::hash_term_canonical(fcu, f.ty, &mut h);
                    }
                }
            } else {
                h.update_bool(false);
            }
            dependencies.push(h.finalize());
        }
    }

    dependencies.sort_unstable();
    dependencies.dedup();
    hash.update_u32(dependencies.len() as u32);
    for digest in dependencies {
        hash.update(&digest);
    }
}

fn mono_lookup_key(
    fcu: &Fcu,
    key: MonoKey,
) -> (fcu::DeclId, Vec<u64>, crate::mono::RuntimeEnvShapeId) {
    let args: Vec<u64> = fcu
        .pool
        .term_slice(key.type_args)
        .iter()
        .map(|&t| fcu.pool.stable_hash(t))
        .collect();
    (key.decl, args, key.env_shape)
}

/// Compute the deterministic SHA-256 [`CguCacheKey`] (`04-downstream-no-package.md` §3.2.3).
pub fn compute_cgu_cache_key(
    cfg: &CguPlannerConfig,
    kind: CguKind,
    artifact_kind: CguArtifactKind,
    defined_symbols: &[(String, [u8; 32])],
    external_decls: &[ExternalSymbolAbi],
    globals_hash: [u8; 32],
) -> CguCacheKey {
    let mut h = Sha256::new();
    h.update(b"FLURRY_CGU_CACHE_KEY_V2");
    h.update_u32(cfg.compiler_codegen_abi);
    h.update_u32(cfg.llvm_major_version as u32);
    h.update_str(&cfg.target.triple);
    h.update_str(&cfg.target.cpu);
    h.update_str(&cfg.target.attrs);
    h.update_u32(cfg.target.pointer_bits);
    h.update_u8(cfg.opt_level as u8);
    h.update_u8(cfg.lto_mode as u8);
    h.update_u8(artifact_kind as u8);
    match kind {
        CguKind::LibraryModule { pkg, module, shard } => {
            h.update_u8(0);
            h.update_u32(pkg.0 as u32);
            h.update_u32(module.0);
            h.update_u32(shard);
        }
        CguKind::TestShard { pkg, shard } => {
            h.update_u8(1);
            h.update_u32(pkg.0 as u32);
            h.update_u32(shard);
        }
    }
    h.update_u32(defined_symbols.len() as u32);
    for (sym, unit_hash) in defined_symbols {
        h.update_str(sym);
        h.update(unit_hash);
    }
    h.update_u32(external_decls.len() as u32);
    for ext in external_decls {
        h.update_str(&ext.symbol);
        h.update(&ext.abi_signature_hash);
    }
    h.update(&globals_hash);
    CguCacheKey(h.finalize())
}

// ── Content-Addressed Atomic On-Disk `.flobj` / `.flbc` Cache ────────────────

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Content-addressed on-disk CGU cache storing immutable `.flobj` / `.flbc` blobs
/// addressed by `(CguCacheKey, sha256(bytes))` and published via a single atomic `.ref`
/// manifest rename (`cache_root/cgu/<key[0..2]>/<key>.<ext>.ref`).
///
/// Because each artifact blob is immutable and named by its content digest, concurrent
/// writers publishing the same key never produce a checksum/artifact split-brain and
/// concurrent readers never evict another writer's live artifact.
#[derive(Clone, Debug)]
pub struct CguDiskCache {
    root: PathBuf,
}

fn hex_digest_32(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

impl CguDiskCache {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    #[inline]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Canonical base path for `(key, kind)` (`<root>/cgu/<key[0..2]>/<key>.<ext>`).
    pub fn artifact_path(&self, key: CguCacheKey, kind: CguArtifactKind) -> PathBuf {
        self.root.join(key.relative_cache_path(kind))
    }

    /// Atomic single-file commit manifest path holding the 32-byte SHA-256 content digest.
    fn ref_path(&self, key: CguCacheKey, kind: CguArtifactKind) -> PathBuf {
        let mut p = self.artifact_path(key, kind).into_os_string();
        p.push(".ref");
        PathBuf::from(p)
    }

    /// Content-addressed immutable blob path (`<root>/cgu/<key[0..2]>/<key>.<digest>.<ext>`).
    fn blob_path(&self, key: CguCacheKey, digest: &[u8; 32], kind: CguArtifactKind) -> PathBuf {
        let key_hex = key.hex();
        let digest_hex = hex_digest_32(digest);
        self.root
            .join("cgu")
            .join(&key_hex[..2])
            .join(format!("{key_hex}.{digest_hex}.{}", kind.extension()))
    }

    fn read_file_with_identity(path: &Path) -> io::Result<(Vec<u8>, Option<(u64, u64)>)> {
        use std::io::Read;
        let mut file = fs::File::open(path)?;
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            file.metadata().ok().map(|m| (m.dev(), m.ino()))
        };
        #[cfg(not(unix))]
        let identity = None;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok((bytes, identity))
    }

    fn unlink_corrupt_blob_if_unchanged(path: &Path, read_identity: Option<(u64, u64)>) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if let Some((dev, ino)) = read_identity {
                if let Ok(meta) = fs::symlink_metadata(path) {
                    if meta.dev() == dev && meta.ino() == ino {
                        let _ = fs::remove_file(path);
                    }
                }
                return;
            }
        }
        let _ = (path, read_identity);
    }

    /// Look up a verified cached `.flobj`/`.flbc` and return BOTH its immutable on-disk path
    /// and its already-verified bytes in a single disk read.
    ///
    /// Never unlinks the live `.ref` manifest, so concurrent writers cannot have newly
    /// committed entries evicted by a racing reader. Corrupted blobs are only unlinked if
    /// their filesystem identity is unchanged since the failed read.
    pub fn lookup_with_bytes(
        &self,
        key: CguCacheKey,
        kind: CguArtifactKind,
    ) -> Option<(PathBuf, Vec<u8>)> {
        let ref_path = self.ref_path(key, kind);
        let ref_bytes = fs::read(&ref_path).ok()?;
        let expected: [u8; 32] = ref_bytes.as_slice().try_into().ok()?;
        let blob_path = self.blob_path(key, &expected, kind);

        let (bytes, identity) = Self::read_file_with_identity(&blob_path).ok()?;
        if bytes.is_empty() {
            Self::unlink_corrupt_blob_if_unchanged(&blob_path, identity);
            return None;
        }
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let actual = hasher.finalize();
        if actual.as_slice() != expected.as_slice() {
            Self::unlink_corrupt_blob_if_unchanged(&blob_path, identity);
            return None;
        }
        Some((blob_path, bytes))
    }

    /// Return the path if a verified cached `.flobj`/`.flbc` exists on disk.
    pub fn lookup(&self, key: CguCacheKey, kind: CguArtifactKind) -> Option<PathBuf> {
        self.lookup_with_bytes(key, kind).map(|(path, _)| path)
    }

    /// Read verified cached artifact bytes if present.
    pub fn read(&self, key: CguCacheKey, kind: CguArtifactKind) -> io::Result<Option<Vec<u8>>> {
        Ok(self.lookup_with_bytes(key, kind).map(|(_, bytes)| bytes))
    }

    /// Atomically publish `bytes` into an immutable content-addressed blob and commit it via
    /// a single atomic `.ref` rename, guaranteeing concurrent readers and writers never
    /// observe truncated, split-brain, or prematurely evicted artifacts.
    pub fn write_atomic(
        &self,
        key: CguCacheKey,
        kind: CguArtifactKind,
        bytes: &[u8],
    ) -> io::Result<PathBuf> {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let digest: [u8; 32] = hasher.finalize().into();

        let blob_path = self.blob_path(key, &digest, kind);
        let ref_path = self.ref_path(key, kind);
        if let Some(parent) = blob_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let parent = blob_path.parent().unwrap_or_else(|| Path::new("."));

        // 1. Publish the immutable content-addressed artifact blob first.
        let tmp_blob = parent.join(format!(
            ".{}.{}.tmp.{pid}.{seq}",
            key.hex(),
            kind.extension()
        ));
        if let Err(e) = fs::write(&tmp_blob, bytes).and_then(|()| fs::rename(&tmp_blob, &blob_path))
        {
            let _ = fs::remove_file(&tmp_blob);
            return Err(e);
        }

        // 2. Single atomic commit point: swap the `.ref` manifest to point at `digest`.
        let tmp_ref = parent.join(format!(
            ".{}.{}.ref.tmp.{pid}.{seq}",
            key.hex(),
            kind.extension()
        ));
        if let Err(e) = fs::write(&tmp_ref, digest).and_then(|()| fs::rename(&tmp_ref, &ref_path)) {
            let _ = fs::remove_file(&tmp_ref);
            return Err(e);
        }

        Ok(blob_path)
    }
}

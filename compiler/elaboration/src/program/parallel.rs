//! Multi-core parallel elaboration of independent open and source function
//! bodies with strictly deterministic merge order.
//!
//! Architecture:
//! 1. Before spawning workers, the main `Checker` pre-warms all lazy read-only
//!    caches (`declaration_paths`, `short_name_counts`, `clause_param_names`,
//!    `early_inherent_index`, `TrackedMap::values_snapshot`,
//!    `TrackedImplementations::base_required_snapshot`, `base_required_traits`,
//!    `cached_normal_forms`) and ensures HIR lazy bodies are materialized into
//!    a `Sync` view with `lazy_bodies == None`.
//! 2. Each worker thread forks ONE O(1) copy-on-write `Checker` sharing all
//!    declaration tables via `Arc`/`CowArc`, plus shared concurrent L2 caches
//!    (`SharedPreWorldMemo`, `SharedOpenCache`) so repeated pure comptime
//!    queries and closed open-function instantiations are computed once across
//!    all cores.
//! 3. Work items are ordered by Longest Processing Time first (LPT) using a
//!    bounded HIR expression weight estimator and pulled dynamically via an
//!    atomic cursor to eliminate straggler tail latency.
//! 4. After each function body, the worker captures an exact delta (result,
//!    generated open instances, runtime origins/domains, temporary bindings,
//!    expansion sources, refinements, match plans, safety contracts, warnings,
//!    stability obligations, pattern infos, observed associated types, steps)
//!    and resets its delta state back to the frozen base in O(delta).
//! 5. After `std::thread::scope` joins, deltas are merged back into the main
//!    `Checker` in **strictly deterministic original order**, deterministically
//!    deduplicating and remapping generated `DeclarationId`s, `RuntimeId`s,
//!    temporary `LocalId`s, and expansion `SourceRange`s. Any function that
//!    mutated the global declaration world (e.g., `BuildStruct`/`PublishLocalDef`
//!    inside a body) falls back seamlessly to sequential elaboration on `main`.
use super::*;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

static IN_PARALLEL_ELAB: AtomicBool = AtomicBool::new(false);

fn configured_elab_threads(incremental_jobs: Option<usize>) -> usize {
    static ENV_THREADS: OnceLock<Option<usize>> = OnceLock::new();
    let env_override = *ENV_THREADS.get_or_init(|| {
        std::env::var("LUNA_ELAB_THREADS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
    });
    if let Some(n) = env_override {
        return n.max(1);
    }
    let cpu_cap = incremental_jobs
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(std::num::NonZeroUsize::get)
                .unwrap_or(1)
        })
        .clamp(1, 16);
    #[cfg(target_os = "linux")]
    {
        if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo")
            && let Some(avail_kib) = meminfo.lines().find_map(|line| {
                let rest = line.strip_prefix("MemAvailable:")?;
                rest.split_whitespace().next()?.parse::<u64>().ok()
            })
        {
            let usable = avail_kib
                .saturating_mul(1024)
                .saturating_sub(2 * 1024 * 1024 * 1024);
            let mem_cap = (usable / (256 * 1024 * 1024)).max(1) as usize;
            return cpu_cap.min(mem_cap).max(1);
        }
    }
    cpu_cap
}

pub(super) fn worker_count_for(item_count: usize, incremental_jobs: Option<usize>) -> usize {
    if item_count < 4 {
        return 1;
    }
    let threads = configured_elab_threads(incremental_jobs);
    if threads <= 1 {
        return 1;
    }
    threads.min(item_count)
}

/// Wrapper certifying that `hir::Package` has `lazy_bodies == None` (via
/// `materialize_lazy_bodies_checked`), so every remaining field is deeply
/// immutable and safe to share across reader threads.
#[derive(Clone, Copy)]
struct SyncHirPackage<'a, 'h>(&'a hir::Package<'h>);

impl<'a, 'h> SyncHirPackage<'a, 'h> {
    #[inline]
    fn get(self) -> &'a hir::Package<'h> {
        self.0
    }
}

// SAFETY: `SyncHirPackage` is only constructed after `materialize_lazy_bodies_checked()`
// clears the sole `!Sync` field (`lazy_bodies: Option<Rc<LazyHirBodies>>`) to `None`.
// All other fields in `hir::Package<'h>` are plain immutable collections, arena refs,
// `Symbol` (interned via thread-safe `Intern`), `Span`, and `Arc<...>`.
unsafe impl Sync for SyncHirPackage<'_, '_> {}
unsafe impl Send for SyncHirPackage<'_, '_> {}

/// Wrapper around `&Checker` solely to carry the immutable `&hir::Package`
/// field across `std::thread::scope`. Every other field of `Checker` is
/// natively `Sync`; workers rebind `package` to the materialized
/// `SyncHirPackage` and never read `base.package`.
#[derive(Clone, Copy)]
struct SyncBaseChecker<'c, 'a, 'h>(&'c Checker<'a, 'h>);

impl<'c, 'a, 'h> SyncBaseChecker<'c, 'a, 'h> {
    #[inline]
    fn get(self) -> &'c Checker<'a, 'h> {
        self.0
    }
}

// SAFETY: Every field of `Checker` except `&hir::Package` is natively `Sync`,
// and workers never access `base.package` (they rebind to `SyncHirPackage`).
unsafe impl Sync for SyncBaseChecker<'_, '_, '_> {}
unsafe impl Send for SyncBaseChecker<'_, '_, '_> {}

/// Self-contained closed open-function instantiation bundle shareable across
/// worker threads under an unchanged `RequiredWorldEpoch`.
pub(super) struct SharedOpenBundle {
    pub(super) epoch: required::RequiredWorldEpoch,
    pub(super) root_id: DeclarationId,
    pub(super) reservations: Vec<(
        Arc<generated_functions::InstanceKey>,
        nir::function_parameters::Declaration,
    )>,
    pub(super) bodies: Vec<n::Function>,
    pub(super) safety_levels: Vec<(DeclarationId, n::SafetyLevel)>,
    pub(super) safety_decreases: Vec<(DeclarationId, Vec<n::Expr>)>,
    pub(super) contract_boundaries: Vec<(DeclarationId, n::ContractBoundary)>,
    pub(super) match_plans: Vec<(n::MatchPlanKey, n::MatchPlan)>,
    pub(super) temp_binding_base: u32,
    pub(super) temp_binding_delta: u32,
    pub(super) expansion_sources_base: usize,
    pub(super) added_expansion_sources: Vec<n::ExpansionSource>,
    pub(super) steps_spent: u64,
}

pub(super) struct SharedOpenCache {
    pub(super) epoch: required::RequiredWorldEpoch,
    pub(super) base_gen_next: u32,
    pub(super) entries: HashMap<Arc<generated_functions::InstanceKey>, Arc<SharedOpenBundle>>,
}

impl SharedOpenCache {
    pub(super) fn new(epoch: required::RequiredWorldEpoch, base_gen_next: u32) -> Self {
        Self {
            epoch,
            base_gen_next,
            entries: HashMap::new(),
        }
    }
}

/// Check that every generated `DeclarationId` (`package == u64::MAX - 1`)
/// referenced anywhere in `reservations` or `bodies` either belongs to the
/// frozen base (`local < base_gen_next`) or is defined inside `reservations`.
pub(super) fn bundle_is_self_contained(
    reservations: &[(
        Arc<generated_functions::InstanceKey>,
        nir::function_parameters::Declaration,
    )],
    bodies: &[n::Function],
    base_gen_next: u32,
) -> bool {
    let mut defined: HashSet<DeclarationId> = reservations
        .iter()
        .map(|(_, params)| params.declaration)
        .collect();
    for func in bodies {
        defined.insert(func.declaration);
    }
    let check_decl = |id: DeclarationId| -> bool {
        id.package != u64::MAX - 1 || id.local < base_gen_next || defined.contains(&id)
    };
    let mut ok = true;
    let check_term = |ty: &Term, ok: &mut bool| {
        if !*ok {
            return;
        }
        let mut stack = vec![ty];
        while let Some(t) = stack.pop() {
            if let Term::FunctionValue { declaration, .. } = t
                && !check_decl(*declaration)
            {
                *ok = false;
                return;
            }
            if matches!(
                t,
                Term::ClosureValue { .. } | Term::CodeExpr(_) | Term::CodePattern(_)
            ) {
                *ok = false;
                return;
            }
            let _ = t.visit_children::<std::convert::Infallible>(|c| {
                stack.push(c);
                Ok(())
            });
        }
    };
    for (key, params) in reservations {
        for ty in &key.declaration_inputs {
            check_term(ty, &mut ok);
        }
        for ty in key.ordinary_inputs.iter().flatten() {
            check_term(ty, &mut ok);
        }
        check_term(&key.signature, &mut ok);
        for ty in &params.domains {
            check_term(ty, &mut ok);
        }
        if !ok {
            return false;
        }
    }
    let mut fuel = 16_384usize;
    for func in bodies {
        check_term(&func.interface.signature, &mut ok);
        for ep in &func.interface.env_parameters {
            check_term(&ep.ty, &mut ok);
        }
        if !ok {
            return false;
        }
        let res = nir::visit::expression_checked(&func.body, &mut fuel, |expr, _| {
            if !ok {
                return Ok(());
            }
            check_term(&expr.ty, &mut ok);
            match &expr.kind {
                n::ExprKind::Function(id)
                | n::ExprKind::FunctionInstance {
                    declaration: id, ..
                }
                | n::ExprKind::ComptimeFunctionInstance {
                    declaration: id, ..
                }
                | n::ExprKind::PlannedFunctionInstance {
                    declaration: id, ..
                } if !check_decl(*id) => {
                    ok = false;
                }
                _ => {}
            }
            Ok::<(), nir::visit::Error>(())
        });
        if res.is_err() || !ok {
            return false;
        }
    }
    ok
}

/// Replay a cached `SharedOpenBundle` into `checker`, allocating fresh
/// worker-local generated `DeclarationId`s, temporary bindings, and expansion
/// sources so there can never be ID collisions with existing worker state.
pub(super) fn replay_shared_open_bundle(
    checker: &mut Checker<'_, '_>,
    bundle: &SharedOpenBundle,
    span: Span,
) -> Result<DeclarationId, Error> {
    let mut decl_remap = HashMap::with_capacity(bundle.reservations.len() + bundle.bodies.len());
    let mut reserved_old_ids = HashSet::with_capacity(bundle.reservations.len());
    let mut new_old_ids = HashSet::with_capacity(bundle.reservations.len() + bundle.bodies.len());
    let mut new_reservations = Vec::with_capacity(bundle.reservations.len());
    for (key, params) in &bundle.reservations {
        let old_id = params.declaration;
        reserved_old_ids.insert(old_id);
        if let Some(existing) = checker.generated_functions.instance(key) {
            decl_remap.insert(old_id, existing);
            continue;
        }
        let new_id = checker.generated_functions.fresh_identity(span)?;
        decl_remap.insert(old_id, new_id);
        new_old_ids.insert(old_id);
        new_reservations.push((Arc::clone(key), params.clone(), old_id, new_id));
    }
    // Also allocate fresh IDs for unreserved generated bodies (`package == u64::MAX - 1`,
    // e.g. closures / splice helpers) and deduplicate fixed-identity bodies
    // (`package != u64::MAX - 1`, e.g. `<compiler-operation.*>` shims).
    let mut seen_fixed_bodies = HashSet::new();
    for body in &bundle.bodies {
        if reserved_old_ids.contains(&body.declaration) {
            continue;
        }
        if body.declaration.package == u64::MAX - 1 {
            let new_id = checker.generated_functions.fresh_identity(span)?;
            decl_remap.insert(body.declaration, new_id);
            new_old_ids.insert(body.declaration);
        } else if checker.generated_functions.body(body.declaration).is_none()
            && seen_fixed_bodies.insert(body.declaration)
        {
            new_old_ids.insert(body.declaration);
        }
    }
    let root_id = decl_remap
        .get(&bundle.root_id)
        .copied()
        .ok_or_else(|| error(span, "shared open bundle missing root declaration"))?;

    let temp_shift = if bundle.temp_binding_delta > 0 {
        let new_base = checker.next_temporary_binding;
        checker.next_temporary_binding = new_base
            .checked_add(bundle.temp_binding_delta)
            .ok_or_else(|| error(span, "temporary binding identity space exhausted"))?;
        i64::from(new_base) - i64::from(bundle.temp_binding_base)
    } else {
        0
    };
    let exp_shift = if !bundle.added_expansion_sources.is_empty() {
        let new_base = checker.expansion_sources.len();
        let shift = new_base as i64 - bundle.expansion_sources_base as i64;
        for src in &bundle.added_expansion_sources {
            checker.expansion_sources.push(n::ExpansionSource {
                original: shift_source_range(src.original, bundle.expansion_sources_base, shift),
                site: shift_source_range(src.site, bundle.expansion_sources_base, shift),
            });
        }
        shift
    } else {
        0
    };

    let rt_remap = HashMap::new();
    let mut remapper = IdRemapper {
        decl_remap: &decl_remap,
        rt_remap: &rt_remap,
        base_temp: bundle.temp_binding_base,
        temp_shift,
        base_def_id: u32::MAX,
        def_id_shift: 0,
        base_exp_len: bundle.expansion_sources_base,
        exp_shift,
    };

    let mut reserved_pairs = Vec::with_capacity(new_reservations.len());
    for (key, mut params, _old_id, new_id) in new_reservations {
        params.declaration = new_id;
        for d in &mut params.domains {
            remapper.remap_term(d)?;
        }
        let mut new_key = (*key).clone();
        remapper.remap_instance_key(&mut new_key)?;
        reserved_pairs.push((Arc::new(new_key), params));
    }

    let mut new_bodies = Vec::new();
    for body in &bundle.bodies {
        if !new_old_ids.contains(&body.declaration) {
            continue;
        }
        let mut cloned = body.clone();
        remapper.remap_function(&mut cloned)?;
        new_bodies.push(cloned);
    }

    if !checker
        .generated_functions
        .replay_bundle(&reserved_pairs, &new_bodies)
    {
        return Err(error(span, "shared open bundle replay collision"));
    }

    for &(old_decl, level) in &bundle.safety_levels {
        if new_old_ids.contains(&old_decl)
            && let Some(&new_decl) = decl_remap.get(&old_decl)
        {
            checker.safety_contracts.levels.insert(new_decl, level);
        }
    }
    for (old_decl, decreases) in &bundle.safety_decreases {
        if new_old_ids.contains(old_decl)
            && let Some(&new_decl) = decl_remap.get(old_decl)
        {
            let mut remapped = decreases.clone();
            for expr in &mut remapped {
                remapper.remap_expr(expr)?;
            }
            checker.safety_contracts.decreases.insert(new_decl, remapped);
        }
    }
    for (old_decl, boundary) in &bundle.contract_boundaries {
        if new_old_ids.contains(old_decl)
            && let Some(&new_decl) = decl_remap.get(old_decl)
        {
            checker
                .contract_boundaries
                .insert(new_decl, boundary.clone());
        }
    }
    for (mp_key, plan) in &bundle.match_plans {
        let mut new_key = *mp_key;
        remapper.remap_match_plan_key(&mut new_key);
        let mut new_plan = plan.clone();
        remapper.remap_match_plan(&mut new_plan)?;
        checker.match_plans.insert(new_key, new_plan);
    }

    checker.required_steps -= bundle.steps_spent;
    Ok(root_id)
}

#[inline]
fn shift_source_range(range: n::SourceRange, base_exp_len: usize, exp_shift: i64) -> n::SourceRange {
    if exp_shift == 0 {
        return range;
    }
    if let Some(idx) = range.expansion_index()
        && (idx as usize) >= base_exp_len
    {
        let shifted = (i64::from(idx) + exp_shift) as u32;
        return n::SourceRange::generated(shifted);
    }
    range
}

struct IdRemapper<'a> {
    decl_remap: &'a HashMap<DeclarationId, DeclarationId>,
    rt_remap: &'a HashMap<nir::RuntimeId, nir::RuntimeId>,
    base_temp: u32,
    temp_shift: i64,
    base_def_id: u32,
    def_id_shift: i64,
    base_exp_len: usize,
    exp_shift: i64,
}

impl IdRemapper<'_> {
    #[inline]
    fn is_identity(&self) -> bool {
        self.decl_remap.is_empty()
            && self.rt_remap.is_empty()
            && self.temp_shift == 0
            && self.def_id_shift == 0
            && self.exp_shift == 0
    }

    #[inline]
    fn decl_would_remap(&self, id: DeclarationId) -> bool {
        (id.package == u64::MAX - 1 && self.decl_remap.contains_key(&id))
            || (id.package == u64::MAX - 2 && self.temp_shift != 0 && id.local >= self.base_temp)
            || (id.package == n::IMPLICIT_RUNTIME_ENV_PACKAGE
                && self.rt_remap.contains_key(&nir::RuntimeId {
                    local: id.local,
                    instance: 0,
                }))
            || (self.def_id_shift != 0
                && id.package < u64::MAX - 16
                && id.local >= self.base_def_id)
    }

    #[inline]
    fn remap_decl(&self, id: &mut DeclarationId) {
        if id.package == u64::MAX - 1 {
            if let Some(&mapped) = self.decl_remap.get(id) {
                *id = mapped;
            }
        } else if id.package == u64::MAX - 2
            && self.temp_shift != 0
            && id.local >= self.base_temp
        {
            id.local = (i64::from(id.local) + self.temp_shift) as u32;
        } else if id.package == n::IMPLICIT_RUNTIME_ENV_PACKAGE {
            if let Some(&mapped) = self.rt_remap.get(&nir::RuntimeId {
                local: id.local,
                instance: 0,
            }) {
                id.local = mapped.local;
            }
        } else if self.def_id_shift != 0
            && id.package < u64::MAX - 16
            && id.local >= self.base_def_id
        {
            id.local = (i64::from(id.local) + self.def_id_shift) as u32;
        }
    }

    #[inline]
    fn remap_local(&self, id: &mut n::LocalId) {
        if self.temp_shift != 0 && id.owner == u32::MAX && id.index >= self.base_temp {
            id.index = (i64::from(id.index) + self.temp_shift) as u32;
        } else if id.owner == n::IMPLICIT_RUNTIME_ENV_OWNER
            && let Some(&mapped) = self.rt_remap.get(&nir::RuntimeId {
                local: id.index,
                instance: 0,
            })
        {
            id.index = mapped.local;
        }
    }

    #[inline]
    fn remap_runtime_id(&self, id: &mut nir::RuntimeId) {
        if let Some(&mapped) = self.rt_remap.get(id) {
            *id = mapped;
        }
    }

    #[inline]
    fn remap_source(&self, source: &mut n::SourceRange) {
        *source = shift_source_range(*source, self.base_exp_len, self.exp_shift);
    }

    fn remap_term(&mut self, ty: &mut Term) -> Result<(), Error> {
        if self.decl_remap.is_empty()
            && self.rt_remap.is_empty()
            && self.temp_shift == 0
            && self.def_id_shift == 0
        {
            return Ok(());
        }
        // Quick scan before cloning/rewriting: only rewrite terms that actually
        // contain a remapped `RuntimeId` or generated/temporary `DeclarationId`.
        if !self.term_needs_remap(ty) {
            return Ok(());
        }
        self.remap_term_in_place(ty)
    }

    fn term_needs_remap(&self, root: &Term) -> bool {
        let mut stack = vec![root];
        while let Some(term) = stack.pop() {
            match term {
                Term::Runtime(id) if self.rt_remap.contains_key(id) => return true,
                Term::FunctionValue { declaration, .. }
                | Term::Nominal { declaration, .. }
                | Term::Rigid { declaration, .. }
                    if self.decl_would_remap(*declaration) =>
                {
                    return true;
                }
                Term::ComptimeCall(call) if self.decl_would_remap(call.declaration) => {
                    return true;
                }
                Term::ClosureValue { .. } => return true,
                _ => {}
            }
            let _ = term.visit_children::<std::convert::Infallible>(|c| {
                stack.push(c);
                Ok(())
            });
        }
        false
    }

    fn remap_term_in_place(&mut self, term: &mut Term) -> Result<(), Error> {
        stacker::maybe_grow(256 * 1024, 2 * 1024 * 1024, || {
            self.remap_term_in_place_inner(term)
        })
    }

    fn remap_term_in_place_inner(&mut self, term: &mut Term) -> Result<(), Error> {
        match term {
            Term::Runtime(id) => self.remap_runtime_id(id),
            Term::FunctionValue {
                declaration,
                arguments,
            } => {
                self.remap_decl(declaration);
                for arg in arguments {
                    self.remap_term_in_place(arg)?;
                }
            }
            Term::ClosureValue { ty, body, captures } => {
                self.remap_term_in_place(ty)?;
                for cap in captures {
                    self.remap_term_in_place(cap)?;
                }
                let _ = body;
            }
            Term::RuntimeField { base, .. } => self.remap_term_in_place(base)?,
            Term::Tuple(items) | Term::TupleValue(items) | Term::ClosureContextValue(items) => {
                for item in items {
                    self.remap_term_in_place(item)?;
                }
            }
            Term::Optional(inner)
            | Term::Pointer(inner)
            | Term::Lift(inner)
            | Term::ComptimeFunction(inner)
            | Term::UnsafeFunction(inner)
            | Term::PureFunction(inner)
            | Term::NormalFormFunction(inner, _) => self.remap_term_in_place(inner)?,
            Term::Record(fields) | Term::RecordValue(fields) => {
                for (_, ty) in fields {
                    self.remap_term_in_place(ty)?;
                }
            }
            Term::Rigid { declaration, .. } => self.remap_decl(declaration),
            Term::Nominal {
                declaration,
                arguments,
            } => {
                self.remap_decl(declaration);
                for arg in arguments {
                    self.remap_term_in_place(arg)?;
                }
            }
            Term::NormalForm { arguments, .. }
            | Term::TraitObject { arguments, .. }
            | Term::ClosureSnapshot { arguments, .. } => {
                for arg in arguments {
                    self.remap_term_in_place(arg)?;
                }
            }
            Term::NominalValue { ty, fields, .. } => {
                self.remap_term_in_place(ty)?;
                for f in fields {
                    self.remap_term_in_place(f)?;
                }
            }
            Term::OptionalValue { ty, value } => {
                self.remap_term_in_place(ty)?;
                if let Some(v) = value {
                    self.remap_term_in_place(v)?;
                }
            }
            Term::ErrorValue { ty, label, value } => {
                self.remap_term_in_place(ty)?;
                if let Some(l) = label {
                    self.remap_term_in_place(l)?;
                }
                self.remap_term_in_place(value)?;
            }
            Term::Closure {
                environment,
                signature,
            } => {
                for e in environment {
                    self.remap_term_in_place(e)?;
                }
                self.remap_term_in_place(signature)?;
            }
            Term::ContextualClosure { context, signature } => {
                self.remap_term_in_place(context)?;
                self.remap_term_in_place(signature)?;
            }
            Term::Computation { effects, result } => {
                for op in effects {
                    for arg in &mut op.arguments {
                        self.remap_term_in_place(arg)?;
                    }
                }
                self.remap_term_in_place(result)?;
            }
            Term::Function { parameters, result } => {
                for p in parameters {
                    self.remap_term_in_place(&mut p.ty)?;
                }
                self.remap_term_in_place(result)?;
            }
            Term::ErrorResult { errors, result } => {
                for e in errors {
                    self.remap_term_in_place(e)?;
                }
                self.remap_term_in_place(result)?;
            }
            Term::DeferredErrorResult { errors, result } => {
                self.remap_term_in_place(errors)?;
                self.remap_term_in_place(result)?;
            }
            Term::FieldType { subject, field } => {
                self.remap_term_in_place(subject)?;
                self.remap_term_in_place(field)?;
            }
            Term::VariantFieldType {
                subject,
                variant,
                field,
            } => {
                self.remap_term_in_place(subject)?;
                self.remap_term_in_place(variant)?;
                self.remap_term_in_place(field)?;
            }
            Term::TupleAppend { tuple, element } => {
                self.remap_term_in_place(tuple)?;
                self.remap_term_in_place(element)?;
            }
            Term::ListConcat { ty, parts } => {
                self.remap_term_in_place(ty)?;
                for part in parts {
                    self.remap_term_in_place(part)?;
                }
            }
            Term::AssociatedType {
                arguments, subject, ..
            } => {
                for arg in arguments {
                    self.remap_term_in_place(arg)?;
                }
                self.remap_term_in_place(subject)?;
            }
            Term::MethodValue(method) => {
                for arg in &mut method.interface.arguments {
                    self.remap_term_in_place(arg)?;
                }
                self.remap_term_in_place(&mut method.subject)?;
                for arg in &mut method.method_arguments {
                    self.remap_term_in_place(arg)?;
                }
            }
            Term::AssociatedValue(assoc) => {
                for arg in &mut assoc.arguments {
                    self.remap_term_in_place(arg)?;
                }
                self.remap_term_in_place(&mut assoc.subject)?;
            }
            Term::AssociatedTypeCall(call) => {
                for arg in &mut call.arguments {
                    self.remap_term_in_place(arg)?;
                }
                self.remap_term_in_place(&mut call.subject)?;
                for arg in &mut call.call_arguments {
                    self.remap_term_in_place(arg)?;
                }
            }
            Term::ComptimeCall(call) => {
                self.remap_decl(&mut call.declaration);
                for arg in &mut call.type_arguments {
                    self.remap_term_in_place(arg)?;
                }
                for arg in &mut call.arguments {
                    self.remap_term_in_place(arg)?;
                }
                self.remap_term_in_place(&mut call.ty)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn remap_predicate(&mut self, pred: &mut n::TypePredicate) -> Result<(), Error> {
        match pred {
            n::TypePredicate::Bool(_)
            | n::TypePredicate::IntLe(..)
            | n::TypePredicate::IntCongruent { .. } => {}
            n::TypePredicate::Equal(l, r) => {
                self.remap_term(l)?;
                self.remap_term(r)?;
            }
            n::TypePredicate::Trait(req) => self.remap_trait_requirement(req)?,
            n::TypePredicate::Not(inner) => self.remap_predicate(inner)?,
            n::TypePredicate::And(items) | n::TypePredicate::Or(items) => {
                for item in items {
                    self.remap_predicate(item)?;
                }
            }
            n::TypePredicate::Kind(ty, _)
            | n::TypePredicate::NotSized(ty)
            | n::TypePredicate::InUniverse(ty, _)
            | n::TypePredicate::Qualified(ty, _)
            | n::TypePredicate::HasSlot { subject: ty, .. }
            | n::TypePredicate::HasHeadShape { subject: ty, .. }
            | n::TypePredicate::Matches { subject: ty, .. } => self.remap_term(ty)?,
            n::TypePredicate::HasField { subject, field } => {
                self.remap_term(subject)?;
                self.remap_term(field)?;
            }
            n::TypePredicate::Compatible { left, right, .. }
            | n::TypePredicate::BvUnsignedLe { left, right, .. }
            | n::TypePredicate::BvSignedLe { left, right, .. }
            | n::TypePredicate::RowSubset { left, right, .. }
            | n::TypePredicate::RowDisjoint { left, right, .. } => {
                self.remap_term(left)?;
                self.remap_term(right)?;
            }
            n::TypePredicate::Subtype { sub, sup } => {
                self.remap_term(sub)?;
                self.remap_term(sup)?;
            }
            n::TypePredicate::RowContains { row, .. } => {
                self.remap_term(row)?;
            }
            n::TypePredicate::PredicateCall {
                definition,
                arguments,
            } => {
                self.remap_decl(definition);
                for arg in arguments {
                    self.remap_term(arg)?;
                }
            }
        }
        Ok(())
    }

    fn remap_trait_requirement(&mut self, req: &mut n::TraitRequirement) -> Result<(), Error> {
        self.remap_term(&mut req.subject)?;
        for arg in &mut req.interface_arguments {
            self.remap_term(arg)?;
        }
        Ok(())
    }

    fn remap_expr(&mut self, expr: &mut n::Expr) -> Result<(), Error> {
        if self.is_identity() {
            return Ok(());
        }
        expr.rewrite_with(self)
    }

    fn remap_instance_key(&mut self, key: &mut generated_functions::InstanceKey) -> Result<(), Error> {
        for ty in &mut key.declaration_inputs {
            self.remap_term(ty)?;
        }
        for ty in key.ordinary_inputs.iter_mut().flatten() {
            self.remap_term(ty)?;
        }
        self.remap_term(&mut key.signature)?;
        Ok(())
    }

    fn remap_function(&mut self, func: &mut n::Function) -> Result<(), Error> {
        if self.is_identity() {
            return Ok(());
        }
        let iface = &mut func.interface;
        self.remap_decl(&mut iface.declaration);
        self.remap_source(&mut iface.source);
        self.remap_term(&mut iface.signature)?;
        for tp in &mut iface.type_parameters {
            self.remap_decl(tp);
        }
        if let Some(rtb) = &mut iface.result_type_binder {
            self.remap_decl(rtb);
        }
        for param in &mut iface.parameters {
            self.remap_local(param);
        }
        for ep in &mut iface.env_parameters {
            self.remap_decl(&mut ep.declaration);
            if let Some(rt) = &mut ep.runtime_id {
                self.remap_runtime_id(rt);
            }
            self.remap_local(&mut ep.binding);
            self.remap_term(&mut ep.ty)?;
        }
        if let Some(rb) = &mut iface.result_binding {
            self.remap_local(rb);
        }
        for snap in &mut iface.entry_snapshots {
            self.remap_local(&mut snap.parameter);
            self.remap_local(&mut snap.binding);
        }
        for pre in &mut iface.preconditions {
            self.remap_expr(pre)?;
        }
        for post in &mut iface.postconditions {
            self.remap_expr(post)?;
        }
        if let Some(outcomes) = &mut iface.outcomes {
            match outcomes {
                n::OutcomeContract::Unconditional { effect, source } => {
                    self.remap_source(source);
                    self.remap_expr(effect)?;
                }
                n::OutcomeContract::Conditional { cases, source } => {
                    self.remap_source(source);
                    for case in cases {
                        self.remap_source(&mut case.source);
                        if let Some(cond) = &mut case.condition {
                            self.remap_expr(cond)?;
                        }
                        self.remap_expr(&mut case.effect)?;
                    }
                }
            }
        }
        for target in &mut iface.result_reachability {
            self.remap_source(&mut target.source);
            self.remap_expr(&mut target.view)?;
        }
        for cap in &mut iface.capabilities {
            self.remap_trait_requirement(cap)?;
        }
        for req in &mut iface.requirements {
            self.remap_predicate(req)?;
        }
        for g in &mut iface.result_guarantees {
            self.remap_predicate(g)?;
        }
        for (_, def_expr) in &mut iface.defaults {
            self.remap_expr(def_expr)?;
        }
        self.remap_expr(&mut func.body)?;
        if !func.runtime_deliveries.is_empty() {
            let old = std::mem::take(&mut func.runtime_deliveries);
            for (mut rt, mut expr) in old {
                self.remap_runtime_id(&mut rt);
                self.remap_expr(&mut expr)?;
                func.runtime_deliveries.insert(rt, expr);
            }
        }
        Ok(())
    }

    fn remap_match_plan_key(&self, key: &mut n::MatchPlanKey) {
        if let Some(func) = &mut key.function {
            self.remap_decl(func);
        }
        self.remap_source(&mut key.source);
    }

    fn remap_binding_name(&self, name: &mut String) -> bool {
        if let Some(rest) = name.strip_prefix('_')
            && let Some((owner_str, idx_str)) = rest.split_once('_')
            && let (Ok(owner), Ok(index)) = (owner_str.parse::<u32>(), idx_str.parse::<u32>())
        {
            let mut local = n::LocalId { owner, index };
            let orig = local;
            self.remap_local(&mut local);
            if local != orig {
                *name = format!("_{}_{}", local.owner, local.index);
                return true;
            }
        }
        false
    }

    fn remap_match_plan(&mut self, plan: &mut n::MatchPlan) -> Result<(), Error> {
        if self.is_identity() {
            return Ok(());
        }
        self.remap_source(&mut plan.source);
        self.remap_term(&mut plan.scrutinee_type)?;
        if self.temp_shift != 0 || !self.rt_remap.is_empty() {
            for node in &mut plan.dag.nodes {
                let bindings = match node {
                    pattern_automata::DagNode::Bind { bindings, .. }
                    | pattern_automata::DagNode::GuardCheck { bindings, .. }
                    | pattern_automata::DagNode::Leaf { bindings, .. } => bindings,
                    pattern_automata::DagNode::Switch { .. }
                    | pattern_automata::DagNode::Fail => continue,
                };
                let mut changed = false;
                for binding in bindings.iter_mut() {
                    changed |= self.remap_binding_name(&mut binding.name);
                }
                if changed {
                    bindings.sort_by(|a, b| a.name.cmp(&b.name));
                }
            }
        }
        for view in plan.list_views.values_mut() {
            self.remap_term(&mut view.size_type)?;
            self.remap_term(&mut view.element_type)?;
            if let Some(rest) = &mut view.rest_type {
                self.remap_term(rest)?;
            }
            if let Some(m) = &mut view.length_method {
                self.remap_decl(m);
            }
            if let Some(m) = &mut view.element_method {
                self.remap_decl(m);
            }
            if let Some(m) = &mut view.rest_method {
                self.remap_decl(m);
            }
        }
        for cv in &mut plan.case_views {
            self.remap_decl(&mut cv.declaration);
            for b in &mut cv.bindings {
                self.remap_local(b);
            }
            self.remap_term(&mut cv.payload_type)?;
        }
        Ok(())
    }

    fn remap_stable_observation(&mut self, obs: &mut purity::StableObservation) -> Result<(), Error> {
        if self.is_identity() {
            return Ok(());
        }
        self.remap_source(&mut obs.source);
        self.remap_expr(&mut obs.value)?;
        if self.temp_shift != 0 && !obs.staged_parameters.is_empty() {
            let old = std::mem::take(&mut obs.staged_parameters);
            for mut b in old {
                self.remap_local(&mut b);
                obs.staged_parameters.insert(b);
            }
        }
        Ok(())
    }

    fn remap_enum(&mut self, def: &mut n::Enum) -> Result<(), Error> {
        self.remap_decl(&mut def.declaration);
        for tp in &mut def.type_parameters {
            self.remap_decl(tp);
        }
        for pt in &mut def.parameter_types {
            self.remap_term(pt)?;
        }
        for cap in &mut def.capabilities {
            self.remap_trait_requirement(cap)?;
        }
        for req in &mut def.requirements {
            self.remap_predicate(req)?;
        }
        for variant in &mut def.variants {
            for field in &mut variant.fields {
                self.remap_term(field)?;
            }
        }
        Ok(())
    }

    fn remap_formation_inputs(&mut self, inputs: &mut FormationInputs) -> Result<(), Error> {
        if self.is_identity() {
            return Ok(());
        }
        for term in &mut inputs.terms {
            self.remap_term(term)?;
        }
        for input in &mut inputs.ordinary_inputs {
            if let Some(term) = input {
                self.remap_term(term)?;
            }
        }
        if !inputs.deferred.is_empty() {
            let old = std::mem::take(&mut inputs.deferred);
            for mut decl in old {
                self.remap_decl(&mut decl);
                inputs.deferred.insert(decl);
            }
        }
        if !inputs.environment.is_empty() {
            let old = std::mem::take(&mut inputs.environment);
            for (decl, term) in &old {
                let mut decl = *decl;
                let mut term = term.clone();
                self.remap_decl(&mut decl);
                self.remap_term(&mut term)?;
                inputs.environment.insert(decl, term);
            }
        }
        Ok(())
    }
}

impl n::Rewriter for IdRemapper<'_> {
    type Error = Error;

    fn ty(&mut self, ty: &mut Term) -> Result<(), Self::Error> {
        self.remap_term(ty)
    }

    fn expression(&mut self, expr: &mut n::Expr) -> Result<bool, Self::Error> {
        self.remap_source(&mut expr.source);
        match &mut expr.kind {
            n::ExprKind::Local(id) | n::ExprKind::Break(id) | n::ExprKind::Continue(id) => {
                self.remap_local(id);
            }
            n::ExprKind::Let { binding, .. } => {
                self.remap_local(binding);
            }
            n::ExprKind::Loop { identity, .. } => {
                self.remap_local(identity);
            }
            n::ExprKind::Assign { place, .. }
            | n::ExprKind::BitAssign { place, .. }
            | n::ExprKind::BitUpdate { place, .. } => {
                self.remap_local(&mut place.root);
                for (owner, _) in &mut place.fields {
                    if let n::FieldOwner::Nominal(decl) = owner {
                        self.remap_decl(decl);
                    }
                }
            }
            n::ExprKind::Call {
                parameter_bindings, ..
            } => {
                for b in parameter_bindings {
                    self.remap_local(b);
                }
            }
            n::ExprKind::DynCall(call) => {
                for b in &mut call.parameter_bindings {
                    self.remap_local(b);
                }
            }
            n::ExprKind::Closure {
                parameters,
                captures,
                ..
            } => {
                for p in parameters {
                    self.remap_local(p);
                }
                for cap in captures {
                    self.remap_local(&mut cap.binding);
                }
            }
            n::ExprKind::Function(id)
            | n::ExprKind::FunctionInstance {
                declaration: id, ..
            }
            | n::ExprKind::ComptimeFunctionInstance {
                declaration: id, ..
            }
            | n::ExprKind::Variant {
                declaration: id, ..
            }
            | n::ExprKind::Record {
                declaration: id, ..
            }
            | n::ExprKind::Field {
                declaration: id, ..
            }
            | n::ExprKind::PointerField {
                declaration: id, ..
            } => {
                self.remap_decl(id);
            }
            n::ExprKind::WithTypeInputs { parameters, .. } => {
                for p in parameters {
                    self.remap_decl(p);
                }
            }
            n::ExprKind::PlannedFunctionInstance {
                declaration, plan, ..
            } => {
                self.remap_decl(declaration);
                if let Some(p) = plan {
                    for b in &mut p.bindings {
                        self.remap_local(b);
                    }
                }
            }
            n::ExprKind::NominalType {
                declaration,
                bindings,
                ..
            } => {
                self.remap_decl(declaration);
                if let Some(bs) = bindings {
                    for b in bs {
                        self.remap_local(b);
                    }
                }
            }
            n::ExprKind::CheckTypeAlias { bindings, .. } => {
                if let Some(bs) = bindings {
                    for b in bs {
                        self.remap_local(b);
                    }
                }
            }
            n::ExprKind::NormalFormType { plan: Some(p), .. } => {
                for b in &mut p.bindings {
                    self.remap_local(b);
                }
            }
            n::ExprKind::ApplyNormalForm {
                input_ids, plan, ..
            } => {
                for p in input_ids {
                    self.remap_decl(p);
                }
                if let Some(p) = plan {
                    for b in &mut p.bindings {
                        self.remap_local(b);
                    }
                }
            }
            n::ExprKind::PublishLocalDef { captures, .. } => {
                for (b, _) in captures {
                    self.remap_local(b);
                }
            }
            _ => {}
        }
        Ok(true)
    }

    fn pattern(&mut self, pattern: &mut n::Pattern) -> Result<(), Self::Error> {
        match pattern {
            n::Pattern::Binding { binding, .. } | n::Pattern::Observe { binding, .. } => {
                self.remap_local(binding);
            }
            n::Pattern::Variant { declaration, .. }
            | n::Pattern::NominalType { declaration, .. }
            | n::Pattern::Record { declaration, .. } => {
                self.remap_decl(declaration);
            }
            n::Pattern::Remap { bindings, .. } => {
                for (from, to) in bindings {
                    self.remap_local(from);
                    self.remap_local(to);
                }
            }
            n::Pattern::CodeEvidence { outputs } => {
                for (b, _) in outputs {
                    self.remap_local(b);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Bounded HIR expression weight estimator for Longest Processing Time (LPT)
/// scheduling so giant bodies launch immediately on idle cores.
fn hir_body_weight(package: &hir::Package<'_>, owner: OwnerId) -> usize {
    let Some(item) = package.item(owner) else {
        return 1;
    };
    let body_id = match &item.kind {
        ItemKind::Fn(_, body) | ItemKind::Case(_, body) => *body,
        _ => return 1,
    };
    let Some(body) = package.body(body_id) else {
        return 1;
    };
    let mut weight = 1usize;
    let mut stack = vec![body.value];
    let mut visited = 0usize;
    while let Some(expr) = stack.pop() {
        visited += 1;
        if visited >= 2048 {
            return weight.saturating_add(4096);
        }
        fn arg_expr<'h>(arg: &hir::common::Arg<'h>) -> &'h hir::Expr<'h> {
            match arg {
                hir::common::Arg::Positional(e)
                | hir::common::Arg::Named(_, e)
                | hir::common::Arg::Expand(e)
                | hir::common::Arg::Implicit(e)
                | hir::common::Arg::PostLambda(e) => *e,
            }
        }
        match &expr.kind {
            H::Block(b) | H::UnsafeBlock(b) | H::ComptimeBlock(b) => {
                weight += 1;
                stack.extend(b.stmts.iter());
                if let Some(e) = b.expr {
                    stack.push(e);
                }
            }
            H::Application(callee, args) | H::NFApplication(callee, args) => {
                weight += 4 + args.len();
                stack.push(callee);
                for arg in *args {
                    stack.push(arg_expr(arg));
                }
            }
            H::ExtendedApplication(callee, args) => {
                weight += 6 + args.len();
                stack.push(callee);
                for arg in *args {
                    stack.push(arg_expr(arg));
                }
            }
            H::Match(scrut, arms) | H::EffectHandle(scrut, arms) => {
                weight += 8 + arms.len() * 4;
                stack.push(scrut);
                for arm in *arms {
                    if let Some(g) = arm.guard {
                        stack.push(g);
                    }
                    stack.push(arm.body);
                }
            }
            H::InlineMatch(arms) => {
                weight += 10 + arms.len() * 4;
                for arm in *arms {
                    if let Some(g) = arm.guard {
                        stack.push(g);
                    }
                    stack.push(arm.body);
                }
            }
            H::When(arms) => {
                weight += 6 + arms.len() * 3;
                for arm in *arms {
                    if let Some(c) = arm.cond {
                        stack.push(c);
                    }
                    stack.push(arm.body);
                }
            }
            H::If(c, t, e) => {
                weight += 3;
                stack.push(c);
                stack.extend(t.stmts.iter());
                if let Some(te) = t.expr {
                    stack.push(te);
                }
                if let Some(ee) = e {
                    stack.push(ee);
                }
            }
            H::InlineIf {
                cond,
                then_expr,
                else_expr,
            } => {
                weight += 6;
                stack.push(cond);
                stack.push(then_expr);
                if let Some(ee) = else_expr {
                    stack.push(ee);
                }
            }
            H::Loop(b) => {
                weight += 6;
                stack.extend(b.stmts.iter());
                if let Some(be) = b.expr {
                    stack.push(be);
                }
            }
            H::For {
                guard, iter, body, ..
            } => {
                weight += 10;
                stack.push(iter);
                if let Some(g) = guard {
                    stack.push(g);
                }
                stack.extend(body.stmts.iter());
                if let Some(be) = body.expr {
                    stack.push(be);
                }
            }
            H::InlineFor { iter, body, .. } => {
                weight += 12;
                stack.push(iter);
                stack.push(body);
            }
            H::InlineControl(inner) => {
                weight += 6;
                stack.push(inner);
            }
            H::Let(decl) => {
                weight += 1;
                if let Some(init) = decl.init {
                    stack.push(init);
                }
            }
            H::Binary(_, l, r) | H::Assign(l, r) | H::AssignOp(_, l, r) => {
                weight += 1;
                stack.push(l);
                stack.push(r);
            }
            H::Index(base, args) => {
                weight += 2 + args.len();
                stack.push(base);
                for arg in *args {
                    stack.push(arg_expr(arg));
                }
            }
            H::Unary(_, v) | H::Projection(v, _) | H::Semi(v) | H::Return(Some(v)) => {
                weight += 1;
                stack.push(v);
            }
            H::Closure(_, _, body_id) => {
                weight += 8;
                if let Some(cb) = package.body(*body_id) {
                    stack.push(cb.value);
                }
            }
            H::ErrorHandle {
                value,
                before,
                arms,
                after,
            } => {
                weight += 6 + arms.len() * 3;
                stack.push(value);
                if let Some(b) = before {
                    stack.push(b.body);
                }
                for arm in *arms {
                    stack.push(arm.body);
                }
                if let Some(a) = after {
                    stack.push(a.body);
                }
            }
            _ => {
                weight += 1;
            }
        }
    }
    weight
}

/// Snapshot of base cursor/length values taken once before launching workers.
struct BaseCursors {
    epoch: required::RequiredWorldEpoch,
    def_id_next: u32,
    gen_next: u32,
    gen_res_len: usize,
    gen_bodies_len: usize,
    temp_binding: u32,
    runtime_id: u32,
    exp_len: usize,
    refinements_len: usize,
    warnings_len: usize,
    ordinary_len: usize,
    pending_default_stab_len: usize,
    pending_pred_stab_len: usize,
    published_local_impls_len: usize,
    published_local_templates_len: usize,
    checked_pattern_fns_len: usize,
    pending_refinements_len: usize,
    sig_type_uses_len: usize,
    volatile_count: usize,
    layout_align_count: usize,
    computed_scalar_len: usize,
    code_packet_len: usize,
    internal_ret_len: usize,
    default_behavior_len: usize,
    closed_const_regions_len: usize,
    pending_const_addr_len: usize,
    reflection_spans: (usize, usize, usize, usize, usize, usize),
    nullary_len: usize,
    observed_assoc_len: usize,
    required_steps: u64,
}

impl BaseCursors {
    fn capture(checker: &Checker<'_, '_>) -> Self {
        Self {
            epoch: checker.required_world_epoch(),
            def_id_next: checker.definition_identities.next(),
            gen_next: checker.generated_functions.next_identity(),
            gen_res_len: checker.generated_functions.reservations_len(),
            gen_bodies_len: checker.generated_functions.bodies_len(),
            temp_binding: checker.next_temporary_binding,
            runtime_id: checker.next_runtime_id,
            exp_len: checker.expansion_sources.len(),
            refinements_len: checker.refinements.len(),
            warnings_len: checker.warnings.len(),
            ordinary_len: checker.ordinary_behavior_functions.len(),
            pending_default_stab_len: checker.pending_default_stability.len(),
            pending_pred_stab_len: checker.pending_predicate_stability.len(),
            published_local_impls_len: checker.published_local_implementations.len(),
            published_local_templates_len: checker.published_local_method_templates.len(),
            checked_pattern_fns_len: checker.checked_pattern_functions.len(),
            pending_refinements_len: checker.pending_refinements.len(),
            sig_type_uses_len: checker.signature_type_uses.len(),
            volatile_count: checker.volatile_storage.entry_count(),
            layout_align_count: checker.layout_alignments.entry_count(),
            computed_scalar_len: checker.computed_scalar_packets.len(),
            code_packet_len: checker.code_packet_nominals.len(),
            internal_ret_len: checker.internal_return_empty_replacements.len(),
            default_behavior_len: checker.default_behavior_functions.len(),
            closed_const_regions_len: checker.closed_const_regions.len(),
            pending_const_addr_len: checker.pending_const_addresses.len(),
            reflection_spans: (
                checker.reflection_spans.structs.len(),
                checker.reflection_spans.struct_fields.len(),
                checker.reflection_spans.record_fields.len(),
                checker.reflection_spans.enums.len(),
                checker.reflection_spans.enum_variants.len(),
                checker.reflection_spans.enum_variant_fields.len(),
            ),
            nullary_len: checker.declared_theory.formed_nullary_nominals().len(),
            observed_assoc_len: checker.observed_associated_types.len(),
            required_steps: checker.required_steps,
        }
    }
}

struct BodyDelta {
    mutated_global_world: bool,
    steps_spent: u64,
    temp_binding_delta: u32,
    def_id_delta: u32,
    added_parameter_domains: Vec<(DeclarationId, Term)>,
    added_computed_scalar_packets: Vec<(DeclarationId, n::Enum)>,
    added_signature_type_uses: Vec<(Option<OwnerId>, bool, OwnerId, FormationInputs, Span)>,
    added_expansion_sources: Vec<n::ExpansionSource>,
    added_refinements: Option<(nir::refinements::Refinements, usize)>,
    added_reservations: Vec<(
        Arc<generated_functions::InstanceKey>,
        nir::function_parameters::Declaration,
    )>,
    added_generated_bodies: Vec<n::Function>,
    added_runtime_domains: Vec<(nir::RuntimeId, Term)>,
    added_global_origins: Vec<(GlobalRuntimeOrigin, nir::RuntimeId)>,
    added_global_deliveries: Vec<(nir::RuntimeId, n::Expr)>,
    added_match_plans: Vec<(n::MatchPlanKey, n::MatchPlan)>,
    added_safety_levels: Vec<(DeclarationId, n::SafetyLevel)>,
    added_safety_decreases: Vec<(DeclarationId, Vec<n::Expr>)>,
    added_predicate_roles: Vec<(n::SourceRange, n::PredicateRole)>,
    added_predicate_labels: Vec<(n::SourceRange, String)>,
    added_warnings: Vec<Warning>,
    added_delivered_types: Vec<(n::LocalId, (Arc<Term>, Span))>,
    added_pending_default_stability: Vec<purity::StableObservation>,
    added_pending_predicate_stability: Vec<purity::StableObservation>,
    added_contract_boundaries: Vec<(DeclarationId, n::ContractBoundary)>,
    added_tracked_build_keys: Vec<String>,
    added_list_pattern_infos: Vec<(n::LocalId, crate::automata::ListPatternInfo)>,
    added_range_pattern_infos: Vec<(n::LocalId, crate::automata::RangePatternInfo)>,
    added_bitvec_pattern_infos: Vec<(n::LocalId, crate::automata::BitVecPatternInfo)>,
    added_case_pattern_infos: Vec<(n::LocalId, crate::automata::CasePatternInfo)>,
    added_warned_bit_packed: Vec<(DeclarationId, Vec<Term>)>,
    added_warned_unreachable: Vec<(Option<DeclarationId>, n::SourceRange)>,
    added_validated_bit_packed: Vec<(DeclarationId, Vec<Term>)>,
    added_ordinary_behavior: Vec<n::Function>,
    added_closed_const_regions: Vec<(OwnerId, open_functions::CheckedRegions)>,
    added_default_behavior_functions: Vec<OwnerId>,
    added_observed_associated: Vec<(Term, nir::program::ObservedAssociatedType)>,
}

/// Pre-warm all lazy `OnceLock` and `RefCell` snapshots on `main` before
/// spawning worker threads so every worker shares the exact same `Arc` /
/// `SharedVec` allocations without recomputing or mutating `RefCell`s.
fn prewarm_base_checker(checker: &Checker<'_, '_>) {
    let _ = checker.declaration_paths();
    let _ = checker.short_name_counts();
    let _ = checker.clause_param_names();
    let _ = checker.early_inherent_index();
    let _ = checker.structs.values_snapshot();
    let _ = checker.enums.values_snapshot();
    let _ = checker.newtypes.values_snapshot();
    let _ = checker.alias_contracts.values_snapshot();
    let _ = checker.statics.values_snapshot();
    let _ = checker.checked_implementations.base_required_snapshot();
    let _ = checker.base_required_traits();
    let _ = checker.normal_form_metadata();
}

/// Fork a worker `Checker` in O(1) for the large read-only declaration tables.
fn fork_worker_checker<'a, 'h>(
    base: &Checker<'_, 'h>,
    package: &'a hir::Package<'h>,
    shared_pre_memo: Arc<RwLock<required::SharedPreWorldMemo>>,
    shared_open_cache: Arc<RwLock<SharedOpenCache>>,
) -> Box<Checker<'a, 'h>> {
    Box::new(Checker {
        declared_theory: base.declared_theory.clone(),
        source_declarations: base.source_declarations.rebind_package(package),
        definition_identities: base.definition_identities.fork_isolated(),
        delivered_types: base.delivered_types.clone(),
        target: base.target,
        protocols: base.protocols.clone(),
        comptime_callee_result: None,
        operand_scope: None,
        structural_result_context: None,
        package_identities: base.package_identities.clone(),
        package,
        effect_parents: base.effect_parents.clone(),
        signatures: base.signatures.clone(),
        open_functions: base.open_functions.clone(),
        open_trait_forwarders: base.open_trait_forwarders.clone(),
        active_open_definitions: BTreeSet::new(),
        observing_call_results: BTreeSet::new(),
        closed_const_regions: base.closed_const_regions.clone(),
        open_instantiation_depth: 0,
        open_instance: None,
        open_instance_capabilities: None,
        generated_functions: base.generated_functions.fork_shared(),
        comptime_fn_local_owners: base.comptime_fn_local_owners.clone(),
        local_type_bindings: BTreeMap::new(),
        local_def_template_bindings: BTreeMap::new(),
        local_def_clause_captures: BTreeMap::new(),
        local_def_clause_capture_locals: BTreeMap::new(),
        local_def_capture_types: BTreeMap::new(),
        local_def_instantiations: Vec::new(),
        published_local_implementations: base.published_local_implementations.clone(),
        published_local_method_templates: base.published_local_method_templates.clone(),
        ordinary_behavior_functions: base.ordinary_behavior_functions.clone(),
        checking_open_behavior: false,
        in_unreachable_open_code: false,
        checking_default_behavior: false,
        default_behavior_functions: base.default_behavior_functions.clone(),
        describing_open_spread: false,
        describing_open_call: false,
        ordinary_behavior_inputs: LocalBindings::default(),
        open_loop_transfers: BTreeMap::new(),
        pending_default_stability: base.pending_default_stability.clone(),
        pending_predicate_stability: base.pending_predicate_stability.clone(),
        active_signatures: BTreeSet::new(),
        refinements: base.refinements.clone(),
        definition_refinements: Default::default(),
        refinement_subjects: Vec::new(),
        pending_refinements: base.pending_refinements.clone(),
        executable_refinement_owner: None,
        interface_signatures: base.interface_signatures.clone(),
        self_types: base.self_types.clone(),
        self_containers: base.self_containers.clone(),
        trait_memberships: base.trait_memberships.clone(),
        interfaces_ready: base.interfaces_ready,
        member_phases: base.member_phases.clone(),
        packed_structs: base.packed_structs.clone(),
        packed_struct_sources: base.packed_struct_sources.clone(),
        bit_packed_validation_ready: base.bit_packed_validation_ready,
        validated_bit_packed_instances: base.validated_bit_packed_instances.clone(),
        warned_bit_packed_instances: base.warned_bit_packed_instances.clone_unlogged(),
        warned_unreachable_match_arms: base.warned_unreachable_match_arms.clone_unlogged(),
        warnings: base.warnings.clone(),
        volatile_storage: base.volatile_storage.clone(),
        layout_alignments: base.layout_alignments.clone(),
        match_plans: checking_attempts::UndoMatchPlans::from_plans(base.match_plans.clone_plans()),
        active_body_declaration: None,
        active_implicit_call_site: None,
        list_pattern_infos: base.list_pattern_infos.clone_unlogged(),
        range_pattern_infos: base.range_pattern_infos.clone_unlogged(),
        bitvec_pattern_infos: base.bitvec_pattern_infos.clone_unlogged(),
        case_pattern_infos: base.case_pattern_infos.clone_unlogged(),
        pattern_stable_cases: base.pattern_stable_cases.clone(),
        intrinsic_enums: base.intrinsic_enums.clone(),
        direct_passing_effects: base.direct_passing_effects.clone(),
        inherited_pure_methods: base.inherited_pure_methods.clone(),
        quote_fn_template_flags: base.quote_fn_template_flags.clone(),
        checked_quote_fn_arms: base.checked_quote_fn_arms.clone(),
        quote_fn_arms_by_template: base.quote_fn_arms_by_template.clone(),
        checked_pattern_functions: base.checked_pattern_functions.clone(),
        active_pattern_functions: BTreeSet::new(),
        pattern_fn_arm_targets: base.pattern_fn_arm_targets.clone(),
        internal_return_empty_replacements: base.internal_return_empty_replacements.clone(),
        definition_attributes: base.definition_attributes.clone(),
        member_attributes: base.member_attributes.clone(),
        attribute_demands: attributes::Demands::default(),
        allow_packed_pointer_projection: false,
        unsafe_depth: 0,
        active_early_inherent: BTreeSet::new(),
        checking_method_contract: false,
        pending_contract_projections: Vec::new(),
        checked_traits: Arc::clone(&base.checked_traits),
        checked_implementations: base.checked_implementations.fork_shared(),
        base_required_traits: std::sync::RwLock::new(
            base.base_required_traits
                .read()
                .ok()
                .and_then(|g| g.clone()),
        ),
        cached_normal_forms: std::sync::RwLock::new(
            base.cached_normal_forms
                .read()
                .ok()
                .and_then(|g| g.clone()),
        ),
        observed_associated_types: base.observed_associated_types.clone(),
        implementation_positions: base.implementation_positions.clone(),
        associated_initializers: base.associated_initializers.clone(),
        implementation_relationships: base.implementation_relationships.clone(),
        complementary_associated: base.complementary_associated.clone(),
        active_associated_values: BTreeSet::new(),
        selected_associated_initializer: None,
        active_associated_signatures: BTreeSet::new(),
        declaration_projection_depth: 0,
        associated_definition_equations: base.associated_definition_equations.clone(),
        associated_signature_values: base.associated_signature_values.clone(),
        implementation_index: base.implementation_index.fork_shared(),
        named_implementations: base.named_implementations.clone(),
        mounted_named_impls: base.mounted_named_impls.clone(),
        tracked_build_keys: base.tracked_build_keys.clone(),
        trait_parameter_types: base.trait_parameter_types.clone(),
        parameter_domain_owners: base.parameter_domain_owners.clone(),
        nominal_input_prefixes: base.nominal_input_prefixes.clone(),
        inherent_index: base.inherent_index.fork_shared(),
        type_parameters: base.type_parameters.clone(),
        normal_parameters: base.normal_parameters.clone(),
        normal_input_prefixes: base.normal_input_prefixes.clone(),
        lexical_input_domains: base.lexical_input_domains.clone(),
        lexical_input_plans: base.lexical_input_plans.clone(),
        lexical_source_protocols: base.lexical_source_protocols.rebind_package(package),
        lexical_dependency_steps: base.lexical_dependency_steps,
        callable_type_inputs: base.callable_type_inputs.clone(),
        open_staged_locals: BTreeSet::new(),
        open_member_locals: BTreeSet::new(),
        open_pending_callables: BTreeMap::new(),
        pending_initializer: None,
        signature_domains: base.signature_domains.clone(),
        default_input_scope: None,
        default_input_owner: None,
        requirements: base.requirements.clone(),
        result_guarantees: base.result_guarantees.clone(),
        program_requirements: base.program_requirements.clone(),
        program_postconditions: base.program_postconditions.clone(),
        program_decreases: base.program_decreases.clone(),
        program_outcomes: base.program_outcomes.clone(),
        contract_boundaries: base.contract_boundaries.clone(),
        safety_contracts: base.safety_contracts.clone(),
        in_program_predicate: 0,
        in_spec_context: 0,
        spec_functions: base.spec_functions.clone(),
        active_spec_functions: BTreeSet::new(),
        checked_runtime_functions: base.checked_runtime_functions.clone(),
        active_source_bodies: BTreeSet::new(),
        old_scope: None,
        tactic_frame: None,
        capabilities: base.capabilities.clone(),
        pending_type_uses: base.pending_type_uses.as_ref().map(|_| Vec::new()),
        signature_type_uses: base.signature_type_uses.clone(),
        checking_contract: false,
        numeric_defaults: true,
        signature_owner: None,
        open_definition_needs_instance: false,
        context: base.context.clone(),
        defaults: base.defaults.clone(),
        locals: LocalBindings::default(),
        code_values: LocalBindings::default(),
        any_result_code_locals: BTreeSet::new(),
        template_code_values: base.template_code_values.clone(),
        pattern_codes: LocalBindings::default(),
        pattern_quote_pending: None,
        pattern_generators: base.pattern_generators.clone(),
        code_generators: base.code_generators.clone(),
        checking_constructor_operands: None,
        data_consumers: base.data_consumers.clone(),
        data_consumer_depth: 0,
        code_method_captures: base.code_method_captures.clone(),
        code_method_targets: base.code_method_targets.clone(),
        code_packet_nominals: base.code_packet_nominals.clone(),
        computed_scalar_packets: base.computed_scalar_packets.clone(),
        generator_data: BTreeMap::new(),
        generator_cells: BTreeMap::new(),
        checking_code_generator: false,
        observing_factory_bodies: BTreeSet::new(),
        generator_schema_step: None,
        generator_layouts: None,
        generator_schema_invalidated: false,
        abstract_code_dependencies: BTreeMap::new(),
        in_code_body: false,
        inline_selection: None,
        inline_match_input: None,
        in_unselected_inline: false,
        unselected_prior_negations: Vec::new(),
        in_unresolved_inline_branch: false,
        dependent_result_instantiation: false,
        dependent_signature_instantiation: false,
        quote_holes: BTreeSet::new(),
        code_construction_depth: 0,
        expansion_sources: base.expansion_sources.clone(),
        aliases: base.aliases.clone(),
        completed_aliases: base.completed_aliases.clone(),
        checked_alias_definitions: base.checked_alias_definitions.clone(),
        abstract_alias_types: base.abstract_alias_types.clone(),
        alias_substitution: DeclarationBindings::default(),
        alias_value_bindings: DeclarationBindings::default(),
        default_template_inputs: DeclarationBindings::default(),
        normal_default_bindings: DeclarationBindings::default(),
        definition_inputs: base.definition_inputs.clone(),
        prepared_template_applications: base.prepared_template_applications.clone(),
        forbidden_default_inputs: BTreeSet::new(),
        next_temporary_binding: base.next_temporary_binding,
        alias_expression_budget: base.alias_expression_budget,
        alias_scopes: base.alias_scopes.clone(),
        constants: base.constants.clone(),
        active_constants: BTreeSet::new(),
        active_nominals: BTreeSet::new(),
        active_required: BTreeSet::new(),
        required_entry_call: None,
        active_contracts: BTreeSet::new(),
        active_function_defaults: BTreeSet::new(),
        active_type_defaults: BTreeSet::new(),
        default_uses: base.default_uses.clone(),
        contract_uses: base.contract_uses.clone(),
        required_steps: base.required_steps,
        member_sources: base.member_sources.clone(),
        input_facts: Default::default(),
        in_required_comptime: false,
        in_staged_input: false,
        preparing_inputs: None,
        pending_spread_inputs: BTreeMap::new(),
        observing_type: false,
        control: control::Context::default(),
        optional_branch_probe_budget: base.optional_branch_probe_budget,
        probing_optional_branch: false,
        optional_target_probe: None,
        effect_environment: None,
        effect_resume_result: None,
        preserve_effect_value: false,
        captures: Vec::new(),
        structs: base.structs.fork_shared(),
        statics: base.statics.fork_shared(),
        active_statics: BTreeSet::new(),
        newtypes: base.newtypes.fork_shared(),
        alias_contracts: base.alias_contracts.fork_shared(),
        enums: base.enums.fork_shared(),
        enum_sources: base.enum_sources.clone(),
        field_defaults: base.field_defaults.clone(),
        active_defaults: BTreeSet::new(),
        immutable: BTreeSet::new(),
        next_runtime_id: base.next_runtime_id,
        runtime_domains: base.runtime_domains.clone(),
        global_runtime_origin_ids: base.global_runtime_origin_ids.clone(),
        global_runtime_deliveries: base.global_runtime_deliveries.clone(),
        pending_const_addresses: base.pending_const_addresses.clone(),
        pending_const_address_ids: base.pending_const_address_ids.clone(),
        pending_const_address_expectations: base.pending_const_address_expectations.clone(),
        local_runtime_origins: Default::default(),
        local_runtime_deliveries: BTreeMap::new(),
        local_write_versions: BTreeMap::new(),
        active_env_parameters: BTreeMap::new(),
        package_metadata: base.package_metadata.clone(),
        declaration_paths: Arc::clone(&base.declaration_paths),
        short_name_counts: Arc::clone(&base.short_name_counts),
        clause_param_names: Arc::clone(&base.clause_param_names),
        local_type_views: LocalBindings::default(),
        alias_type_views: base.alias_type_views.clone(),
        reflection_spans: base.reflection_spans.clone(),
        verified_upstream_packages: base.verified_upstream_packages.clone(),
        cached_upstream_bodies: base.cached_upstream_bodies.clone(),
        incremental_jobs: base.incremental_jobs,
        flow_verified_required_functions: base.flow_verified_required_functions.clone(),
        checked_required_functions: base.checked_required_functions.clone(),
        pre_world_pure_memo: required::PreWorldPureMemo::with_shared(shared_pre_memo),
        open_instance_stash: HashMap::new(),
        open_instance_stash_epoch: base.open_instance_stash_epoch,
        shared_open_cache: Some(shared_open_cache),
        early_inherent_index: Arc::clone(&base.early_inherent_index),
    })
}

struct WorkerCheckpoints {
    gen_cp: generated_functions::Checkpoint,
    mp_cp: checking_attempts::UndoCheckpoint,
    mp_log: usize,
    list_cp: checking_attempts::UndoCheckpoint,
    list_log: usize,
    range_cp: checking_attempts::UndoCheckpoint,
    range_log: usize,
    bitvec_cp: checking_attempts::UndoCheckpoint,
    bitvec_log: usize,
    case_cp: checking_attempts::UndoCheckpoint,
    case_log: usize,
    warn_bp_cp: checking_attempts::UndoCheckpoint,
    warn_bp_log: usize,
    warn_unr_cp: checking_attempts::UndoCheckpoint,
    warn_unr_log: usize,
}

fn begin_worker_item(worker: &mut Checker<'_, '_>) -> WorkerCheckpoints {
    let gen_cp = worker.generated_functions.checkpoint();
    let mp_log = worker.match_plans.log_len();
    let mp_cp = worker.match_plans.checkpoint();
    let list_log = worker.list_pattern_infos.log_len();
    let list_cp = worker.list_pattern_infos.checkpoint();
    let range_log = worker.range_pattern_infos.log_len();
    let range_cp = worker.range_pattern_infos.checkpoint();
    let bitvec_log = worker.bitvec_pattern_infos.log_len();
    let bitvec_cp = worker.bitvec_pattern_infos.checkpoint();
    let case_log = worker.case_pattern_infos.log_len();
    let case_cp = worker.case_pattern_infos.checkpoint();
    let warn_bp_log = worker.warned_bit_packed_instances.log_len();
    let warn_bp_cp = worker.warned_bit_packed_instances.checkpoint();
    let warn_unr_log = worker.warned_unreachable_match_arms.log_len();
    let warn_unr_cp = worker.warned_unreachable_match_arms.checkpoint();
    WorkerCheckpoints {
        gen_cp,
        mp_cp,
        mp_log,
        list_cp,
        list_log,
        range_cp,
        range_log,
        bitvec_cp,
        bitvec_log,
        case_cp,
        case_log,
        warn_bp_cp,
        warn_bp_log,
        warn_unr_cp,
        warn_unr_log,
    }
}

fn capture_and_reset_worker(
    worker: &mut Checker<'_, '_>,
    base: &Checker<'_, '_>,
    cursors: &BaseCursors,
    cp: WorkerCheckpoints,
    allow_open_owner: Option<OwnerId>,
    self_decl_id: DeclarationId,
) -> BodyDelta {
    let mut mutate_reason: Option<&'static str> = None;
    let mut flag_mut = |cond: bool, reason: &'static str| {
        if cond && mutate_reason.is_none() {
            mutate_reason = Some(reason);
        }
        cond
    };
    let mut mutated_global_world = flag_mut(!worker.structs.map_ptr_eq(&base.structs), "structs")
        | flag_mut(!worker.newtypes.map_ptr_eq(&base.newtypes), "newtypes")
        | flag_mut(
            !worker.alias_contracts.map_ptr_eq(&base.alias_contracts),
            "alias_contracts",
        )
        | flag_mut(!worker.statics.map_ptr_eq(&base.statics), "statics")
        | flag_mut(
            !worker
                .checked_implementations
                .items_ptr_eq(&base.checked_implementations),
            "checked_implementations",
        )
        | flag_mut(
            !Arc::ptr_eq(&worker.checked_traits, &base.checked_traits),
            "checked_traits",
        )
        | flag_mut(
            !worker
                .implementation_index
                .entries_unchanged_from(&base.implementation_index),
            "implementation_index",
        )
        | flag_mut(
            !worker
                .inherent_index
                .entries_unchanged_from(&base.inherent_index),
            "inherent_index",
        )
        | flag_mut(!worker.signatures.ptr_eq(&base.signatures), "signatures")
        | flag_mut(!worker.constants.ptr_eq(&base.constants), "constants")
        | flag_mut(!worker.defaults.ptr_eq(&base.defaults), "defaults")
        | flag_mut(
            !worker.member_attributes.ptr_eq(&base.member_attributes),
            "member_attributes",
        )
        | flag_mut(
            !worker.type_parameters.ptr_eq(&base.type_parameters),
            "type_parameters",
        )
        | flag_mut(
            worker.published_local_implementations.len() != cursors.published_local_impls_len,
            "published_local_implementations",
        )
        | flag_mut(
            worker.published_local_method_templates.len() != cursors.published_local_templates_len,
            "published_local_method_templates",
        )
        | flag_mut(
            worker.checked_pattern_functions.len() != cursors.checked_pattern_fns_len,
            "checked_pattern_functions",
        )
        | flag_mut(
            worker.pending_refinements.len() != cursors.pending_refinements_len,
            "pending_refinements",
        )
        | flag_mut(
            worker.volatile_storage.entry_count() != cursors.volatile_count,
            "volatile_storage",
        )
        | flag_mut(
            worker.layout_alignments.entry_count() != cursors.layout_align_count,
            "layout_alignments",
        )
        | flag_mut(
            worker.code_packet_nominals.len() != cursors.code_packet_len,
            "code_packet_nominals",
        )
        | flag_mut(
            worker.internal_return_empty_replacements.len() != cursors.internal_ret_len,
            "internal_return_empty_replacements",
        )
        | flag_mut(
            worker.pending_const_addresses.len() != cursors.pending_const_addr_len,
            "pending_const_addresses",
        )
        | flag_mut(
            worker.declared_theory.formed_nullary_nominals().len() != cursors.nullary_len,
            "formed_nullary_nominals",
        )
        | flag_mut(
            (
                worker.reflection_spans.structs.len(),
                worker.reflection_spans.struct_fields.len(),
                worker.reflection_spans.record_fields.len(),
                worker.reflection_spans.enums.len(),
                worker.reflection_spans.enum_variants.len(),
                worker.reflection_spans.enum_variant_fields.len(),
            ) != cursors.reflection_spans,
            "reflection_spans",
        );

    // Check `enums` & `computed_scalar_packets`: if the ONLY additions to
    // `worker.enums` are freshly minted `<computed-scalar-packet>` enums
    // (`package == u64::MAX - 2`, `local >= cursors.temp_binding`), capture
    // them in the delta and reset `worker.enums` / `declared_theory` cleanly.
    let mut added_computed_scalar_packets = Vec::new();
    if !worker.enums.map_ptr_eq(&base.enums)
        || worker.computed_scalar_packets.len() != cursors.computed_scalar_len
    {
        let mut new_packets = Vec::new();
        for &decl in &worker.computed_scalar_packets {
            if !base.computed_scalar_packets.contains(&decl) {
                new_packets.push(decl);
            }
        }
        let all_packet_enums = !new_packets.is_empty()
            && worker.enums.len() == base.enums.len() + new_packets.len()
            && new_packets.iter().all(|decl| {
                decl.package == u64::MAX - 2
                    && decl.local >= cursors.temp_binding
                    && !base.enums.contains_key(decl)
                    && worker.enums.contains_key(decl)
            });
        if all_packet_enums {
            new_packets.sort_unstable();
            for decl in new_packets {
                if let Some(def) = worker.enums.get(&decl) {
                    added_computed_scalar_packets.push((decl, def.clone()));
                }
                worker.computed_scalar_packets.remove(&decl);
            }
            worker.enums = base.enums.fork_shared();
            worker.declared_theory = base.declared_theory.clone();
        } else if worker.enums.len() == base.enums.len()
            && worker.computed_scalar_packets.len() == cursors.computed_scalar_len
        {
            // E.g. temporary local enum inserted & rolled back via overlay: restore shared Arc.
            worker.enums = base.enums.fork_shared();
            worker.declared_theory = base.declared_theory.clone();
        } else {
            mutated_global_world |= flag_mut(true, "enums");
        }
    }

    // Check `definition_identities` & newly minted `parameter_domains`
    // (e.g. `mint_branch_rigid`, `fresh_type_binder`, `fresh_value_binder`).
    let def_id_delta = worker
        .definition_identities
        .next()
        .saturating_sub(cursors.def_id_next);
    if def_id_delta > 0 {
        worker.definition_identities = base.definition_identities.fork_isolated();
    }
    let mut added_parameter_domains = Vec::new();
    let param_domains_changed = !worker
        .implementation_index
        .parameter_domains_ptr_eq(&base.implementation_index)
        || !worker
            .inherent_index
            .parameter_domains_ptr_eq(&base.inherent_index);
    if param_domains_changed {
        let base_pd = base.implementation_index.parameter_domains();
        let worker_pd = worker.implementation_index.parameter_domains();
        let mut only_fresh = worker_pd.len() >= base_pd.len();
        if only_fresh {
            for (decl, domain) in worker_pd {
                if !base_pd.contains_key(decl) {
                    if decl.package < u64::MAX - 16 && decl.local >= cursors.def_id_next {
                        added_parameter_domains.push((*decl, domain.clone()));
                    } else {
                        only_fresh = false;
                        break;
                    }
                }
            }
            if worker_pd.len() != base_pd.len() + added_parameter_domains.len() {
                only_fresh = false;
            }
        }
        if only_fresh {
            added_parameter_domains.sort_by_key(|(decl, _)| *decl);
            worker.implementation_index = base.implementation_index.fork_shared();
            worker.inherent_index = base.inherent_index.fork_shared();
        } else {
            added_parameter_domains.clear();
            mutated_global_world |= flag_mut(true, "parameter_domains");
        }
    }

    let added_signature_type_uses = if worker.signature_type_uses.len() > cursors.sig_type_uses_len
    {
        worker
            .signature_type_uses
            .drain(cursors.sig_type_uses_len..)
            .collect()
    } else {
        Vec::new()
    };

    if allow_open_owner.is_some() {
        if !worker.open_functions.ptr_eq(&base.open_functions)
            && worker.open_functions.len() != base.open_functions.len()
        {
            mutated_global_world |= flag_mut(true, "open_functions_len");
        }
    } else if !worker.open_functions.ptr_eq(&base.open_functions) {
        mutated_global_world |= flag_mut(true, "open_functions_in_source");
    }

    let steps_spent = cursors.required_steps.saturating_sub(worker.required_steps);
    let temp_binding_delta = worker
        .next_temporary_binding
        .saturating_sub(cursors.temp_binding);

    let added_expansion_sources = if worker.expansion_sources.len() > cursors.exp_len {
        worker.expansion_sources.drain(cursors.exp_len..).collect()
    } else {
        Vec::new()
    };

    let added_refinements = if worker.refinements.len() > cursors.refinements_len {
        let end = worker.refinements.len();
        let snapshot = worker.refinements.clone();
        worker.refinements = base.refinements.clone();
        Some((snapshot, end))
    } else {
        None
    };

    let added_reservations = worker
        .generated_functions
        .reservations_since(cursors.gen_res_len)
        .to_vec();
    let added_generated_bodies = worker
        .generated_functions
        .bodies_since(cursors.gen_bodies_len)
        .to_vec();

    // Collect newly added safety levels/decreases for self + generated bodies.
    let mut added_safety_levels = Vec::new();
    let mut added_safety_decreases = Vec::new();
    let mut candidate_decls: Vec<DeclarationId> = Vec::with_capacity(added_generated_bodies.len() + 1);
    candidate_decls.push(self_decl_id);
    for func in &added_generated_bodies {
        candidate_decls.push(func.declaration);
    }
    if worker.safety_contracts.levels.len() != base.safety_contracts.levels.len() {
        for &decl in &candidate_decls {
            if !base.safety_contracts.levels.contains_key(&decl)
                && let Some(&level) = worker.safety_contracts.levels.get(&decl)
            {
                added_safety_levels.push((decl, level));
                worker.safety_contracts.levels.remove(&decl);
            }
        }
        if worker.safety_contracts.levels.len() != base.safety_contracts.levels.len() {
            mutated_global_world |= flag_mut(true, "safety_levels");
            worker.safety_contracts.levels = base.safety_contracts.levels.clone();
        }
    }
    if worker.safety_contracts.decreases.len() != base.safety_contracts.decreases.len() {
        for &decl in &candidate_decls {
            if !base.safety_contracts.decreases.contains_key(&decl)
                && let Some(dec) = worker.safety_contracts.decreases.remove(&decl)
            {
                added_safety_decreases.push((decl, dec));
            }
        }
        if worker.safety_contracts.decreases.len() != base.safety_contracts.decreases.len() {
            mutated_global_world |= flag_mut(true, "safety_decreases");
            worker.safety_contracts.decreases = base.safety_contracts.decreases.clone();
        }
    }
    let mut added_predicate_roles = Vec::new();
    if worker.safety_contracts.predicate_roles.len() != base.safety_contracts.predicate_roles.len() {
        for (&site, &role) in &worker.safety_contracts.predicate_roles {
            if !base.safety_contracts.predicate_roles.contains_key(&site) {
                added_predicate_roles.push((site, role));
            }
        }
        for &(site, _) in &added_predicate_roles {
            worker.safety_contracts.predicate_roles.remove(&site);
        }
    }
    let mut added_predicate_labels = Vec::new();
    if worker.safety_contracts.predicate_labels.len()
        != base.safety_contracts.predicate_labels.len()
    {
        for (&site, label) in &worker.safety_contracts.predicate_labels {
            if !base.safety_contracts.predicate_labels.contains_key(&site) {
                added_predicate_labels.push((site, label.clone()));
            }
        }
        for (site, _) in &added_predicate_labels {
            worker.safety_contracts.predicate_labels.remove(site);
        }
    }

    // Collect newly added runtime domains and global runtime origins/deliveries.
    let mut added_runtime_domains = Vec::new();
    let mut added_global_origins = Vec::new();
    let mut added_global_deliveries = Vec::new();
    if worker.next_runtime_id > cursors.runtime_id {
        let min_local = cursors.runtime_id;
        let to_remove: Vec<nir::RuntimeId> = worker
            .runtime_domains
            .keys()
            .copied()
            .filter(|id| id.local >= min_local)
            .collect();
        for id in to_remove {
            if let Some(ty) = worker.runtime_domains.remove(&id) {
                added_runtime_domains.push((id, ty));
            }
        }
        if worker.global_runtime_origin_ids.len() > base.global_runtime_origin_ids.len() {
            worker.global_runtime_origin_ids.retain(|origin, id| {
                if id.local >= min_local {
                    added_global_origins.push((origin.clone(), *id));
                    false
                } else {
                    true
                }
            });
            added_global_origins.sort_by_key(|(_, id)| *id);
        }
        if worker.global_runtime_deliveries.len() > base.global_runtime_deliveries.len() {
            let del_keys: Vec<nir::RuntimeId> = worker
                .global_runtime_deliveries
                .keys()
                .copied()
                .filter(|id| id.local >= min_local)
                .collect();
            for id in del_keys {
                if let Some(expr) = worker.global_runtime_deliveries.remove(&id) {
                    added_global_deliveries.push((id, expr));
                }
            }
        }
        worker
            .implementation_index
            .truncate_runtime_domains_from(min_local);
        worker
            .inherent_index
            .truncate_runtime_domains_from(min_local);
        worker.next_runtime_id = cursors.runtime_id;
    }

    let added_match_plans = worker.match_plans.written_entries_since(cp.mp_log);
    let added_list_pattern_infos = worker.list_pattern_infos.new_entries_since(cp.list_log);
    let added_range_pattern_infos = worker.range_pattern_infos.new_entries_since(cp.range_log);
    let added_bitvec_pattern_infos = worker.bitvec_pattern_infos.new_entries_since(cp.bitvec_log);
    let added_case_pattern_infos = worker.case_pattern_infos.new_entries_since(cp.case_log);
    let added_warned_bit_packed = worker
        .warned_bit_packed_instances
        .new_entries_since(cp.warn_bp_log);
    let added_warned_unreachable = worker
        .warned_unreachable_match_arms
        .new_entries_since(cp.warn_unr_log);

    let added_warnings = if worker.warnings.len() > cursors.warnings_len {
        worker.warnings.drain(cursors.warnings_len..).collect()
    } else {
        Vec::new()
    };
    let added_ordinary_behavior =
        if worker.ordinary_behavior_functions.len() > cursors.ordinary_len {
            worker
                .ordinary_behavior_functions
                .drain(cursors.ordinary_len..)
                .collect()
        } else {
            Vec::new()
        };
    let added_pending_default_stability =
        if worker.pending_default_stability.len() > cursors.pending_default_stab_len {
            worker
                .pending_default_stability
                .drain(cursors.pending_default_stab_len..)
                .collect()
        } else {
            Vec::new()
        };
    let added_pending_predicate_stability =
        if worker.pending_predicate_stability.len() > cursors.pending_pred_stab_len {
            worker
                .pending_predicate_stability
                .drain(cursors.pending_pred_stab_len..)
                .collect()
        } else {
            Vec::new()
        };

    let mut added_delivered_types = Vec::new();
    if worker.delivered_types.len() > base.delivered_types.len() {
        let keys: Vec<_> = worker
            .delivered_types
            .keys()
            .copied()
            .filter(|k| !base.delivered_types.contains_key(k))
            .collect();
        for k in keys {
            if let Some(v) = worker.delivered_types.remove(&k) {
                added_delivered_types.push((k, v));
            }
        }
    }
    let mut added_contract_boundaries = Vec::new();
    if worker.contract_boundaries.len() > base.contract_boundaries.len() {
        let keys: Vec<_> = worker
            .contract_boundaries
            .keys()
            .copied()
            .filter(|k| !base.contract_boundaries.contains_key(k))
            .collect();
        for k in keys {
            if let Some(v) = worker.contract_boundaries.remove(&k) {
                added_contract_boundaries.push((k, v));
            }
        }
    }
    let mut added_tracked_build_keys = Vec::new();
    if worker.tracked_build_keys.len() > base.tracked_build_keys.len() {
        let keys: Vec<_> = worker
            .tracked_build_keys
            .iter()
            .filter(|k| !base.tracked_build_keys.contains(*k))
            .cloned()
            .collect();
        for k in keys {
            worker.tracked_build_keys.remove(&k);
            added_tracked_build_keys.push(k);
        }
    }
    let mut added_validated_bit_packed = Vec::new();
    if worker.validated_bit_packed_instances.len() > base.validated_bit_packed_instances.len() {
        let keys: Vec<_> = worker
            .validated_bit_packed_instances
            .iter()
            .filter(|k| !base.validated_bit_packed_instances.contains(*k))
            .cloned()
            .collect();
        for k in keys {
            worker.validated_bit_packed_instances.remove(&k);
            added_validated_bit_packed.push(k);
        }
    }
    let mut added_closed_const_regions = Vec::new();
    if worker.closed_const_regions.len() > cursors.closed_const_regions_len {
        let keys: Vec<_> = worker
            .closed_const_regions
            .keys()
            .copied()
            .filter(|k| !base.closed_const_regions.contains_key(k))
            .collect();
        for k in keys {
            if let Some(v) = worker.closed_const_regions.remove(&k) {
                added_closed_const_regions.push((k, v));
            }
        }
    }
    let mut added_default_behavior_functions = Vec::new();
    if worker.default_behavior_functions.len() > cursors.default_behavior_len {
        let keys: Vec<_> = worker
            .default_behavior_functions
            .iter()
            .copied()
            .filter(|k| !base.default_behavior_functions.contains(k))
            .collect();
        for k in keys {
            worker.default_behavior_functions.remove(&k);
            added_default_behavior_functions.push(k);
        }
    }
    let mut added_observed_associated = Vec::new();
    if worker.observed_associated_types.len() > cursors.observed_assoc_len {
        let base_entries: HashSet<(&Term, DeclarationId, &Term)> = base
            .observed_associated_types
            .raw_entries()
            .map(|(proj, fact, _)| (proj, fact.implementation, &fact.result))
            .collect();
        for (proj, fact, conflict) in worker.observed_associated_types.raw_entries() {
            if conflict.is_some() {
                mutated_global_world |= flag_mut(true, "observed_associated_conflict");
                break;
            }
            if !base_entries.contains(&(proj, fact.implementation, &fact.result)) {
                added_observed_associated.push((
                    proj.clone(),
                    n::ObservedAssociatedType {
                        implementation: fact.implementation,
                        arguments: fact.arguments.clone(),
                        program: fact.program.clone(),
                        result: fact.result.clone(),
                        source: fact.source,
                    },
                ));
            }
        }
        worker.observed_associated_types = base.observed_associated_types.clone();
    }

    // Roll back O(delta) undo logs and reset cursors for the next work item.
    let local_ids_rolled_back = !added_reservations.is_empty()
        || !added_generated_bodies.is_empty()
        || !added_runtime_domains.is_empty()
        || !added_expansion_sources.is_empty()
        || temp_binding_delta > 0
        || def_id_delta > 0
        || !added_computed_scalar_packets.is_empty();
    worker
        .generated_functions
        .reset_to_checkpoint(cp.gen_cp, cursors.gen_next);
    worker.match_plans.rollback(cp.mp_cp);
    worker.list_pattern_infos.rollback(cp.list_cp);
    worker.range_pattern_infos.rollback(cp.range_cp);
    worker.bitvec_pattern_infos.rollback(cp.bitvec_cp);
    worker.case_pattern_infos.rollback(cp.case_cp);
    worker.warned_bit_packed_instances.rollback(cp.warn_bp_cp);
    worker.warned_unreachable_match_arms.rollback(cp.warn_unr_cp);
    worker.next_temporary_binding = cursors.temp_binding;
    worker.required_steps = cursors.required_steps;
    worker.open_instance_stash.clear();

    // Reset per-item checking scratch state so an item (whether Ok or Err)
    // can never leak lexical bindings, PTC context, or rolled-back-ID caches
    // into subsequent items processed by the same worker thread.
    worker.context = base.context.clone();
    worker.signature_owner = None;
    worker.active_body_declaration = None;
    worker.active_implicit_call_site = None;
    worker.checking_open_behavior = false;
    worker.checking_default_behavior = false;
    worker.in_unreachable_open_code = false;
    worker.open_instance = None;
    worker.open_instance_capabilities = None;
    worker.open_instantiation_depth = 0;
    worker.locals = LocalBindings::default();
    worker.code_values = LocalBindings::default();
    worker.pattern_codes = LocalBindings::default();
    worker.local_type_views = LocalBindings::default();
    worker.input_facts = Default::default();
    worker.alias_substitution = DeclarationBindings::default();
    worker.alias_value_bindings = DeclarationBindings::default();
    worker.default_template_inputs = DeclarationBindings::default();
    worker.normal_default_bindings = DeclarationBindings::default();
    worker.local_type_bindings.clear();
    worker.open_staged_locals.clear();
    worker.open_member_locals.clear();
    worker.open_pending_callables.clear();
    worker.immutable.clear();
    worker.captures.clear();
    worker.local_runtime_origins = Default::default();
    worker.local_runtime_deliveries.clear();
    worker.local_write_versions.clear();
    worker.active_env_parameters.clear();
    worker.control = control::Context::default();
    worker.pending_type_uses = base.pending_type_uses.as_ref().map(|_| Vec::new());
    worker.definition_refinements = Default::default();
    worker.refinement_subjects.clear();
    worker.in_required_comptime = false;
    worker.in_staged_input = false;
    worker.in_code_body = false;
    worker.unsafe_depth = 0;
    worker.numeric_defaults = true;
    worker.checking_contract = false;
    worker.in_program_predicate = 0;
    worker.in_spec_context = 0;
    if local_ids_rolled_back {
        // Evict worker-local memo entries that may contain rolled-back generated
        // or runtime IDs; shared L2 (`SharedPreWorldMemo`) only stores closed
        // `no_gen` entries and remains warm across all workers.
        worker.pre_world_pure_memo.clear_local();
        if worker.checked_required_functions.len() != base.checked_required_functions.len() {
            worker.checked_required_functions = base.checked_required_functions.clone();
        }
        if worker.flow_verified_required_functions.len()
            != base.flow_verified_required_functions.len()
        {
            worker.flow_verified_required_functions = base.flow_verified_required_functions.clone();
        }
        if worker.completed_aliases.len() != base.completed_aliases.len() {
            worker.completed_aliases = base.completed_aliases.clone();
        }
        if !worker
            .checked_runtime_functions
            .ptr_eq(&base.checked_runtime_functions)
        {
            worker.checked_runtime_functions = base.checked_runtime_functions.clone();
        }
        if worker.spec_functions.len() != base.spec_functions.len() {
            worker.spec_functions = base.spec_functions.clone();
        }
    }

    if !worker.open_functions.ptr_eq(&base.open_functions) {
        worker.open_functions = base.open_functions.clone();
    }
    if mutated_global_world {
        let reason = mutate_reason.unwrap_or("unknown");
        crate::timings::count(|| format!("parallel_mutate_reason:{reason}"));
        // Restore any mutated CoW tables back to base O(1) so subsequent items
        // on this worker still run against the clean frozen base world.
        worker.structs = base.structs.fork_shared();
        worker.enums = base.enums.fork_shared();
        worker.newtypes = base.newtypes.fork_shared();
        worker.alias_contracts = base.alias_contracts.fork_shared();
        worker.statics = base.statics.fork_shared();
        worker.checked_implementations = base.checked_implementations.fork_shared();
        worker.checked_traits = Arc::clone(&base.checked_traits);
        worker.implementation_index = base.implementation_index.fork_shared();
        worker.inherent_index = base.inherent_index.fork_shared();
        worker.signatures = base.signatures.clone();
        worker.constants = base.constants.clone();
        worker.defaults = base.defaults.clone();
        worker.member_attributes = base.member_attributes.clone();
        worker.type_parameters = base.type_parameters.clone();
        worker.definition_identities = base.definition_identities.fork_isolated();
        worker.published_local_implementations = base.published_local_implementations.clone();
        worker.published_local_method_templates = base.published_local_method_templates.clone();
        worker.checked_pattern_functions = base.checked_pattern_functions.clone();
        worker.pending_refinements = base.pending_refinements.clone();
        worker.signature_type_uses = base.signature_type_uses.clone();
        worker.volatile_storage = base.volatile_storage.clone();
        worker.layout_alignments = base.layout_alignments.clone();
        worker.computed_scalar_packets = base.computed_scalar_packets.clone();
        worker.code_packet_nominals = base.code_packet_nominals.clone();
        worker.internal_return_empty_replacements = base.internal_return_empty_replacements.clone();
        worker.default_behavior_functions = base.default_behavior_functions.clone();
        worker.closed_const_regions = base.closed_const_regions.clone();
        worker.pending_const_addresses = base.pending_const_addresses.clone();
        worker.pending_const_address_ids = base.pending_const_address_ids.clone();
        worker.pending_const_address_expectations = base.pending_const_address_expectations.clone();
        worker.reflection_spans = base.reflection_spans.clone();
        worker.declared_theory = base.declared_theory.clone();
        worker.observed_associated_types = base.observed_associated_types.clone();
    }

    BodyDelta {
        mutated_global_world,
        steps_spent,
        temp_binding_delta,
        def_id_delta,
        added_parameter_domains,
        added_computed_scalar_packets,
        added_signature_type_uses,
        added_expansion_sources,
        added_refinements,
        added_reservations,
        added_generated_bodies,
        added_runtime_domains,
        added_global_origins,
        added_global_deliveries,
        added_match_plans,
        added_safety_levels,
        added_safety_decreases,
        added_predicate_roles,
        added_predicate_labels,
        added_warnings,
        added_delivered_types,
        added_pending_default_stability,
        added_pending_predicate_stability,
        added_contract_boundaries,
        added_tracked_build_keys,
        added_list_pattern_infos,
        added_range_pattern_infos,
        added_bitvec_pattern_infos,
        added_case_pattern_infos,
        added_warned_bit_packed,
        added_warned_unreachable,
        added_validated_bit_packed,
        added_ordinary_behavior,
        added_closed_const_regions,
        added_default_behavior_functions,
        added_observed_associated,
    }
}

/// Deterministically merge a worker `BodyDelta` into `main`, returning the
/// `IdRemapper` mappings so the caller can also remap the primary `n::Function`
/// or `CheckedOpenOutcome`. Returns `Ok(None)` if a refinement base drift
/// requires sequential fallback.
fn merge_delta_into_main(
    main: &mut Checker<'_, '_>,
    cursors: &BaseCursors,
    delta: BodyDelta,
    span: Span,
    mut primary_fn: Option<&mut n::Function>,
    mut primary_open: Option<&mut open_functions::CheckedOpenOutcome>,
) -> Result<bool, Error> {
    if delta.mutated_global_world {
        return Ok(false);
    }
    if let Some((ref worker_refs, end)) = delta.added_refinements {
        if !main
            .refinements
            .can_extend_from_world(worker_refs, cursors.refinements_len, end)
        {
            return Ok(false);
        }
    }

    // 1. Charge steps.
    main.required_steps = main.required_steps.saturating_sub(delta.steps_spent);

    // 2. Extend refinements (verified base-compatible above).
    if let Some((worker_refs, end)) = delta.added_refinements {
        let ok = main
            .refinements
            .extend_from_world(&worker_refs, cursors.refinements_len, end);
        debug_assert!(ok);
    }

    // 3. Allocate temporary binding shift.
    let temp_shift = if delta.temp_binding_delta > 0 {
        let new_base = main.next_temporary_binding;
        main.next_temporary_binding = new_base
            .checked_add(delta.temp_binding_delta)
            .ok_or_else(|| error(span, "temporary binding identity space exhausted"))?;
        i64::from(new_base) - i64::from(cursors.temp_binding)
    } else {
        0
    };

    // 3b. Allocate definition_identities shift (for branch/fresh type rigids).
    let def_id_shift = if delta.def_id_delta > 0 {
        let new_def_base = main
            .definition_identities
            .advance(delta.def_id_delta)
            .ok_or_else(|| error(span, "definition identity space exhausted"))?;
        i64::from(new_def_base) - i64::from(cursors.def_id_next)
    } else {
        0
    };

    // 4. Append expansion sources & compute shift.
    let exp_shift = if !delta.added_expansion_sources.is_empty() {
        let new_base = main.expansion_sources.len();
        let shift = new_base as i64 - cursors.exp_len as i64;
        for src in delta.added_expansion_sources {
            main.expansion_sources.push(n::ExpansionSource {
                original: shift_source_range(src.original, cursors.exp_len, shift),
                site: shift_source_range(src.site, cursors.exp_len, shift),
            });
        }
        shift
    } else {
        0
    };

    // 5. Deduplicate & remap new RuntimeIds in ascending worker-local order.
    let mut rt_remap: HashMap<nir::RuntimeId, nir::RuntimeId> = HashMap::new();
    let global_origin_by_rt: HashMap<nir::RuntimeId, GlobalRuntimeOrigin> = delta
        .added_global_origins
        .iter()
        .map(|(origin, id)| (*id, origin.clone()))
        .collect();
    let mut global_delivery_by_rt: HashMap<nir::RuntimeId, n::Expr> =
        delta.added_global_deliveries.into_iter().collect();
    let mut sorted_rt_domains = delta.added_runtime_domains;
    sorted_rt_domains.sort_by_key(|(id, _)| *id);

    let empty_decl_remap = HashMap::new();
    let mut pending_global_deliveries: Vec<(nir::RuntimeId, n::Expr)> = Vec::new();
    for (local_rt, mut domain) in sorted_rt_domains {
        if !rt_remap.is_empty() || temp_shift != 0 || def_id_shift != 0 {
            let mut rt_only = IdRemapper {
                decl_remap: &empty_decl_remap,
                rt_remap: &rt_remap,
                base_temp: cursors.temp_binding,
                temp_shift,
                base_def_id: cursors.def_id_next,
                def_id_shift,
                base_exp_len: cursors.exp_len,
                exp_shift,
            };
            rt_only.remap_term(&mut domain)?;
        }
        if let Some(origin) = global_origin_by_rt.get(&local_rt) {
            if let Some(&existing) = main.global_runtime_origin_ids.get(origin) {
                rt_remap.insert(local_rt, existing);
                continue;
            }
            let canon_rt = main.intern_runtime_id(domain, span)?;
            rt_remap.insert(local_rt, canon_rt);
            main.global_runtime_origin_ids
                .insert(origin.clone(), canon_rt);
            if let Some(del_expr) = global_delivery_by_rt.remove(&local_rt) {
                pending_global_deliveries.push((canon_rt, del_expr));
            }
        } else {
            let canon_rt = main.intern_runtime_id(domain, span)?;
            rt_remap.insert(local_rt, canon_rt);
            if let Some(del_expr) = global_delivery_by_rt.remove(&local_rt) {
                pending_global_deliveries.push((canon_rt, del_expr));
            }
        }
    }

    // 6. Deduplicate & remap generated open-function instances in deterministic reservation order,
    //    plus allocate fresh identities for any unreserved generated functions (e.g. closures /
    //    local helpers published without an open-function reservation).
    let mut decl_remap: HashMap<DeclarationId, DeclarationId> = HashMap::new();
    let mut reserved_old_ids: HashSet<DeclarationId> = HashSet::new();
    let mut newly_created_old_ids: HashSet<DeclarationId> = HashSet::new();
    let mut pending_keys: HashMap<Arc<generated_functions::InstanceKey>, DeclarationId> =
        HashMap::new();
    let mut new_reservations = Vec::new();
    for (key, params) in delta.added_reservations {
        let old_id = params.declaration;
        reserved_old_ids.insert(old_id);
        let mut remapped_key = (*key).clone();
        if !rt_remap.is_empty() || !decl_remap.is_empty() || temp_shift != 0 || def_id_shift != 0 {
            let mut key_remapper = IdRemapper {
                decl_remap: &decl_remap,
                rt_remap: &rt_remap,
                base_temp: cursors.temp_binding,
                temp_shift,
                base_def_id: cursors.def_id_next,
                def_id_shift,
                base_exp_len: cursors.exp_len,
                exp_shift,
            };
            key_remapper.remap_instance_key(&mut remapped_key)?;
        }
        if let Some(existing) = main.generated_functions.instance(&remapped_key) {
            decl_remap.insert(old_id, existing);
            continue;
        }
        if let Some(&existing) = pending_keys.get(&remapped_key) {
            decl_remap.insert(old_id, existing);
            continue;
        }
        let canon_id = main.generated_functions.fresh_identity(span)?;
        let key_arc = Arc::new(remapped_key);
        decl_remap.insert(old_id, canon_id);
        newly_created_old_ids.insert(old_id);
        pending_keys.insert(Arc::clone(&key_arc), canon_id);
        new_reservations.push((key_arc, params, canon_id));
    }
    let mut seen_fixed_bodies: HashSet<DeclarationId> = HashSet::new();
    for body in &delta.added_generated_bodies {
        if reserved_old_ids.contains(&body.declaration) {
            continue;
        }
        if body.declaration.package == u64::MAX - 1 {
            let canon_id = main.generated_functions.fresh_identity(span)?;
            decl_remap.insert(body.declaration, canon_id);
            newly_created_old_ids.insert(body.declaration);
        } else if main.generated_functions.body(body.declaration).is_none()
            && seen_fixed_bodies.insert(body.declaration)
        {
            newly_created_old_ids.insert(body.declaration);
        }
    }

    let mut remapper = IdRemapper {
        decl_remap: &decl_remap,
        rt_remap: &rt_remap,
        base_temp: cursors.temp_binding,
        temp_shift,
        base_def_id: cursors.def_id_next,
        def_id_shift,
        base_exp_len: cursors.exp_len,
        exp_shift,
    };

    for (canon_rt, mut del_expr) in pending_global_deliveries {
        remapper.remap_expr(&mut del_expr)?;
        main.global_runtime_deliveries.insert(canon_rt, del_expr);
    }

    // 6b. Merge newly minted parameter domains & `<computed-scalar-packet>` enums.
    for (mut decl, mut domain) in delta.added_parameter_domains {
        remapper.remap_decl(&mut decl);
        remapper.remap_term(&mut domain)?;
        main.implementation_index
            .register_parameter_domain(decl, domain.clone())
            .map_err(|message| error(span, message))?;
        main.inherent_index
            .register_parameter_domain(decl, domain)
            .map_err(|message| error(span, message))?;
    }
    for (mut decl, mut enum_def) in delta.added_computed_scalar_packets {
        remapper.remap_decl(&mut decl);
        remapper.remap_enum(&mut enum_def)?;
        main.enums.insert(decl, enum_def);
        main.declared_theory
            .admit_nominal_kind(decl, nir::NominalKind::Enum);
        main.computed_scalar_packets.insert(decl);
    }
    for (scope, is_const, target, mut inputs, use_span) in delta.added_signature_type_uses {
        remapper.remap_formation_inputs(&mut inputs)?;
        main.signature_type_uses
            .push((scope, is_const, target, inputs, use_span));
    }

    let mut reserved_pairs = Vec::with_capacity(new_reservations.len());
    for (key, mut params, canon_id) in new_reservations {
        params.declaration = canon_id;
        for d in &mut params.domains {
            remapper.remap_term(d)?;
        }
        reserved_pairs.push((key, params));
    }
    let mut new_gen_bodies = Vec::new();
    for mut body in delta.added_generated_bodies {
        if !newly_created_old_ids.contains(&body.declaration) {
            continue;
        }
        remapper.remap_function(&mut body)?;
        new_gen_bodies.push(body);
    }
    if !reserved_pairs.is_empty() || !new_gen_bodies.is_empty() {
        let ok = main
            .generated_functions
            .replay_bundle(&reserved_pairs, &new_gen_bodies);
        if !ok {
            return Err(error(
                span,
                "internal parallel elaboration generated-function merge collision",
            ));
        }
    }

    // 7. Remap primary function or open outcome.
    if let Some(func) = primary_fn.as_mut() {
        remapper.remap_function(func)?;
    }
    if let Some(outcome) = primary_open.as_mut() {
        for ty in outcome.default_types.values_mut() {
            remapper.remap_term(ty)?;
        }
    }

    // 8. Merge ordinary behavior functions.
    for mut func in delta.added_ordinary_behavior {
        remapper.remap_function(&mut func)?;
        main.ordinary_behavior_functions.push(func);
    }

    // 9. Merge match plans, safety contracts, warnings, pattern infos, delivered types, stability.
    for (mut key, mut plan) in delta.added_match_plans {
        // Skip match plans belonging to deduplicated (already-existing) generated functions.
        if let Some(f) = key.function
            && f.package == u64::MAX - 1
            && decl_remap.contains_key(&f)
            && !newly_created_old_ids.contains(&f)
        {
            continue;
        }
        remapper.remap_match_plan_key(&mut key);
        remapper.remap_match_plan(&mut plan)?;
        main.match_plans.insert(key, plan);
    }
    for (mut decl, level) in delta.added_safety_levels {
        if decl.package == u64::MAX - 1
            && decl_remap.contains_key(&decl)
            && !newly_created_old_ids.contains(&decl)
        {
            continue;
        }
        remapper.remap_decl(&mut decl);
        main.safety_contracts.levels.insert(decl, level);
    }
    for (mut decl, mut decs) in delta.added_safety_decreases {
        if decl.package == u64::MAX - 1
            && decl_remap.contains_key(&decl)
            && !newly_created_old_ids.contains(&decl)
        {
            continue;
        }
        remapper.remap_decl(&mut decl);
        for expr in &mut decs {
            remapper.remap_expr(expr)?;
        }
        main.safety_contracts.decreases.insert(decl, decs);
    }
    for (mut site, role) in delta.added_predicate_roles {
        remapper.remap_source(&mut site);
        main.safety_contracts.predicate_roles.insert(site, role);
    }
    for (mut site, label) in delta.added_predicate_labels {
        remapper.remap_source(&mut site);
        main.safety_contracts.predicate_labels.insert(site, label);
    }
    for mut warning in delta.added_warnings {
        remapper.remap_source(&mut warning.source);
        main.warnings.push(warning);
    }
    for (mut local_id, (ty_arc, wspan)) in delta.added_delivered_types {
        remapper.remap_local(&mut local_id);
        let mut ty = (*ty_arc).clone();
        remapper.remap_term(&mut ty)?;
        main.delivered_types.insert(local_id, (Arc::new(ty), wspan));
    }
    for mut obs in delta.added_pending_default_stability {
        remapper.remap_stable_observation(&mut obs)?;
        main.pending_default_stability.push(obs);
    }
    for mut obs in delta.added_pending_predicate_stability {
        remapper.remap_stable_observation(&mut obs)?;
        main.pending_predicate_stability.push(obs);
    }
    for (mut decl, boundary) in delta.added_contract_boundaries {
        if decl.package == u64::MAX - 1
            && decl_remap.contains_key(&decl)
            && !newly_created_old_ids.contains(&decl)
        {
            continue;
        }
        remapper.remap_decl(&mut decl);
        main.contract_boundaries.insert(decl, boundary);
    }
    for key in delta.added_tracked_build_keys {
        main.tracked_build_keys.insert(key);
    }
    for (mut id, info) in delta.added_list_pattern_infos {
        remapper.remap_local(&mut id);
        main.list_pattern_infos.insert(id, info);
    }
    for (mut id, info) in delta.added_range_pattern_infos {
        remapper.remap_local(&mut id);
        main.range_pattern_infos.insert(id, info);
    }
    for (mut id, info) in delta.added_bitvec_pattern_infos {
        remapper.remap_local(&mut id);
        main.bitvec_pattern_infos.insert(id, info);
    }
    for (mut id, info) in delta.added_case_pattern_infos {
        remapper.remap_local(&mut id);
        main.case_pattern_infos.insert(id, info);
    }
    for (decl, mut args) in delta.added_warned_bit_packed {
        for a in &mut args {
            remapper.remap_term(a)?;
        }
        main.warned_bit_packed_instances.insert((decl, args));
    }
    for (mut func_opt, mut src) in delta.added_warned_unreachable {
        if let Some(f) = &mut func_opt {
            remapper.remap_decl(f);
        }
        remapper.remap_source(&mut src);
        main.warned_unreachable_match_arms.insert((func_opt, src));
    }
    for (decl, mut args) in delta.added_validated_bit_packed {
        for a in &mut args {
            remapper.remap_term(a)?;
        }
        main.validated_bit_packed_instances.insert((decl, args));
    }
    for (owner, regions) in delta.added_closed_const_regions {
        main.closed_const_regions.entry(owner).or_insert(regions);
    }
    for owner in delta.added_default_behavior_functions {
        main.default_behavior_functions.insert(owner);
    }
    if !delta.added_observed_associated.is_empty() {
        let mut incoming = Vec::with_capacity(delta.added_observed_associated.len());
        for (mut proj, mut fact) in delta.added_observed_associated {
            remapper.remap_term(&mut proj)?;
            for a in &mut fact.arguments {
                remapper.remap_term(a)?;
            }
            remapper.remap_term(&mut fact.result)?;
            remapper.remap_source(&mut fact.source);
            incoming.push((proj, fact));
        }
        let mut fuel = usize::try_from(main.required_steps).unwrap_or(usize::MAX);
        let before = fuel;
        main.observed_associated_types
            .publish(incoming, &mut fuel)
            .map_err(|failure| error(span, failure.to_string()))?;
        main.required_steps = main.required_steps.saturating_sub((before - fuel) as u64);
    }

    Ok(true)
}

/// Parallelize Phase 30 (`30.body.open_functions`) across independent open
/// definitions. Falls back cleanly to sequential execution for tiny batches,
/// active attribute suppliers, `LUNA_ELAB_THREADS=1`, nested parallel calls,
/// or any definition that mutates global declaration state.
pub(super) fn elaborate_open_functions_parallel<'h>(
    checker: &mut Checker<'_, '_>,
    package: &hir::Package<'h>,
    package_identities: &BTreeMap<u32, u64>,
    incremental: &IncrementalOptions,
    body_recorder: &mut Option<incremental::UpstreamBodyRecorder>,
    materialized_pkg: &mut Option<hir::Package<'h>>,
) -> Result<bool, Error> {
    if checker.attribute_demands.tracks_publications() {
        return Ok(false);
    }
    let all_owners: Vec<OwnerId> = checker.open_functions.keys().copied().collect();
    let mut todo: Vec<(OwnerId, DeclarationId)> = Vec::new();
    for owner in all_owners {
        let decl_id = declaration(package, package_identities, owner);
        if incremental::try_reuse_open_definition(checker, incremental, owner, decl_id) {
            continue;
        }
        let needs_default_behavior = checker.default_behavior_functions.contains(&owner)
            && !checker
                .ordinary_behavior_functions
                .iter()
                .any(|f| f.declaration == decl_id);
        if checker
            .open_functions
            .get(&owner)
            .is_some_and(open_functions::Definition::is_checked)
            && !needs_default_behavior
        {
            continue;
        }
        todo.push((owner, decl_id));
    }
    let workers = worker_count_for(todo.len(), incremental.jobs);
    if workers <= 1 {
        // Complete the remaining items sequentially here so we don't repeat reuse checks.
        for (owner, decl_id) in todo {
            let pending = body_recorder.as_ref().and_then(|recorder| {
                (incremental
                    .record_upstream_packages
                    .contains(&decl_id.package)
                    && checker.source_declarations.owner(decl_id) == Some(owner))
                .then(|| recorder.begin_open(checker, owner, decl_id))
                .flatten()
            });
            let fn_start = crate::timings::slow_fns_enabled().then(std::time::Instant::now);
            checker.check_open_definition(owner)?;
            if let Some(start) = fn_start {
                let name = checker
                    .declaration_paths()
                    .get(&decl_id)
                    .map(|p| format!("{}.{}", p.modules.join("."), p.name))
                    .unwrap_or_else(|| format!("{decl_id}"));
                crate::timings::record_fn_time("open", name, start.elapsed());
            }
            if let (Some(recorder), Some(pending)) = (body_recorder.as_mut(), pending) {
                recorder.finish_open(checker, pending);
            }
        }
        return Ok(true);
    }
    if IN_PARALLEL_ELAB.swap(true, Ordering::AcqRel) {
        return Ok(false);
    }
    struct ParallelGuard;
    impl Drop for ParallelGuard {
        fn drop(&mut self) {
            IN_PARALLEL_ELAB.store(false, Ordering::Release);
        }
    }
    let _guard = ParallelGuard;

    if materialized_pkg.is_none() {
        let mut owned = package.clone();
        owned
            .materialize_lazy_bodies_checked()
            .map_err(|e| error(Span::default(), format!("lazy HIR body decode failed: {e}")))?;
        *materialized_pkg = Some(owned);
    }
    let sync_pkg = SyncHirPackage(materialized_pkg.as_ref().unwrap());

    prewarm_base_checker(checker);
    let cursors = BaseCursors::capture(checker);
    let shared_pre_memo = Arc::new(RwLock::new(required::SharedPreWorldMemo::from_local(
        &checker.pre_world_pure_memo,
    )));
    let shared_open_cache = Arc::new(RwLock::new(SharedOpenCache::new(
        cursors.epoch,
        cursors.gen_next,
    )));

    // LPT order: heaviest bodies first.
    let mut order: Vec<(usize, usize)> = todo
        .iter()
        .enumerate()
        .map(|(idx, &(owner, _))| (idx, hir_body_weight(sync_pkg.0, owner)))
        .collect();
    order.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let sync_base = SyncBaseChecker(checker);
    let next_idx = AtomicUsize::new(0);
    let total = order.len();
    let mut slots: Vec<
        Option<(
            Result<Option<open_functions::CheckedOpenOutcome>, Error>,
            BodyDelta,
        )>,
    > = (0..todo.len()).map(|_| None).collect();

    let (worker_outputs, timing_snapshots) = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let pre_memo = Arc::clone(&shared_pre_memo);
            let open_cache = Arc::clone(&shared_open_cache);
            let order_ref = &order;
            let todo_ref = &todo;
            let cursors_ref = &cursors;
            let next_ref = &next_idx;
            handles.push(scope.spawn(move || {
                let mut worker =
                    fork_worker_checker(sync_base.get(), sync_pkg.get(), pre_memo, open_cache);
                let mut local_results = Vec::new();
                loop {
                    let pos = next_ref.fetch_add(1, Ordering::Relaxed);
                    if pos >= total {
                        break;
                    }
                    let orig_idx = order_ref[pos].0;
                    let (owner, decl_id) = todo_ref[orig_idx];
                    let cp = begin_worker_item(&mut worker);
                    let fn_start =
                        crate::timings::slow_fns_enabled().then(std::time::Instant::now);
                    let res = worker.check_open_definition(owner).map(|()| {
                        worker
                            .open_functions
                            .get(&owner)
                            .and_then(open_functions::Definition::checked_outcome)
                    });
                    if let Some(start) = fn_start {
                        let name = worker
                            .declaration_paths()
                            .get(&decl_id)
                            .map(|p| format!("{}.{}", p.modules.join("."), p.name))
                            .unwrap_or_else(|| format!("{decl_id}"));
                        crate::timings::record_fn_time("open", name, start.elapsed());
                    }
                    let delta = capture_and_reset_worker(
                        &mut worker,
                        sync_base.get(),
                        cursors_ref,
                        cp,
                        Some(owner),
                        decl_id,
                    );
                    local_results.push((orig_idx, res, delta));
                }
                (local_results, crate::timings::take_worker_timings())
            }));
        }
        let mut all_results = Vec::with_capacity(workers);
        let mut all_timings = Vec::with_capacity(workers);
        for h in handles {
            let (res, t) = h.join().expect("parallel elaboration worker panicked");
            all_results.push(res);
            all_timings.push(t);
        }
        (all_results, all_timings)
    });

    for t in timing_snapshots {
        crate::timings::merge_worker_timings(t);
    }
    if let Ok(guard) = shared_pre_memo.read() {
        guard.merge_into_local(&mut checker.pre_world_pure_memo);
    }
    for batch in worker_outputs {
        for (orig_idx, res, delta) in batch {
            slots[orig_idx] = Some((res, delta));
        }
    }

    // Merge strictly in deterministic original order 0..todo.len().
    let mut world_dirty = false;
    for (idx, (owner, decl_id)) in todo.into_iter().enumerate() {
        let (res, delta) = slots[idx].take().expect("worker produced every open slot");
        let span = package.item(owner).map_or(Span::default(), |i| i.span);
        let pending = body_recorder.as_ref().and_then(|recorder| {
            (incremental
                .record_upstream_packages
                .contains(&decl_id.package)
                && checker.source_declarations.owner(decl_id) == Some(owner))
            .then(|| recorder.begin_open(checker, owner, decl_id))
            .flatten()
        });
        let (merged, mutated_world) = if !world_dirty {
            let mutated = delta.mutated_global_world;
            match res {
                Ok(mut outcome) => {
                    let ok = merge_delta_into_main(
                        checker,
                        &cursors,
                        delta,
                        span,
                        None,
                        outcome.as_mut(),
                    )?;
                    if ok {
                        if let Some(outcome) = outcome
                            && let Some(def) = checker.open_functions.get_mut(&owner)
                        {
                            def.apply_checked_outcome(&outcome);
                        }
                        (true, false)
                    } else {
                        (false, mutated)
                    }
                }
                Err(err) => {
                    if !mutated {
                        return Err(err);
                    }
                    (false, true)
                }
            }
        } else {
            (false, true)
        };
        if !merged {
            crate::timings::count(|| {
                if world_dirty {
                    "parallel_open_fallback:world_dirty".to_owned()
                } else if mutated_world {
                    "parallel_open_fallback:mutated_world".to_owned()
                } else {
                    "parallel_open_fallback:refinement_drift".to_owned()
                }
            });
            checker.check_open_definition(owner)?;
            if mutated_world {
                world_dirty = true;
            }
        }
        if let (Some(recorder), Some(pending)) = (body_recorder.as_mut(), pending) {
            recorder.finish_open(checker, pending);
        }
    }
    Ok(true)
}

pub(super) struct SourceFnWorkItem<'h> {
    pub(super) owner: OwnerId,
    pub(super) item: &'h hir::Item<'h>,
    pub(super) sig: &'h hir::item::FnSig<'h>,
    pub(super) decl_id: DeclarationId,
    pub(super) template_behavior: bool,
    pub(super) skip_non_pure_template: bool,
    pub(super) is_plain_runtime: bool,
    pub(super) should_record: bool,
}

/// Parallelize Phase 32 (`32.body.source_functions`) across independent source
/// function bodies, merging results back into `checker` and `output` in
/// strictly deterministic source order.
#[allow(clippy::too_many_arguments)]
pub(super) fn elaborate_source_functions_parallel<'h>(
    checker: &mut Checker<'_, 'h>,
    output: &mut n::Package,
    package: &hir::Package<'h>,
    package_identities: &BTreeMap<u32, u64>,
    incremental: &IncrementalOptions,
    body_recorder: &mut Option<incremental::UpstreamBodyRecorder>,
    deferred_upstream: &mut BTreeMap<DeclarationId, incremental::DeferredUpstreamFunction>,
    functions: Vec<(OwnerId, &'h hir::Item<'h>, &'h hir::item::FnSig<'h>)>,
    materialized_pkg: &mut Option<hir::Package<'h>>,
) -> Result<(), Error> {
    enum PlanSlot {
        PreEmitted(Vec<n::Function>),
        Check(usize),
    }

    // First pass: resolve skips, cached hits, deferred upstream, and incremental reuse
    // in deterministic order while preserving exact `output.functions` ordering.
    let mut plan: Vec<PlanSlot> = Vec::with_capacity(functions.len());
    let mut work_items: Vec<SourceFnWorkItem<'h>> = Vec::new();

    for (owner, item, sig) in functions {
        if checker.open_functions.contains_key(&owner) {
            continue;
        }
        let decl_id = declaration(package, package_identities, owner);
        let template_behavior = sig.modifiers.is_function_template;
        let skip_non_pure_template = template_behavior && !sig.modifiers.is_pure;
        let eligible_upstream_decl =
            !skip_non_pure_template && checker.source_declarations.owner(decl_id) == Some(owner);
        let is_plain_runtime =
            !template_behavior && !sig.modifiers.is_comptime && !sig.modifiers.is_normal_form_head;
        let should_record = body_recorder.is_some()
            && eligible_upstream_decl
            && incremental
                .record_upstream_packages
                .contains(&decl_id.package);
        if sig.modifiers.is_spec
            && let Some(cached) = checker.spec_functions.get(&owner).cloned()
        {
            plan.push(PlanSlot::PreEmitted(vec![cached]));
            continue;
        }
        if is_plain_runtime
            && let Some(cached) = checker.checked_runtime_functions.get(&owner)
            && (!should_record
                || body_recorder
                    .as_ref()
                    .is_some_and(|r| r.has_attempted_function(decl_id)))
        {
            plan.push(PlanSlot::PreEmitted(vec![(**cached).clone()]));
            continue;
        }
        if incremental.check_only_reachable_upstream
            && !template_behavior
            && !sig.modifiers.is_quote
            && !sig.modifiers.is_test_template
            && !should_record
            && incremental::try_defer_upstream_function(
                checker,
                incremental,
                owner,
                decl_id,
                item.span,
                sig.modifiers.is_spec,
                is_plain_runtime,
                eligible_upstream_decl,
                deferred_upstream,
            )
        {
            continue;
        }
        let before_out = output.functions.len();
        if incremental::try_reuse_function(
            checker,
            output,
            incremental,
            owner,
            decl_id,
            template_behavior,
            sig.modifiers.is_spec,
            is_plain_runtime,
            eligible_upstream_decl,
        ) {
            let reused = output.functions.split_off(before_out);
            if !reused.is_empty() {
                plan.push(PlanSlot::PreEmitted(reused));
            }
            continue;
        }
        let work_idx = work_items.len();
        plan.push(PlanSlot::Check(work_idx));
        work_items.push(SourceFnWorkItem {
            owner,
            item,
            sig,
            decl_id,
            template_behavior,
            skip_non_pure_template,
            is_plain_runtime,
            should_record,
        });
    }

    let workers = if checker.attribute_demands.tracks_publications() {
        1
    } else {
        worker_count_for(work_items.len(), incremental.jobs)
    };

    if workers <= 1 || IN_PARALLEL_ELAB.swap(true, Ordering::AcqRel) {
        for slot in plan {
            match slot {
                PlanSlot::PreEmitted(funcs) => output.functions.extend(funcs),
                PlanSlot::Check(idx) => {
                    elaborate_one_source_fn_sequential(
                        checker,
                        output,
                        body_recorder,
                        &work_items[idx],
                    )?;
                }
            }
        }
        return Ok(());
    }
    struct ParallelGuard;
    impl Drop for ParallelGuard {
        fn drop(&mut self) {
            IN_PARALLEL_ELAB.store(false, Ordering::Release);
        }
    }
    let _guard = ParallelGuard;

    if materialized_pkg.is_none() {
        let mut owned = package.clone();
        owned
            .materialize_lazy_bodies_checked()
            .map_err(|e| error(Span::default(), format!("lazy HIR body decode failed: {e}")))?;
        *materialized_pkg = Some(owned);
    }
    let sync_pkg = SyncHirPackage(materialized_pkg.as_ref().unwrap());

    prewarm_base_checker(checker);
    let cursors = BaseCursors::capture(checker);
    let shared_pre_memo = Arc::new(RwLock::new(required::SharedPreWorldMemo::from_local(
        &checker.pre_world_pure_memo,
    )));
    let shared_open_cache = Arc::new(RwLock::new(SharedOpenCache::new(
        cursors.epoch,
        cursors.gen_next,
    )));

    // LPT scheduling: estimate HIR body size and launch largest functions first.
    let mut order: Vec<(usize, usize)> = work_items
        .iter()
        .enumerate()
        .map(|(idx, wi)| (idx, hir_body_weight(sync_pkg.0, wi.owner)))
        .collect();
    order.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let sync_base = SyncBaseChecker(checker);
    let next_idx = AtomicUsize::new(0);
    let total = order.len();
    let work_meta: Vec<(OwnerId, DeclarationId, Span)> = work_items
        .iter()
        .map(|wi| (wi.owner, wi.decl_id, wi.item.span))
        .collect();

    let (worker_outputs, timing_snapshots) = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let pre_memo = Arc::clone(&shared_pre_memo);
            let open_cache = Arc::clone(&shared_open_cache);
            let order_ref = &order;
            let meta_ref = &work_meta;
            let cursors_ref = &cursors;
            let next_ref = &next_idx;
            handles.push(scope.spawn(move || {
                let mut worker =
                    fork_worker_checker(sync_base.get(), sync_pkg.get(), pre_memo, open_cache);
                let mut local_results = Vec::new();
                loop {
                    let pos = next_ref.fetch_add(1, Ordering::Relaxed);
                    if pos >= total {
                        break;
                    }
                    let orig_idx = order_ref[pos].0;
                    let (owner, decl_id, span) = meta_ref[orig_idx];
                    let signature = worker.signatures[&owner].clone();
                    let cp = begin_worker_item(&mut worker);
                    let fn_start =
                        crate::timings::slow_fns_enabled().then(std::time::Instant::now);
                    let res = worker.check_source_function(
                        owner,
                        signature,
                        function_bodies::SourceBody::Package,
                        span,
                    );
                    if let Some(start) = fn_start {
                        let name = worker
                            .declaration_paths()
                            .get(&decl_id)
                            .map(|p| format!("{}.{}", p.modules.join("."), p.name))
                            .unwrap_or_else(|| format!("{decl_id}"));
                        crate::timings::record_fn_time("source", name, start.elapsed());
                    }
                    let delta = capture_and_reset_worker(
                        &mut worker,
                        sync_base.get(),
                        cursors_ref,
                        cp,
                        None,
                        decl_id,
                    );
                    local_results.push((orig_idx, res, delta));
                }
                (local_results, crate::timings::take_worker_timings())
            }));
        }
        let mut all_results = Vec::with_capacity(workers);
        let mut all_timings = Vec::with_capacity(workers);
        for h in handles {
            let (res, t) = h.join().expect("parallel elaboration worker panicked");
            all_results.push(res);
            all_timings.push(t);
        }
        (all_results, all_timings)
    });

    for t in timing_snapshots {
        crate::timings::merge_worker_timings(t);
    }
    if let Ok(guard) = shared_pre_memo.read() {
        guard.merge_into_local(&mut checker.pre_world_pure_memo);
    }

    let mut slots: Vec<Option<(Result<n::Function, Error>, BodyDelta)>> =
        (0..work_items.len()).map(|_| None).collect();
    for batch in worker_outputs {
        for (orig_idx, res, delta) in batch {
            slots[orig_idx] = Some((res, delta));
        }
    }

    // Merge strictly in deterministic source order across the entire plan.
    let mut world_dirty = false;
    for slot in plan {
        let idx = match slot {
            PlanSlot::PreEmitted(funcs) => {
                output.functions.extend(funcs);
                continue;
            }
            PlanSlot::Check(idx) => idx,
        };
        let wi = &work_items[idx];
        let (res, delta) = slots[idx].take().expect("worker produced every source slot");
        let pending = body_recorder.as_ref().filter(|_| wi.should_record).map(|r| {
            r.begin_function(
                checker,
                wi.owner,
                wi.decl_id,
                wi.template_behavior,
                wi.sig.modifiers.is_spec,
            )
        });
        let (function, mutated_world) = if !world_dirty {
            let mutated = delta.mutated_global_world;
            match res {
                Ok(mut func) => {
                    let ok = merge_delta_into_main(
                        checker,
                        &cursors,
                        delta,
                        wi.item.span,
                        Some(&mut func),
                        None,
                    )?;
                    if ok {
                        (Some(func), false)
                    } else {
                        (None, mutated)
                    }
                }
                Err(err) => {
                    if !mutated {
                        return Err(err);
                    }
                    (None, true)
                }
            }
        } else {
            (None, true)
        };
        let function = match function {
            Some(f) => f,
            None => {
                crate::timings::count(|| {
                    if world_dirty {
                        "parallel_source_fallback:world_dirty".to_owned()
                    } else if mutated_world {
                        "parallel_source_fallback:mutated_world".to_owned()
                    } else {
                        "parallel_source_fallback:refinement_drift".to_owned()
                    }
                });
                let signature = checker.signatures[&wi.owner].clone();
                let f = checker.check_source_function(
                    wi.owner,
                    signature,
                    function_bodies::SourceBody::Package,
                    wi.item.span,
                )?;
                if mutated_world {
                    world_dirty = true;
                }
                f
            }
        };
        let shared_function = if wi.is_plain_runtime || pending.is_some() {
            let shared = Arc::new(function.clone());
            if !wi.sig.modifiers.is_spec && wi.is_plain_runtime {
                checker
                    .checked_runtime_functions
                    .entry(wi.owner)
                    .or_insert_with(|| Arc::clone(&shared));
            }
            Some(shared)
        } else {
            None
        };
        if wi.sig.modifiers.is_spec {
            checker
                .spec_functions
                .entry(wi.owner)
                .or_insert_with(|| function.clone());
        }
        if let (Some(recorder), Some(pending)) = (body_recorder.as_mut(), pending) {
            recorder.finish_function(checker, pending, shared_function.unwrap());
        }
        if wi.skip_non_pure_template {
            continue;
        }
        if wi.template_behavior {
            checker.ordinary_behavior_functions.push(function);
        } else {
            output.functions.push(function);
        }
    }

    Ok(())
}

fn elaborate_one_source_fn_sequential(
    checker: &mut Checker<'_, '_>,
    output: &mut n::Package,
    body_recorder: &mut Option<incremental::UpstreamBodyRecorder>,
    wi: &SourceFnWorkItem<'_>,
) -> Result<(), Error> {
    let signature = checker.signatures[&wi.owner].clone();
    let pending = body_recorder.as_ref().filter(|_| wi.should_record).map(|r| {
        r.begin_function(
            checker,
            wi.owner,
            wi.decl_id,
            wi.template_behavior,
            wi.sig.modifiers.is_spec,
        )
    });
    let fn_start = crate::timings::slow_fns_enabled().then(std::time::Instant::now);
    let function = checker.check_source_function(
        wi.owner,
        signature,
        function_bodies::SourceBody::Package,
        wi.item.span,
    )?;
    if let Some(start) = fn_start {
        let name = checker
            .declaration_paths()
            .get(&wi.decl_id)
            .map(|p| format!("{}.{}", p.modules.join("."), p.name))
            .unwrap_or_else(|| format!("{decl_id}", decl_id = wi.decl_id));
        crate::timings::record_fn_time("source", name, start.elapsed());
    }
    let shared_function = if wi.is_plain_runtime || pending.is_some() {
        let shared = Arc::new(function.clone());
        if !wi.sig.modifiers.is_spec && wi.is_plain_runtime {
            checker
                .checked_runtime_functions
                .entry(wi.owner)
                .or_insert_with(|| Arc::clone(&shared));
        }
        Some(shared)
    } else {
        None
    };
    if wi.sig.modifiers.is_spec {
        checker
            .spec_functions
            .entry(wi.owner)
            .or_insert_with(|| function.clone());
    }
    if let (Some(recorder), Some(pending)) = (body_recorder.as_mut(), pending) {
        recorder.finish_function(checker, pending, shared_function.unwrap());
    }
    if wi.skip_non_pure_template {
        return Ok(());
    }
    if wi.template_behavior {
        checker.ordinary_behavior_functions.push(function);
    } else {
        output.functions.push(function);
    }
    Ok(())
}

//! Shared frontend entry: CLI and semantic execution tests use the same pipeline.
use crate::cli::{Emit, Options};
use diagnostic::FlurryError;
use interface::{CompilerConfig, CompilerInstance, Session};
use parse::parser::Parser;
use std::sync::Arc;

pub enum Artifact {
    Ast(String),
    Hir(String),
    MergedAttributes(String),
    Nir(nir::program::Package),
    Attributes(Vec<elaboration::program::attributes::EvaluatedAttribute>),
}

impl std::fmt::Display for Artifact {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ast(text) | Self::Hir(text) | Self::MergedAttributes(text) => f.write_str(text),
            Self::Nir(package) => package.fmt(f),
            Self::Attributes(attributes) => {
                f.write_str("(attributes")?;
                for attribute in attributes {
                    write!(f, " {attribute}")?;
                }
                f.write_str(")")
            }
        }
    }
}

pub(crate) fn emit_elaboration_warnings(
    diag_ctx: &diagnostic::DiagnosticContext<'_>,
    warnings: &[elaboration::program::Warning],
) {
    for warning in warnings {
        let formatted = match warning.code {
            Some(code) => format!("[{code}] {}", warning.message),
            None => warning.message.clone(),
        };
        let can_render = warning.source.expansion_index().is_none()
            && warning.source.start <= warning.source.end
            && diag_ctx.source_map().files().iter().any(|file| {
                file.src.as_ref().is_some_and(|src| {
                    let start = file.start_pos.0;
                    let end = start.saturating_add(src.len() as u32);
                    start <= warning.source.start && warning.source.end <= end
                })
            });
        if can_render {
            let span = rustc_span::Span::new(
                rustc_span::BytePos(warning.source.start),
                rustc_span::BytePos(warning.source.end),
            );
            let label = match warning.code {
                Some("W_PACKED_BIT_WIDTH") => "bit-packed width exceeds 256 bits",
                Some("W_UNREACHABLE_MATCH_ARM") => "unreachable match arm",
                _ => warning.message.as_str(),
            };
            diagnostic::DiagnosticBuilder::warning(formatted)
                .with_primary_span(span)
                .with_warning_label(span, label.to_string())
                .emit(diag_ctx);
        } else {
            match warning.code {
                Some(code) => eprintln!("warning[{code}]: {}", warning.message),
                None => eprintln!("warning: {}", warning.message),
            }
        }
    }
}

/// Produce a diagnostic report only; selection does not authorize a consumer.
pub(crate) fn attribute_artifact(
    package: &hir::Package<'_>,
    attributes: Vec<elaboration::program::attributes::EvaluatedAttribute>,
    emit: Emit,
) -> Result<Artifact, String> {
    if emit == Emit::Attributes {
        return Ok(Artifact::Attributes(attributes));
    }
    use std::fmt::Write;
    let selected =
        elaboration::program::attributes::merge(&attributes, 1024, &mut Default::default())
            .map_err(|error| error.to_string())?;
    let markers = elaboration::program::attributes::default_strategy_markers(
        package,
        &selected,
        &mut Default::default(),
    )
    .map_err(|error| error.to_string())?;
    let mut report = String::from("(attribute-inspection (evaluated");
    for attribute in &attributes {
        write!(&mut report, " {attribute}").unwrap();
    }
    report.push_str(") (selected");
    for target in selected {
        write!(&mut report, " {target}").unwrap();
    }
    report.push(')');
    if !markers.is_empty() {
        report.push_str(" (default-strategies");
        for marker in markers {
            write!(&mut report, " {marker}").unwrap();
        }
        report.push(')');
    }
    report.push(')');
    Ok(Artifact::MergedAttributes(report))
}

pub fn compile(options: &Options) -> Result<Artifact, String> {
    compile_in_package(options, 0)
}

/// Type-check through NIR and run flow and Copy/Drop resource verification across
/// all primary-package runtime functions when Copy and Drop protocols are bound.
pub fn check(options: &Options) -> Result<(), String> {
    check_with_resource_protocols(options, None, None)
}

/// Type-check and verify resources using optional explicit Copy/Drop selectors.
pub fn check_with_resource_protocols(
    options: &Options,
    copy: Option<&str>,
    drop: Option<&str>,
) -> Result<(), String> {
    if let Some(path) = &options.sysroot
        && options.emit == Emit::Nir
    {
        let mut selectors = source_protocols(options);
        selectors.copy = copy;
        selectors.drop = drop;
        options.build_modes.validate_stage(options.emit)?;
        options.build_targets.validate_stage(options.emit)?;
        let target = options.build_targets.resolve_layout(0, None)?;
        source_protocols(options).validate_stage(options.emit)?;
        selectors.validate_stage(options.emit)?;
        if !intrinsic::sysroot::Sysroot::is_valid_minimal_dir(path) {
            return Err(format!(
                "invalid sysroot '{}': expected a directory containing builtin/",
                path.display()
            ));
        }
        return check_sysroot_internal(options, 0, path, &Default::default(), selectors, target);
    }
    let mut selectors = source_protocols(options);
    selectors.copy = copy;
    selectors.drop = drop;
    let (artifact, protocols, prepared_catalog) = compile_bound_for_target_with_options(
        options,
        0,
        &Default::default(),
        selectors,
        None,
        None,
        false,
    )?;
    let Artifact::Nir(package) = artifact else {
        return Ok(());
    };
    let jobs = crate::package_cache::resolve_jobs(options.incremental.jobs);
    check_nir_package_owned_with_catalog(
        package,
        &protocols,
        0,
        jobs,
        prepared_catalog,
        options.incremental.single_shot,
    )
}

pub(crate) fn check_nir_package_owned(
    package: nir::program::Package,
    protocols: &elaboration::program::Protocols,
    primary_identity: u64,
    jobs: usize,
) -> Result<(), String> {
    check_nir_package_owned_with_catalog(package, protocols, primary_identity, jobs, None, false)
}

pub(crate) fn check_nir_package_owned_with_catalog(
    package: nir::program::Package,
    protocols: &elaboration::program::Protocols,
    primary_identity: u64,
    jobs: usize,
    prepared_catalog: Option<elaboration::materialization::PreparedCatalog>,
    single_shot: bool,
) -> Result<(), String> {
    check_nir_package_arc(
        std::sync::Arc::new(package),
        protocols,
        primary_identity,
        jobs,
        prepared_catalog,
        single_shot,
    )
}

fn check_nir_package_arc(
    package: std::sync::Arc<nir::program::Package>,
    protocols: &elaboration::program::Protocols,
    primary_identity: u64,
    jobs: usize,
    prepared_catalog: Option<elaboration::materialization::PreparedCatalog>,
    single_shot: bool,
) -> Result<(), String> {
    let locator = protocols.source_locator.as_deref();
    // Machine arithmetic and flow verification already ran during elaboration
    // over all unverified upstream and primary declarations. Proceed directly
    // to Copy/Drop resource verification for primary-package runtime functions.

    let (Some(copy), Some(drop)) = (protocols.copy, protocols.drop) else {
        return Ok(());
    };

    let fuel = crate::cli::DEFAULT_ACTION_FUEL;
    let steps = usize::try_from(fuel).map_err(|_| "resource verification budget is too large")?;
    let budget = elaboration::ptc::Budget {
        steps,
        ..Default::default()
    };
    let snapshot = match prepared_catalog {
        Some(catalog) => elaboration::materialization::DeclarationSnapshot::from_prepared(
            std::sync::Arc::clone(&package),
            catalog,
        ),
        None => {
            elaboration::materialization::DeclarationSnapshot::new(std::sync::Arc::clone(&package))
        }
    };
    let context = crate::resources::ProtocolContext::selected_in_source(
        snapshot,
        crate::resources::Selection::Identity(copy),
        Some(crate::resources::Selection::Identity(drop)),
        budget,
    )?;
    let mut sort_fuel = steps;
    let _ = context.source().warm_parameter_sorts(&mut sort_fuel);

    let primary_functions: Vec<&nir::program::Function> = package
        .functions
        .iter()
        .filter(|f| {
            f.declaration.package == primary_identity
                && f.phase == nir::program::FunctionPhase::Runtime
                && !package.safety_contracts.is_spec(f.declaration)
                && f.type_parameters.is_empty()
                && f.requirements.is_empty()
                && f.capabilities.is_empty()
        })
        .collect();

    if primary_functions.is_empty() {
        if single_shot {
            std::mem::forget((context, package));
        }
        return Ok(());
    }

    let mut scan_session = elaboration::verification::PackageSession::new(context.package())
        .with_source(context.source());
    let mut scan_fuel = steps;
    let mut classified = Vec::with_capacity(primary_functions.len());
    let mut precheck_roots = Vec::new();
    for function in primary_functions {
        let env_types: Vec<nir::Term> = function
            .env_parameters
            .iter()
            .map(|env| env.ty.clone())
            .collect();
        let has_callables = !scan_session
            .callable_parameter_paths(&function.signature, &mut scan_fuel, function.body.source)
            .map_err(|err| {
                crate::diagnostic_render::emit_and_format_move_error(
                    "resource verification failed",
                    &err,
                    &package.expansion_sources,
                    locator,
                    None,
                    None,
                )
            })?
            .is_empty();
        let has_effects = !scan_session
            .effect_result_slots_for_function(function, &env_types, &mut scan_fuel)
            .map_err(|err| {
                crate::diagnostic_render::emit_and_format_move_error(
                    "resource verification failed",
                    &err,
                    &package.expansion_sources,
                    locator,
                    None,
                    None,
                )
            })?
            .is_empty();
        let (borrows, fields) = collect_parameter_borrows(
            &mut scan_session,
            function,
            elaboration::verification::memory::TextProvenance::VerifiedByRegionAnalysis,
            &mut scan_fuel,
        )?;
        let is_unconditional = !function.is_unsafe
            && !has_callables
            && !has_effects
            && borrows.is_empty()
            && fields.is_empty();
        if !function.is_unsafe {
            precheck_roots.push(iir::InstanceKey {
                declaration: function.declaration,
                arguments: vec![].into(),
            });
        }
        classified.push((function, has_callables, has_effects, is_unconditional));
    }

    let mut instantiation_session =
        elaboration::materialization::InstantiationSession::new(context.source());
    if precheck_roots.len() > 1 {
        let mut precheck_fuel = steps;
        // Transactional batch pre-check: if any root fails phase checking or
        // exceeds the combined budget, the session state is left unchanged and
        // the per-function loop below reports the exact failing diagnostic.
        let _ = instantiation_session.precheck_reachable_roots(&precheck_roots, &mut precheck_fuel);
    }

    let worker_count = jobs.max(1).min(classified.len());
    if worker_count > 1 {
        // Schedule heaviest function bodies first (LPT) so long tails start at
        // t=0 and shorter functions fill in dynamically across persistent workers,
        // while preserving deterministic earliest-original-index error reporting.
        let mut indexed: Vec<(usize, (&nir::program::Function, bool, bool, bool))> =
            classified.into_iter().enumerate().collect();
        indexed.sort_by(|a, b| {
            let span_a =
                a.1.0
                    .body
                    .source
                    .end
                    .saturating_sub(a.1.0.body.source.start);
            let span_b =
                b.1.0
                    .body
                    .source
                    .end
                    .saturating_sub(b.1.0.body.source.start);
            span_b.cmp(&span_a).then_with(|| a.0.cmp(&b.0))
        });
        let package_ref: &nir::program::Package = &package;
        let base_session = &instantiation_session;
        let context_ref = &context;
        let next_pos = std::sync::atomic::AtomicUsize::new(0);
        let earliest_err_idx = std::sync::atomic::AtomicUsize::new(usize::MAX);
        let first_err: std::sync::Mutex<Option<(usize, String)>> = std::sync::Mutex::new(None);
        let _outer_parallel = (worker_count > 1).then(crate::cleanup::enter_outer_parallel_scope);
        crate::package_cache::run_in_scoped_pool(worker_count, &|| {
            let mut checked_unconditional = std::collections::BTreeSet::new();
            let mut cleanup_scratch_package = None;
            let mut local_session = base_session.clone_phase_state();
            loop {
                let pos = next_pos.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if pos >= indexed.len() {
                    break;
                }
                let (orig_idx, (function, has_callables, has_effects, is_unconditional)) =
                    indexed[pos];
                if orig_idx > earliest_err_idx.load(std::sync::atomic::Ordering::Acquire) {
                    continue;
                }
                if let Err(err) = check_classified_primary_function(
                    context_ref,
                    package_ref,
                    locator,
                    drop,
                    function,
                    has_callables,
                    has_effects,
                    is_unconditional,
                    steps,
                    budget,
                    &mut checked_unconditional,
                    &mut cleanup_scratch_package,
                    &mut local_session,
                ) {
                    earliest_err_idx.fetch_min(orig_idx, std::sync::atomic::Ordering::Release);
                    let mut guard = first_err.lock().expect("check_nir err lock poisoned");
                    if guard.as_ref().is_none_or(|(prev, _)| orig_idx < *prev) {
                        *guard = Some((orig_idx, err));
                    }
                }
            }
        });
        if let Some((_, err)) = first_err.into_inner().expect("check_nir err lock poisoned") {
            return Err(err);
        }
    } else {
        let mut checked_unconditional = std::collections::BTreeSet::new();
        let mut cleanup_scratch_package = None;
        for (function, has_callables, has_effects, is_unconditional) in classified {
            check_classified_primary_function(
                &context,
                &package,
                locator,
                drop,
                function,
                has_callables,
                has_effects,
                is_unconditional,
                steps,
                budget,
                &mut checked_unconditional,
                &mut cleanup_scratch_package,
                &mut instantiation_session,
            )?;
        }
    }
    if single_shot {
        std::mem::forget(scan_session);
        std::mem::forget(instantiation_session);
        std::mem::forget((context, package));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn check_classified_primary_function<'a>(
    context: &'a crate::resources::ProtocolContext,
    package: &nir::program::Package,
    locator: Option<&elaboration::program::CallSourceLocator>,
    drop: nir::DeclarationId,
    function: &nir::program::Function,
    has_callables: bool,
    has_effects: bool,
    is_unconditional: bool,
    steps: usize,
    budget: elaboration::ptc::Budget,
    checked_unconditional: &mut std::collections::BTreeSet<nir::DeclarationId>,
    cleanup_scratch_package: &mut Option<nir::program::Package>,
    instantiation_session: &mut elaboration::materialization::InstantiationSession<'a>,
) -> Result<(), String> {
    if function.is_unsafe {
        return check_nir_function_directly(
            context,
            package,
            locator,
            drop,
            function,
            has_callables || has_effects,
            budget,
        );
    }

    if is_unconditional {
        if checked_unconditional.contains(&function.declaration) {
            return Ok(());
        }
        let mut fn_steps = steps;
        match crate::cleanup::prepare_checked_source_with_scratch(
            context,
            iir::InstanceKey {
                declaration: function.declaration,
                arguments: vec![].into(),
            },
            &mut fn_steps,
            budget,
            cleanup_scratch_package,
            instantiation_session,
        ) {
            Ok(executable) => {
                executable.graph.validate(&mut fn_steps)?;
                for sched in &executable.schedule.functions {
                    if sched.context.is_empty() && sched.instance.arguments.is_empty() {
                        checked_unconditional.insert(sched.instance.declaration);
                    }
                }
            }
            Err(err) if err.contains("IIR non-direct effects require control ABI lowering") => {
                check_nir_function_directly(
                    context,
                    package,
                    locator,
                    drop,
                    function,
                    has_callables || has_effects,
                    budget,
                )?;
            }
            Err(err) => {
                return Err(
                    crate::diagnostic_render::emit_and_format_verification_error(
                        Some("resource verification failed"),
                        &err,
                        &package.expansion_sources,
                        locator,
                        None,
                        None,
                    ),
                );
            }
        }
    } else {
        check_borrowed_or_higher_order_function(
            context,
            package,
            locator,
            drop,
            function,
            has_callables || has_effects,
            budget,
            cleanup_scratch_package,
            instantiation_session,
        )?;
    }
    Ok(())
}

fn collect_parameter_borrows(
    session: &mut elaboration::verification::PackageSession<'_>,
    function: &nir::program::Function,
    text_provenance: elaboration::verification::memory::TextProvenance,
    fuel: &mut usize,
) -> Result<
    (
        Vec<(usize, nir::Term)>,
        Vec<elaboration::verification::moves::BorrowedField>,
    ),
    String,
> {
    let nir::Term::Function { parameters, .. } = function.signature.callable_signature() else {
        return Err("resource verification function lacks a callable signature".into());
    };
    let mut borrows = Vec::new();
    let mut fields = Vec::new();
    for (index, parameter) in parameters.iter().enumerate() {
        if let Some((_, subject)) = session.pointer_representation(&parameter.ty, fuel)? {
            borrows.push((index, subject));
        }
        if parameter.sort != nir::Sort::Runtime
            && matches!(
                parameter.ty,
                nir::Term::Primitive(nir::Primitive::Type) | nir::Term::ClosureContextType
            )
        {
            continue;
        }
        for leaf in session.pointer_input_layout(&parameter.ty, text_provenance, fuel)? {
            if !leaf.input_fields.is_empty() {
                fields.push(elaboration::verification::moves::BorrowedField {
                    parameter: index,
                    fields: leaf.input_fields,
                    pointee: leaf.pointee,
                });
            }
        }
    }
    for (offset, env) in function.env_parameters.iter().enumerate() {
        let index = parameters.len() + offset;
        if let Some((_, subject)) = session.pointer_representation(&env.ty, fuel)? {
            borrows.push((index, subject));
        }
        for leaf in session.pointer_input_layout(&env.ty, text_provenance, fuel)? {
            if !leaf.input_fields.is_empty() {
                fields.push(elaboration::verification::moves::BorrowedField {
                    parameter: index,
                    fields: leaf.input_fields,
                    pointee: leaf.pointee,
                });
            }
        }
    }
    Ok((borrows, fields))
}

#[allow(clippy::too_many_arguments)]
fn check_borrowed_or_higher_order_function<'a>(
    context: &'a crate::resources::ProtocolContext,
    original_package: &nir::program::Package,
    locator: Option<&elaboration::program::CallSourceLocator>,
    drop: nir::DeclarationId,
    function: &nir::program::Function,
    is_higher_order: bool,
    budget: elaboration::ptc::Budget,
    scratch_package: &mut Option<nir::program::Package>,
    instantiation_session: &mut elaboration::materialization::InstantiationSession<'a>,
) -> Result<(), String> {
    let declaration = function.declaration;
    let entry_key = iir::InstanceKey {
        declaration,
        arguments: vec![].into(),
    };
    let mut roots = vec![entry_key.clone()];
    let mut fuel = budget.steps;
    let world = context.world();
    let base_package = context.package();
    let mut construction_budget = budget;

    for _round in 0..64 {
        let graph = match elaboration::materialization::extend_with_types_in_session(
            instantiation_session,
            &roots,
            &[],
            Default::default(),
            &mut construction_budget,
        ) {
            Ok(graph) => graph,
            Err(err) if err.contains("IIR non-direct effects require control ABI lowering") => {
                return check_nir_function_directly(
                    context,
                    original_package,
                    locator,
                    drop,
                    function,
                    is_higher_order,
                    budget,
                );
            }
            Err(err) => {
                return Err(
                    crate::diagnostic_render::emit_and_format_verification_error(
                        Some("resource verification failed"),
                        &err,
                        &original_package.expansion_sources,
                        locator,
                        None,
                        None,
                    ),
                );
            }
        };

        let generated_enums: Vec<nir::program::Enum> = graph
            .nominals
            .iter()
            .filter_map(|nominal| match &nominal.definition {
                iir::NominalDefinition::Enum(definition)
                    if !base_package
                        .enums
                        .iter()
                        .any(|source| source.declaration == definition.declaration) =>
                {
                    Some(definition.clone())
                }
                _ => None,
            })
            .collect();

        let local_runtime_instances: Vec<nir::program::RuntimeInstance> = graph
            .functions
            .iter()
            .map(|instance| nir::program::RuntimeInstance {
                declaration: instance.key.declaration,
                arguments: instance.key.arguments.to_vec(),
                function: instance.function.clone(),
                cleanup_accesses: Vec::new(),
            })
            .collect();

        let active_package: &nir::program::Package = if generated_enums.is_empty() {
            base_package
        } else {
            let view = scratch_package.get_or_insert_with(|| base_package.clone());
            view.enums.truncate(base_package.enums.len());
            view.runtime_instances.clear();
            view.enums.extend(generated_enums);
            view
        };

        let dispatch_catalog;
        let dispatch_source = if std::ptr::eq(active_package, base_package) {
            context.source()
        } else {
            dispatch_catalog = elaboration::materialization::BorrowedCatalog::new(active_package);
            elaboration::materialization::DeclarationSource::Prepared(&dispatch_catalog)
        };
        let graph_roots: Vec<(&nir::program::Function, &[nir::Term])> = graph
            .functions
            .iter()
            .map(|instance| (&instance.function, instance.key.arguments.as_ref()))
            .collect();
        let graph_has_text = elaboration::verification::memory::reachable_contains_str_in_source(
            active_package,
            Some(dispatch_source),
            &graph.dispatch,
            &graph_roots,
            &[],
            &[],
            &mut fuel,
        )?;
        let mut verification_session =
            elaboration::verification::PackageSession::new(active_package)
                .with_runtime_instances(&local_runtime_instances)
                .with_source(dispatch_source)
                .with_dispatch(&graph.dispatch)
                .with_global_runtime_deliveries(&graph.global_runtime_deliveries);

        let text_provenance = if graph_has_text {
            for root in &roots {
                verification_session
                    .infer_text_regions(root.declaration, &root.arguments, &mut fuel)
                    .map_err(|err| {
                        crate::diagnostic_render::emit_and_format_verification_error(
                            Some("resource verification failed"),
                            &err,
                            &graph.expansion_sources,
                            locator,
                            None,
                            None,
                        )
                    })?;
            }
            elaboration::verification::memory::TextProvenance::VerifiedByRegionAnalysis
        } else {
            elaboration::verification::memory::TextProvenance::Unchecked
        };

        let graph_fn = graph.function(&entry_key).ok_or_else(|| {
            "checked function instance is missing from materialized graph".to_string()
        })?;
        let (borrows, mut fields) = collect_parameter_borrows(
            &mut verification_session,
            &graph_fn.function,
            text_provenance,
            &mut fuel,
        )?;

        let mut copy_cache = std::collections::BTreeMap::new();
        let mut cleanup_session = verification_session
            .cleanup_session(&world, drop, budget)
            .require_runtime_instances()
            .with_text_provenance(text_provenance);

        let mut added_missing = false;
        let mut independent_ok = false;
        if !is_higher_order && !fields.is_empty() {
            let allowance = (fuel / 2).min(4096);
            let (result, missing) = crate::protocols::analyze_cleanup_in_session(
                &mut verification_session,
                Some(&mut cleanup_session),
                &mut copy_cache,
                &world,
                &context.items,
                &graph_fn.function,
                allowance,
                budget,
                &borrows,
                &[],
                &[],
                vec![],
                &[],
                &[],
                text_provenance,
            );
            for req in missing {
                let key = iir::InstanceKey {
                    declaration: req.declaration,
                    arguments: req.arguments.into(),
                };
                if !roots.contains(&key) {
                    roots.push(key);
                    added_missing = true;
                }
            }
            if added_missing {
                continue;
            }
            match result {
                Ok(_) => {
                    fields.clear();
                    independent_ok = true;
                }
                Err(_) => fuel = fuel.saturating_sub(allowance),
            }
        }

        let mut skip_cleanup_due_to_dynamic_call = false;
        if !is_higher_order && !independent_ok && (!borrows.is_empty() || !fields.is_empty()) {
            match verification_session.infer_memory(
                entry_key.declaration,
                &entry_key.arguments,
                text_provenance,
                &mut fuel,
            ) {
                Ok(footprint) => {
                    if &footprint.signature != graph_fn.function.signature.callable_signature() {
                        return Err(
                            "borrowed helper signature disagrees with memory footprint".into()
                        );
                    }
                }
                Err(reason)
                    if reason.contains("dynamic call requires a richer memory contract") =>
                {
                    skip_cleanup_due_to_dynamic_call = true;
                }
                Err(reason) => {
                    return Err(
                        crate::diagnostic_render::emit_and_format_verification_error(
                            Some("resource verification failed"),
                            &format!("borrowed helper {}: {reason}", graph_fn.function.name),
                            &graph.expansion_sources,
                            locator,
                            None,
                            None,
                        ),
                    );
                }
            }
        }

        if !independent_ok && !skip_cleanup_due_to_dynamic_call {
            let (result, missing) = crate::protocols::analyze_cleanup_in_session(
                &mut verification_session,
                Some(&mut cleanup_session),
                &mut copy_cache,
                &world,
                &context.items,
                &graph_fn.function,
                fuel,
                budget,
                &borrows,
                &[],
                &[],
                vec![],
                &fields,
                &[],
                text_provenance,
            );
            for req in missing {
                let key = iir::InstanceKey {
                    declaration: req.declaration,
                    arguments: req.arguments.into(),
                };
                if !roots.contains(&key) {
                    roots.push(key);
                    added_missing = true;
                }
            }
            if added_missing {
                continue;
            }
            result.map_err(|err| {
                crate::diagnostic_render::emit_and_format_move_error(
                    "resource verification failed",
                    &err,
                    &graph.expansion_sources,
                    locator,
                    None,
                    None,
                )
            })?;
        }

        std::mem::drop(cleanup_session);
        for instance in &graph.functions {
            let mut contract_limits = elaboration::verification::Limits::default();
            contract_limits.arithmetic.steps = fuel;
            let checked = verification_session
                .validate_residual_contracts(&instance.function, &mut contract_limits);
            fuel = contract_limits.arithmetic.steps;
            checked.map_err(|err| {
                crate::diagnostic_render::emit_and_format_flow_error(
                    "resource verification failed",
                    &err,
                    &graph.expansion_sources,
                    locator,
                    None,
                    None,
                )
            })?;
        }
        return Ok(());
    }

    Err("resource verification exceeded cleanup instantiation rounds".into())
}

/// Fallback direct-NIR resource verification for functions that cannot be
/// lowered as standalone IIR entry roots (such as `unsafe fn` definitions or
/// `async` effect functions pending IIR control ABI lowering).
fn check_nir_function_directly(
    context: &crate::resources::ProtocolContext,
    original_package: &nir::program::Package,
    locator: Option<&elaboration::program::CallSourceLocator>,
    drop: nir::DeclarationId,
    function: &nir::program::Function,
    is_higher_order: bool,
    budget: elaboration::ptc::Budget,
) -> Result<(), String> {
    let package = context.package();
    let mut fuel = budget.steps;
    let world = context.world();

    let fn_has_text = elaboration::verification::memory::reachable_contains_str_in_source(
        package,
        Some(context.source()),
        &package.dispatch_instances,
        &[(function, &[])],
        &[],
        &[],
        &mut fuel,
    )?;

    let mut verification_session = elaboration::verification::PackageSession::new(package)
        .with_source(context.source())
        .with_dispatch(&package.dispatch_instances)
        .with_global_runtime_deliveries(&package.global_runtime_deliveries);

    let text_provenance = if fn_has_text {
        verification_session
            .infer_text_regions(function.declaration, &[], &mut fuel)
            .map_err(|err| {
                crate::diagnostic_render::emit_and_format_verification_error(
                    Some("resource verification failed"),
                    &err,
                    &original_package.expansion_sources,
                    locator,
                    None,
                    None,
                )
            })?;
        elaboration::verification::memory::TextProvenance::VerifiedByRegionAnalysis
    } else {
        elaboration::verification::memory::TextProvenance::Unchecked
    };

    let (borrows, mut fields) = collect_parameter_borrows(
        &mut verification_session,
        function,
        text_provenance,
        &mut fuel,
    )?;
    let mut copy_cache = std::collections::BTreeMap::new();
    let mut cleanup_session = verification_session
        .cleanup_session(&world, drop, budget)
        .with_text_provenance(text_provenance);

    let mut independent_ok = false;
    if !is_higher_order && !fields.is_empty() {
        let allowance = (fuel / 2).min(4096);
        let (result, _) = crate::protocols::analyze_cleanup_in_session(
            &mut verification_session,
            Some(&mut cleanup_session),
            &mut copy_cache,
            &world,
            &context.items,
            function,
            allowance,
            budget,
            &borrows,
            &[],
            &[],
            vec![],
            &[],
            &[],
            text_provenance,
        );
        match result {
            Ok(_) => {
                fields.clear();
                independent_ok = true;
            }
            Err(_) => fuel = fuel.saturating_sub(allowance),
        }
    }

    if !independent_ok {
        let (result, _) = crate::protocols::analyze_cleanup_in_session(
            &mut verification_session,
            Some(&mut cleanup_session),
            &mut copy_cache,
            &world,
            &context.items,
            function,
            fuel,
            budget,
            &borrows,
            &[],
            &[],
            vec![],
            &fields,
            &[],
            text_provenance,
        );
        result.map_err(|err| {
            crate::diagnostic_render::emit_and_format_move_error(
                "resource verification failed",
                &err,
                &original_package.expansion_sources,
                locator,
                None,
                None,
            )
        })?;
    }

    std::mem::drop(cleanup_session);
    let mut contract_limits = elaboration::verification::Limits::default();
    contract_limits.arithmetic.steps = fuel;
    verification_session
        .validate_residual_contracts(function, &mut contract_limits)
        .map_err(|err| {
            crate::diagnostic_render::emit_and_format_flow_error(
                "resource verification failed",
                &err,
                &original_package.expansion_sources,
                locator,
                None,
                None,
            )
        })?;
    Ok(())
}

/// Resource protocol selectors must reach elaboration before pure bodies are checked.
pub fn compile_with_resource_protocols(
    options: &Options,
    copy: Option<&str>,
    drop: Option<&str>,
) -> Result<Artifact, String> {
    compile_bound_with_resource_protocols(options, copy, drop).map(|(artifact, _)| artifact)
}

/// Keep source-selected identities available to downstream execution.
pub fn compile_bound_with_resource_protocols(
    options: &Options,
    copy: Option<&str>,
    drop: Option<&str>,
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    compile_bound_with_host_protocols(options, copy, drop, None, None, None, &[])
}

/// Keep HIR alive while an explicit comptime invocation publishes definitions.
pub fn invoke_comptime(
    options: &Options,
    entry: &str,
    fuel: u64,
    copy: Option<&str>,
    drop: Option<&str>,
) -> Result<comptime_interpretor::Value, String> {
    invoke_comptime_with_definition_fuel(options, entry, fuel, 1_000_000, copy, drop)
}

/// Execute with separate VM and generated-definition structural allowances.
pub fn invoke_comptime_with_definition_fuel(
    options: &Options,
    entry: &str,
    fuel: u64,
    definition_fuel: usize,
    copy: Option<&str>,
    drop: Option<&str>,
) -> Result<comptime_interpretor::Value, String> {
    let mut selectors = source_protocols(options);
    selectors.copy = copy;
    selectors.drop = drop;
    let mut structural_fuel = definition_fuel;
    let mut invocation = crate::packages::BuilderInvocation {
        entry,
        structural_fuel: &mut structural_fuel,
        invocation_fuel: fuel,
        value: None,
    };
    compile_bound_for_target_with_invocation(
        options,
        0,
        &Default::default(),
        selectors,
        None,
        Some(&mut invocation),
    )?;
    invocation
        .value
        .ok_or_else(|| "comptime invocation requires NIR".into())
}

pub fn compile_bound_with_host_protocols(
    options: &Options,
    copy: Option<&str>,
    drop: Option<&str>,
    host_fma: Option<&str>,
    host_sqrt: Option<&str>,
    host_copysign: Option<&str>,
    host_intrinsics: &[(nir::intrinsics::Operation, String)],
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    compile_bound_with_host_protocols_and_catalog(
        options,
        copy,
        drop,
        host_fma,
        host_sqrt,
        host_copysign,
        host_intrinsics,
        false,
    )
    .map(|(artifact, protocols, _)| (artifact, protocols))
}

#[allow(clippy::too_many_arguments)]
pub fn compile_bound_with_host_protocols_and_catalog(
    options: &Options,
    copy: Option<&str>,
    drop: Option<&str>,
    host_fma: Option<&str>,
    host_sqrt: Option<&str>,
    host_copysign: Option<&str>,
    host_intrinsics: &[(nir::intrinsics::Operation, String)],
    reachable_upstream_only: bool,
) -> Result<
    (
        Artifact,
        elaboration::program::Protocols,
        Option<elaboration::materialization::PreparedCatalog>,
    ),
    String,
> {
    let mut selectors = source_protocols(options);
    selectors.host_fma = host_fma;
    selectors.host_sqrt = host_sqrt;
    selectors.host_copysign = host_copysign;
    selectors.host_intrinsics = host_intrinsics;
    selectors.copy = copy;
    selectors.drop = drop;
    compile_bound_for_target_with_options(
        options,
        0,
        &Default::default(),
        selectors,
        None,
        None,
        reachable_upstream_only,
    )
}

fn resolve_native_host_target(options: &Options) -> Result<nir::target::TargetData, String> {
    options.build_targets.validate_stage(options.emit)?;
    if let Some(configured) = options.build_targets.resolve_layout(0, None)? {
        return Ok(configured);
    }
    crate::host::Toolchain::default()
        .target_layout()?
        .semantic_target()
}

pub fn compile_bound_for_native_host(
    options: &Options,
    copy: Option<&str>,
    drop: Option<&str>,
    host_fma: Option<&str>,
    host_sqrt: Option<&str>,
    host_copysign: Option<&str>,
    host_intrinsics: &[(nir::intrinsics::Operation, String)],
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    compile_bound_for_native_host_with_catalog(
        options,
        copy,
        drop,
        host_fma,
        host_sqrt,
        host_copysign,
        host_intrinsics,
    )
    .map(|(artifact, protocols, _)| (artifact, protocols))
}

pub fn compile_bound_for_native_host_with_catalog(
    options: &Options,
    copy: Option<&str>,
    drop: Option<&str>,
    host_fma: Option<&str>,
    host_sqrt: Option<&str>,
    host_copysign: Option<&str>,
    host_intrinsics: &[(nir::intrinsics::Operation, String)],
) -> Result<
    (
        Artifact,
        elaboration::program::Protocols,
        Option<elaboration::materialization::PreparedCatalog>,
    ),
    String,
> {
    let target = resolve_native_host_target(options)?;
    let mut selectors = source_protocols(options);
    selectors.host_fma = host_fma;
    selectors.host_sqrt = host_sqrt;
    selectors.host_copysign = host_copysign;
    selectors.host_intrinsics = host_intrinsics;
    selectors.copy = copy;
    selectors.drop = drop;
    compile_bound_for_target_with_options(
        options,
        0,
        &Default::default(),
        selectors,
        Some(target),
        None,
        true,
    )
}

/// Discovery can succeed without a backend for target-independent sources.
/// The native runner diagnoses toolchain failures for tests actually selected;
/// no target-dependent integer is admitted when this query is unavailable.
pub fn native_test_target() -> Option<nir::target::TargetData> {
    crate::host::Toolchain::default()
        .target_layout()
        .ok()?
        .semantic_target()
        .ok()
}

fn resolve_native_test_target(
    options: &Options,
) -> Result<Option<nir::target::TargetData>, String> {
    options.build_targets.validate_stage(options.emit)?;
    if let Some(configured) = options.build_targets.resolve_layout(0, None)? {
        return Ok(Some(configured));
    }
    Ok(native_test_target())
}

pub fn compile_bound_for_native_tests(
    options: &Options,
    copy: Option<&str>,
    drop: Option<&str>,
    host_fma: Option<&str>,
    host_sqrt: Option<&str>,
    host_copysign: Option<&str>,
    host_intrinsics: &[(nir::intrinsics::Operation, String)],
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    compile_bound_for_native_tests_with_catalog(
        options,
        copy,
        drop,
        host_fma,
        host_sqrt,
        host_copysign,
        host_intrinsics,
    )
    .map(|(artifact, protocols, _)| (artifact, protocols))
}

pub fn compile_bound_for_native_tests_with_catalog(
    options: &Options,
    copy: Option<&str>,
    drop: Option<&str>,
    host_fma: Option<&str>,
    host_sqrt: Option<&str>,
    host_copysign: Option<&str>,
    host_intrinsics: &[(nir::intrinsics::Operation, String)],
) -> Result<
    (
        Artifact,
        elaboration::program::Protocols,
        Option<elaboration::materialization::PreparedCatalog>,
    ),
    String,
> {
    let target = resolve_native_test_target(options)?;
    let mut selectors = source_protocols(options);
    selectors.host_fma = host_fma;
    selectors.host_sqrt = host_sqrt;
    selectors.host_copysign = host_copysign;
    selectors.host_intrinsics = host_intrinsics;
    selectors.copy = copy;
    selectors.drop = drop;
    compile_bound_for_target_with_options(
        options,
        0,
        &Default::default(),
        selectors,
        target,
        None,
        true,
    )
}

/// Compile for concrete IIR instantiation (`dump --emit iir`), hydrating only
/// reachable upstream declarations and retaining the elaboration catalog.
pub fn compile_for_instantiation_with_catalog(
    options: &Options,
) -> Result<
    (
        Artifact,
        Option<elaboration::materialization::PreparedCatalog>,
    ),
    String,
> {
    compile_bound_for_target_with_options(
        options,
        0,
        &Default::default(),
        source_protocols(options),
        None,
        None,
        true,
    )
    .map(|(artifact, _, catalog)| (artifact, catalog))
}

/// Compile one selected source package under a driver-assigned semantic identity.
/// Other packages are loaded only when a sysroot is explicitly supplied.
pub fn compile_in_package(options: &Options, package_identity: u64) -> Result<Artifact, String> {
    compile_in_package_with_protocols(options, package_identity, &Default::default())
}

/// Compile using language-item identities selected by the trusted build driver.
pub fn compile_in_package_with_protocols(
    options: &Options,
    package_identity: u64,
    protocols: &elaboration::program::Protocols,
) -> Result<Artifact, String> {
    compile_in_package_with_source_protocols(
        options,
        package_identity,
        protocols,
        source_protocols(options),
    )
}

/// Resolve explicit protocol selectors before behavior validation.
pub fn compile_in_package_with_source_protocols(
    options: &Options,
    package_identity: u64,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
) -> Result<Artifact, String> {
    compile_bound(options, package_identity, protocols, selectors).map(|(artifact, _)| artifact)
}

fn compile_bound(
    options: &Options,
    package_identity: u64,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    compile_bound_for_target(options, package_identity, protocols, selectors, None)
}

/// Compile for explicit semantic target facts supplied by the build driver.
pub fn compile_for_target(
    options: &Options,
    target: nir::target::TargetData,
) -> Result<Artifact, String> {
    compile_bound_for_target(
        options,
        0,
        &Default::default(),
        source_protocols(options),
        Some(target),
    )
    .map(|(artifact, _)| artifact)
}

/// Compile with explicit source protocols and optional target facts supplied by
/// the build driver; retain the selected protocol identities for later stages.
pub fn compile_bound_for_target(
    options: &Options,
    package_identity: u64,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    target: Option<nir::target::TargetData>,
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    compile_bound_for_target_with_invocation(
        options,
        package_identity,
        protocols,
        selectors,
        target,
        None,
    )
}

fn compile_bound_for_target_with_invocation(
    options: &Options,
    package_identity: u64,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    target: Option<nir::target::TargetData>,
    invocation: Option<&mut crate::packages::BuilderInvocation<'_>>,
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    compile_bound_for_target_with_options(
        options,
        package_identity,
        protocols,
        selectors,
        target,
        invocation,
        false,
    )
    .map(|(artifact, protocols, _)| (artifact, protocols))
}

fn compile_bound_for_target_with_options(
    options: &Options,
    package_identity: u64,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    target: Option<nir::target::TargetData>,
    invocation: Option<&mut crate::packages::BuilderInvocation<'_>>,
    reachable_upstream_only: bool,
) -> Result<
    (
        Artifact,
        elaboration::program::Protocols,
        Option<elaboration::materialization::PreparedCatalog>,
    ),
    String,
> {
    options.build_modes.validate_stage(options.emit)?;
    options.build_targets.validate_stage(options.emit)?;
    let target = options
        .build_targets
        .resolve_layout(package_identity, target)?;
    source_protocols(options).validate_stage(options.emit)?;
    selectors.validate_stage(options.emit)?;
    let cwd = std::env::current_dir()
        .map_err(|error| format!("cannot determine the current directory: {error}"))?;
    let mut config = CompilerConfig::new("input", cwd);
    config.sysroot_override = options.sysroot.clone();
    let sess = Session::new(config);
    if let Some(path) = &options.sysroot {
        if !intrinsic::sysroot::Sysroot::is_valid_minimal_dir(path) {
            return Err(format!(
                "invalid sysroot '{}': expected a directory containing builtin/",
                path.display()
            ));
        }
        let use_sysroot_for_ast = options.emit == Emit::Ast
            && std::fs::read_to_string(&options.input)
                .map(|src| macro_expander::scan_referenced_macro_roots(&src).has_non_builtin_macros)
                .unwrap_or(false);
        if options.emit != Emit::Ast || use_sysroot_for_ast {
            return compile_sysroot(
                options,
                package_identity,
                path,
                protocols,
                selectors,
                target,
                invocation,
                reachable_upstream_only,
            );
        }
    }

    let configured = options
        .build_modes
        .bind([package_identity], package_identity, protocols)?;
    let configured =
        options
            .build_targets
            .bind([package_identity], package_identity, &configured)?;
    let protocols = &configured;
    let source_file = sess
        .source_map
        .load_file(&options.input)
        .map_err(|error| format!("cannot read input '{}': {error}", options.input.display()))?;
    let _ = source_file
        .src
        .as_ref()
        .ok_or_else(|| format!("source text unavailable for '{}'", options.input.display()))?;

    let mut instance = CompilerInstance::new(&sess);
    let file_id = instance.vfs_mut().add_file(
        std::path::PathBuf::from(options.input.file_name().ok_or("input has no file name")?),
        source_file.clone(),
    );
    instance.vfs_mut().selected_root = Some(file_id);

    let mut macro_budget = macro_expander::MacroBudget::default();
    let (expanded, lex_errors) =
        match macro_expander::expand_source_file(&sess.source_map, &source_file, &mut macro_budget)
        {
            Ok(result) => result,
            Err(error) => {
                error.emit(&instance.diag_ctx, source_file.start_pos);
                return Err(crate::diagnostic_render::failure_summary(
                    &instance.diag_ctx,
                    "macro expansion",
                ));
            }
        };
    for error in &lex_errors {
        error.emit(&instance.diag_ctx, source_file.start_pos);
    }
    if instance.diag_ctx.has_errors() {
        return Err(crate::diagnostic_render::failure_summary(
            &instance.diag_ctx,
            "lexing",
        ));
    }

    let mut parser = Parser::new(
        &sess.source_map,
        expanded.tokens,
        expanded.symbols,
        expanded.start_pos,
    );
    parser.parse(&instance.diag_ctx);
    if instance.diag_ctx.has_errors() {
        return Err(crate::diagnostic_render::failure_summary(
            &instance.diag_ctx,
            "parsing",
        ));
    }
    let ast = parser.finalize();
    ast.validate_structure()
        .map_err(|error| error.to_string())?;
    if options.emit == Emit::Ast {
        let dump = ast.dump_to_s_expression(ast.root, &sess.source_map);
        let protocols = protocols.clone();
        if options.incremental.single_shot {
            std::mem::forget(ast);
            std::mem::forget(instance);
            std::mem::forget(sess);
        }
        return Ok((Artifact::Ast(dump), protocols, None));
    }
    instance.vfs_mut().set_ast(file_id, ast);

    // A selected main/lib entry gives the driver a bounded source-root input.
    // Standalone source files continue to compile without scanning neighbours.
    if matches!(
        options.input.file_name().and_then(|name| name.to_str()),
        Some("main.fl" | "lib.fl")
    ) {
        let directory = options
            .input
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new("."));
        let mut exclusions: Vec<_> = crate::macro_host::scripts_exclusion(&options.input)
            .into_iter()
            .collect();
        if let Some(bin_dir) = crate::pkg::manifest::package_bin_dir_exclusion(&options.input) {
            exclusions.push(bin_dir);
        }
        let (files, directories) = discover_sources_excluding(directory, &exclusions)?;
        instance.vfs_mut().source_directories = directories;
        for relative in files {
            if relative == std::path::Path::new(options.input.file_name().unwrap()) {
                continue;
            }
            let path = directory.join(&relative);
            if let Some(output) = &options.output {
                if let (Ok(source), Ok(destination)) =
                    (std::fs::metadata(&path), std::fs::metadata(output))
                {
                    #[cfg(unix)]
                    let same = {
                        use std::os::unix::fs::MetadataExt;
                        source.dev() == destination.dev() && source.ino() == destination.ino()
                    };
                    #[cfg(not(unix))]
                    let same = path.canonicalize().ok() == output.canonicalize().ok();
                    if same {
                        return Err("output must not refer to a discovered source file".into());
                    }
                }
            }

            let file = sess
                .source_map
                .load_file(&path)
                .map_err(|e| format!("cannot read source '{}': {e}", path.display()))?;
            instance.vfs_mut().add_file(relative, file);
        }
    }

    let module_tree =
        resolve::build_module_tree(&sess.source_map, &instance.diag_ctx, &mut instance.vfs);
    for error in &module_tree.errors {
        error.emit(&instance.diag_ctx, source_file.start_pos);
    }
    if instance.diag_ctx.has_errors() {
        return Err(crate::diagnostic_render::failure_summary(
            &instance.diag_ctx,
            "name resolution",
        ));
    }
    let file_scope = module_tree
        .file_scopes
        .get(&file_id)
        .copied()
        .ok_or_else(|| "name resolution did not produce an input file scope".to_string())?;

    ast_lowering::set_providers(&mut instance.db.providers);
    let ast = instance
        .vfs
        .get_ast(file_id)
        .ok_or_else(|| "parsed input is unavailable for lowering".to_string())?
        .clone();
    let mut hir_input = middle::HirQueryInput::new(
        Arc::new(ast),
        file_id,
        Arc::new(module_tree),
        file_scope,
        &sess.source_map,
        Arc::clone(&instance.diag_ctx),
    );
    for (id, _) in instance.vfs.files() {
        if id == file_id {
            continue;
        }
        let ast = instance
            .vfs
            .get_ast(id)
            .ok_or("discovered source was not parsed")?;
        let scope = *hir_input
            .module_tree
            .file_scopes
            .get(&id)
            .ok_or("source has no module scope")?;
        hir_input
            .additional_files
            .push((id, Arc::new(ast.clone()), scope));
    }
    instance.set_hir_input(Arc::new(hir_input));
    let package = instance
        .enter(|compiler| compiler.try_hir_package())
        .map_err(|err| format!("HIR lowering query failed: {err}"))?;
    if instance.diag_ctx.has_errors() {
        return Err(crate::diagnostic_render::failure_summary(
            &instance.diag_ctx,
            "HIR lowering",
        ));
    }
    if matches!(
        options.emit,
        Emit::Nir | Emit::Attributes | Emit::MergedAttributes
    ) {
        let mut protocols = crate::protocols::type_constructors::resolve_source(
            package.package(),
            &[(0, package_identity, "input")],
            selectors,
            protocols,
        )?;
        protocols
            .package_names
            .entry(package_identity)
            .or_insert_with(|| "input".to_string());
        if protocols.source_locator.is_none() {
            protocols.source_locator = Some(std::sync::Arc::new(source_locator_from_map(
                &sess.source_map,
            )));
        }
        if matches!(options.emit, Emit::Attributes | Emit::MergedAttributes) {
            let attributes = elaboration::program::attributes::inspect(
                package.package(),
                &std::collections::BTreeMap::from([(0, package_identity)]),
                &protocols,
                target,
            )
            .map_err(|error| format!("attribute inspection failed: {error}"))?;
            let artifact = attribute_artifact(package.package(), attributes, options.emit)?;
            if options.incremental.single_shot {
                std::mem::forget(package);
                std::mem::forget(instance);
                std::mem::forget(sess);
            }
            return Ok((artifact, protocols, None));
        }
        let (program, _, warnings, prepared_catalog) =
            elaboration::program::elaborate_packages_incremental_with_catalog(
                package.package(),
                &std::collections::BTreeMap::from([(0, package_identity)]),
                &protocols,
                target,
                &elaboration::program::IncrementalOptions {
                    verified_upstream_packages: std::collections::BTreeSet::new(),
                    jobs: Some(options.incremental.effective_jobs()),
                    single_shot: options.incremental.single_shot,
                    ..Default::default()
                },
            )
            .map_err(|error| {
                crate::diagnostic_render::emit_and_format_elaboration_error(
                    &instance.diag_ctx,
                    "elaboration failed",
                    &error,
                    &[],
                )
            })?;
        emit_elaboration_warnings(&instance.diag_ctx, &warnings);
        crate::protocols::type_constructors::validate(&program, &protocols)?;
        let (program, driver_catalog) = if let Some(invocation) = invocation {
            (
                invocation.execute(
                    program,
                    package_identity,
                    package.package().next_definition_index(),
                    &protocols,
                )?,
                None,
            )
        } else {
            (program, Some(prepared_catalog))
        };
        if options.incremental.single_shot {
            std::mem::forget(package);
            std::mem::forget(instance);
            std::mem::forget(sess);
        }
        return Ok((Artifact::Nir(program), protocols, driver_catalog));
    }
    let dump = package.package().dump_to_lisp();
    let protocols = protocols.clone();
    if options.incremental.single_shot {
        std::mem::forget(package);
        std::mem::forget(instance);
        std::mem::forget(sess);
    }
    Ok((Artifact::Hir(dump), protocols, None))
}

pub(crate) fn source_locator_from_map(
    source_map: &rustc_span::SourceMap,
) -> elaboration::program::CallSourceLocator {
    source_locator_from_map_with_preloaded(source_map, None, None)
}

pub(crate) fn source_locator_from_map_with_preloaded(
    source_map: &rustc_span::SourceMap,
    root: Option<&std::path::Path>,
    preloaded: Option<&std::collections::HashMap<std::path::PathBuf, std::sync::Arc<str>>>,
) -> elaboration::program::CallSourceLocator {
    use rustc_span::FileNameDisplayPreference;
    let files = source_map
        .files()
        .iter()
        .map(|sf| {
            let end_pos = sf.src.as_deref().map_or(sf.start_pos.0, |text| {
                sf.start_pos.0.saturating_add(text.len() as u32)
            });
            let preloaded_src = preloaded.and_then(|map| {
                let rustc_span::FileName::Real(real) = &sf.name else {
                    return None;
                };
                let local_path = real.local_path()?;
                if let Some(arc) = map.get(local_path) {
                    return Some(std::sync::Arc::clone(arc));
                }
                root.and_then(|base| map.get(&base.join(local_path)))
                    .map(std::sync::Arc::clone)
            });
            let src = preloaded_src.or_else(|| {
                sf.src
                    .as_deref()
                    .map(|text| std::sync::Arc::<str>::from(text.as_str()))
            });
            elaboration::program::CallSourceFile {
                name: sf
                    .name
                    .display(FileNameDisplayPreference::Local)
                    .to_string(),
                start_pos: sf.start_pos.0,
                end_pos,
                lines: std::sync::OnceLock::new(),
                src,
            }
        })
        .collect();
    elaboration::program::CallSourceLocator { files }
}

pub(crate) fn source_protocols(
    options: &Options,
) -> crate::protocols::type_constructors::Selectors<'_> {
    crate::protocols::type_constructors::Selectors {
        dispatch_fuel: options.dispatch_fuel,
        host_fma: None,
        host_sqrt: None,
        host_copysign: None,
        comptime_intrinsics: &options.comptime_intrinsics,
        host_intrinsics: &[],
        list_pattern: options.list_pattern_protocol.as_deref(),
        comptime_list_pattern: options.comptime_list_pattern_protocol.as_deref(),
        stable_list_pattern: options.stable_list_pattern_protocol.as_deref(),
        list_pattern_endless: options.list_pattern_endless_protocol.as_deref(),
        stable_list_pattern_endless: options.stable_list_pattern_endless_protocol.as_deref(),
        range_full: options.range_full_type.as_deref(),
        range_from: options.range_from_type.as_deref(),
        range_to: options.range_to_type.as_deref(),
        range_to_inclusive: options.range_to_inclusive_type.as_deref(),
        range: options.range_type.as_deref(),
        range_inclusive: options.range_inclusive_type.as_deref(),
        range_end: options.range_end_type.as_deref(),
        range_pattern: options.range_pattern_protocol.as_deref(),
        stable_range_pattern: options.stable_range_pattern_protocol.as_deref(),
        concat: options.concat_protocol.as_deref(),
        comptime_concat: options.comptime_concat_protocol.as_deref(),
        concat_pattern: options.concat_pattern_protocol.as_deref(),
        stable_concat_pattern: options.stable_concat_pattern_protocol.as_deref(),
        map_pattern: options.map_pattern_protocol.as_deref(),
        stable_map_pattern: options.stable_map_pattern_protocol.as_deref(),
        struct_pattern: options.struct_pattern_protocol.as_deref(),
        stable_struct_pattern: options.stable_struct_pattern_protocol.as_deref(),
        type_pattern: options.type_pattern_protocol.as_deref(),
        iterator: options.iterator_protocol.as_deref(),
        into_iterator: options.into_iterator_protocol.as_deref(),
        variadic_collector: options.variadic_collector_protocol.as_deref(),
        try_variadic_collector: options.try_variadic_collector_protocol.as_deref(),
        extended_variadic_collector: options.extended_variadic_collector_protocol.as_deref(),
        clone: None,
        copy: None,
        default_trait: None,
        drop: None,
        index: options.index_protocol.as_deref(),
        index_mut: options.index_mut_protocol.as_deref(),
        space_apply: options.space_apply_protocol.as_deref(),
        comptime_index: options.comptime_index_protocol.as_deref(),
        ordering: options.ord_protocol.as_deref(),
        equality: options.eq_protocol.as_deref(),
        comptime_ordering: options.comptime_ord_protocol.as_deref(),
        comptime_equality: options.comptime_eq_protocol.as_deref(),
        literal_into: options.literal_into_protocol.as_deref(),
        implies: options.implies_protocol.as_deref(),
        comptime_implies: options.comptime_implies_protocol.as_deref(),
        handle_error: None,
        handle_effect: None,
        handle_capturing_effect: None,
        async_handle: None,
        deref: options.deref_protocol.as_deref(),
        deref_mut: options.deref_mut_protocol.as_deref(),
        reference: options.reference_protocol.as_deref(),
        as_cell: None,
        implicit_passing: options.implicit_passing_protocol.as_deref(),
        call_context: options.call_context_type.as_deref(),
        call_description: options.call_description_type.as_deref(),
        source_span: options.source_span_type.as_deref(),
        arithmetic: std::array::from_fn(|index| options.arithmetic_protocols[index].as_deref()),
        compound_arithmetic: std::array::from_fn(|index| {
            options.compound_arithmetic_protocols[index].as_deref()
        }),
        comptime_compound_arithmetic: std::array::from_fn(|index| {
            options.comptime_compound_arithmetic_protocols[index].as_deref()
        }),
        comptime_arithmetic: std::array::from_fn(|index| {
            options.comptime_arithmetic_protocols[index].as_deref()
        }),
        splice: options.splice_protocol.as_deref(),
        meta_list: options.meta_list_type.as_deref(),
        tuple: options.tuple_type.as_deref(),
        array: options.array_type.as_deref(),
        maybe_uninit_storage: options.maybe_uninit_storage_type.as_deref(),
        manually_drop_storage: options.manually_drop_storage_type.as_deref(),
    }
}

#[allow(clippy::too_many_arguments)]
fn compile_sysroot(
    options: &Options,
    identity: u64,
    root: &std::path::Path,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    target: Option<nir::target::TargetData>,
    invocation: Option<&mut crate::packages::BuilderInvocation<'_>>,
    reachable_upstream_only: bool,
) -> Result<
    (
        Artifact,
        elaboration::program::Protocols,
        Option<elaboration::materialization::PreparedCatalog>,
    ),
    String,
> {
    compile_sysroot_internal(
        options,
        identity,
        root,
        &[],
        protocols,
        selectors,
        target,
        invocation,
        reachable_upstream_only,
    )
}

/// Compile a primary source against `--sysroot` plus additional explicit library packages.
pub fn compile_sysroot_with_extra_packages(
    options: &Options,
    identity: u64,
    root: &std::path::Path,
    extra_packages: &[(&str, u64, &std::path::Path)],
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    target: Option<nir::target::TargetData>,
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    compile_sysroot_internal(
        options,
        identity,
        root,
        extra_packages,
        protocols,
        selectors,
        target,
        None,
        false,
    )
    .map(|(artifact, protocols, _)| (artifact, protocols))
}

#[allow(clippy::too_many_arguments)]
fn check_sysroot_internal(
    options: &Options,
    identity: u64,
    root: &std::path::Path,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    target: Option<nir::target::TargetData>,
) -> Result<(), String> {
    use crate::packages::SourcePackage;
    let mut packages = vec![SourcePackage {
        resolution_id: 0,
        identity,
        name: "input".into(),
        entry: options.input.clone(),
    }];
    let mut next_identity = 1u64;
    for name in ["builtin", "std", "meta", "build", "attrs", "verification"] {
        let directory = root.join(name);
        if !directory.exists() && directory.symlink_metadata().is_err() && name != "builtin" {
            continue;
        }
        let entry = directory.join("lib.fl");
        if !entry.is_file() {
            return Err(format!(
                "sysroot package '{name}' requires '{}'",
                entry.display()
            ));
        }
        while next_identity == identity {
            next_identity += 1;
        }
        packages.push(SourcePackage {
            resolution_id: packages.len() as u32,
            identity: next_identity,
            name: name.into(),
            entry,
        });
        next_identity += 1;
    }
    let sysroot_end = packages.len();
    let configured = options.build_modes.bind(
        packages.iter().map(|package| package.identity),
        identity,
        protocols,
    )?;
    let mut configured = options.build_targets.bind(
        packages.iter().map(|package| package.identity),
        identity,
        &configured,
    )?;
    let sysroot_ids: Vec<u64> = packages[1..sysroot_end]
        .iter()
        .map(|package| package.identity)
        .collect();
    let all_ids: Vec<u64> = packages.iter().map(|package| package.identity).collect();
    let fill_all = protocols.build_targets.is_empty();
    crate::build_context::TargetOptions::fill_default_host_targets(
        &mut configured,
        sysroot_ids,
        all_ids,
        identity,
        fill_all,
        target,
    );
    configured.builtin_implementation_packages.extend(
        packages[1..sysroot_end]
            .iter()
            .map(|package| package.identity),
    );
    let protocols = &configured;
    let mut dependencies = Vec::new();
    for requester in &packages {
        for provider in &packages[1..sysroot_end] {
            if sysroot_package_may_depend_on(&requester.name, &provider.name)
                && requester.resolution_id != provider.resolution_id
            {
                dependencies.push(resolve::DependencyEdge {
                    requester: requester.resolution_id,
                    alias: provider.name.clone(),
                    provider: provider.resolution_id,
                });
            }
        }
    }
    selectors.validate_stage(options.emit)?;
    let config_path = root.join("language-items.conf");
    crate::packages::protect_source_output(&config_path, options.output.as_deref())?;
    let defaults = crate::protocols::type_constructors::SysrootBindings::load(root)?;
    let host_intrinsics = defaults.merged_host_intrinsics(selectors, protocols);
    let comptime_intrinsics = defaults.merged_comptime_intrinsics(selectors, protocols);
    let full_selectors = defaults.apply(
        crate::protocols::type_constructors::Selectors {
            host_intrinsics: &host_intrinsics,
            comptime_intrinsics: &comptime_intrinsics,
            ..selectors
        },
        protocols,
    );
    let preludes: Vec<_> = packages[1..sysroot_end]
        .iter()
        .filter(|package| package.name != "std")
        .map(|package| package.resolution_id)
        .collect();
    let config_files = [config_path];
    crate::packages::check_packages_with_incremental(
        &packages,
        &dependencies,
        0,
        Some(1),
        options.output.as_deref(),
        protocols,
        full_selectors,
        Some(full_selectors),
        target,
        &preludes,
        &options.incremental,
        &config_files,
    )
}

#[allow(clippy::too_many_arguments)]
fn compile_sysroot_internal(
    options: &Options,
    identity: u64,
    root: &std::path::Path,
    extra_packages: &[(&str, u64, &std::path::Path)],
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    target: Option<nir::target::TargetData>,
    invocation: Option<&mut crate::packages::BuilderInvocation<'_>>,
    reachable_upstream_only: bool,
) -> Result<
    (
        Artifact,
        elaboration::program::Protocols,
        Option<elaboration::materialization::PreparedCatalog>,
    ),
    String,
> {
    use crate::packages::SourcePackage;
    let mut packages = vec![SourcePackage {
        resolution_id: 0,
        identity,
        name: "input".into(),
        entry: options.input.clone(),
    }];
    // Standalone-driver identities are local to this package set. Build tools
    // needing persistent identities use packages::compile_with_builtin instead.
    let mut next_identity = 1u64;
    let extra_ids: std::collections::BTreeSet<u64> =
        extra_packages.iter().map(|&(_, id, _)| id).collect();
    for name in ["builtin", "std", "meta", "build", "attrs", "verification"] {
        let directory = root.join(name);
        if !directory.exists() && directory.symlink_metadata().is_err() && name != "builtin" {
            continue;
        }
        let entry = directory.join("lib.fl");
        if !entry.is_file() {
            return Err(format!(
                "sysroot package '{name}' requires '{}'",
                entry.display()
            ));
        }
        while next_identity == identity || extra_ids.contains(&next_identity) {
            next_identity += 1;
        }
        packages.push(SourcePackage {
            resolution_id: packages.len() as u32,
            identity: next_identity,
            name: name.into(),
            entry,
        });
        next_identity += 1;
    }
    let sysroot_end = packages.len();
    for &(name, pkg_id, entry) in extra_packages {
        packages.push(SourcePackage {
            resolution_id: packages.len() as u32,
            identity: pkg_id,
            name: name.into(),
            entry: entry.to_path_buf(),
        });
    }
    let configured = options.build_modes.bind(
        packages.iter().map(|package| package.identity),
        identity,
        protocols,
    )?;
    let mut configured = options.build_targets.bind(
        packages.iter().map(|package| package.identity),
        identity,
        &configured,
    )?;
    let sysroot_ids: Vec<u64> = packages[1..sysroot_end]
        .iter()
        .map(|package| package.identity)
        .collect();
    let all_ids: Vec<u64> = packages.iter().map(|package| package.identity).collect();
    let fill_all = protocols.build_targets.is_empty();
    crate::build_context::TargetOptions::fill_default_host_targets(
        &mut configured,
        sysroot_ids,
        all_ids,
        identity,
        fill_all,
        target,
    );
    configured.builtin_implementation_packages.extend(
        packages[1..sysroot_end]
            .iter()
            .map(|package| package.identity),
    );
    let protocols = &configured;
    let mut dependencies = Vec::new();
    for requester in &packages {
        for provider in &packages[1..sysroot_end] {
            if sysroot_package_may_depend_on(&requester.name, &provider.name)
                && requester.resolution_id != provider.resolution_id
            {
                dependencies.push(resolve::DependencyEdge {
                    requester: requester.resolution_id,
                    alias: provider.name.clone(),
                    provider: provider.resolution_id,
                });
            }
        }
    }
    for provider in &packages[sysroot_end..] {
        dependencies.push(resolve::DependencyEdge {
            requester: 0,
            alias: provider.name.clone(),
            provider: provider.resolution_id,
        });
    }
    selectors.validate_stage(options.emit)?;
    let needs_sysroot_bindings = matches!(
        options.emit,
        Emit::Nir | Emit::Attributes | Emit::MergedAttributes
    );
    let config_path = root.join("language-items.conf");
    crate::packages::protect_source_output(&config_path, options.output.as_deref())?;
    let defaults = crate::protocols::type_constructors::SysrootBindings::load(root)?;
    let host_intrinsics = defaults.merged_host_intrinsics(selectors, protocols);
    let comptime_intrinsics = defaults.merged_comptime_intrinsics(selectors, protocols);
    let full_selectors = defaults.apply(
        crate::protocols::type_constructors::Selectors {
            host_intrinsics: &host_intrinsics,
            comptime_intrinsics: &comptime_intrinsics,
            ..selectors
        },
        protocols,
    );
    let stage_selectors = if needs_sysroot_bindings {
        full_selectors
    } else {
        selectors
    };
    let preludes: Vec<_> = packages[1..sysroot_end]
        .iter()
        .filter(|package| package.name != "std")
        .map(|package| package.resolution_id)
        .collect();
    let config_files = [config_path];
    crate::packages::compile_observed_with_preludes_and_macro_selectors_and_incremental_with_catalog(
        &packages,
        &dependencies,
        0,
        Some(1),
        options.emit,
        options.output.as_deref(),
        protocols,
        stage_selectors,
        Some(full_selectors),
        None,
        target,
        &preludes,
        invocation,
        &options.incremental,
        &config_files,
        reachable_upstream_only,
    )
}

/// Exclusions are canonical paths explicitly owned by other supplied packages.
/// A filename such as lib.fl alone never creates a package boundary.
pub(crate) fn discover_sources_excluding(
    root: &std::path::Path,
    exclusions: &[std::path::PathBuf],
) -> Result<(Vec<std::path::PathBuf>, Vec<std::path::PathBuf>), String> {
    fn visit(
        root: &std::path::Path,
        relative: &std::path::Path,
        exclusions: &[std::path::PathBuf],
        files: &mut Vec<std::path::PathBuf>,
        directories: &mut Vec<std::path::PathBuf>,
    ) -> Result<(), String> {
        let directory = root.join(relative);
        let mut entries = std::fs::read_dir(&directory)
            .map_err(|e| format!("cannot scan '{}': {e}", directory.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            let path = relative.join(entry.file_name());
            if !exclusions.is_empty() {
                let absolute = std::fs::canonicalize(entry.path()).map_err(|e| {
                    format!("cannot resolve source '{}': {e}", entry.path().display())
                })?;
                if exclusions.contains(&absolute) {
                    continue;
                }
            }
            if kind.is_symlink() {
                return Err(format!(
                    "source discovery does not yet support symlink entry '{}'",
                    root.join(&path).display()
                ));
            }
            if kind.is_dir() {
                directories.push(path.clone());
                visit(root, &path, exclusions, files, directories)?;
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "fl") {
                files.push(path);
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    let mut directories = Vec::new();
    visit(
        root,
        std::path::Path::new(""),
        exclusions,
        &mut files,
        &mut directories,
    )?;
    Ok((files, directories))
}

/// Enforce the layered sysroot dependency DAG instead of an all-to-all $K_6$
/// graph:
/// `{builtin, meta, attrs}` core SCC <- `build` <- `std` <- `verification`.
///
/// Non-sysroot (user/ecosystem) packages may depend on any sysroot package.
pub(crate) fn sysroot_package_may_depend_on(requester_name: &str, provider_name: &str) -> bool {
    if requester_name == provider_name {
        return false;
    }
    match requester_name {
        "builtin" | "meta" | "attrs" => matches!(provider_name, "builtin" | "meta" | "attrs"),
        "build" => matches!(provider_name, "builtin" | "meta" | "attrs"),
        "std" => matches!(provider_name, "builtin" | "meta" | "attrs" | "build"),
        "verification" => matches!(
            provider_name,
            "builtin" | "meta" | "attrs" | "build" | "std"
        ),
        _ => true,
    }
}

#[cfg(test)]
mod sysroot_dag_tests {
    use super::sysroot_package_may_depend_on;

    #[test]
    fn sysroot_dag_restricts_k6_to_layered_topology() {
        // Core SCC: {builtin, meta, attrs} may mutually depend, never on build/std/verification.
        for req in ["builtin", "meta", "attrs"] {
            for prov in ["builtin", "meta", "attrs"] {
                assert_eq!(sysroot_package_may_depend_on(req, prov), req != prov);
            }
            for disallowed in ["build", "std", "verification"] {
                assert!(!sysroot_package_may_depend_on(req, disallowed));
            }
        }
        // build -> core SCC only.
        for prov in ["builtin", "meta", "attrs"] {
            assert!(sysroot_package_may_depend_on("build", prov));
        }
        assert!(!sysroot_package_may_depend_on("build", "std"));
        assert!(!sysroot_package_may_depend_on("build", "verification"));

        // std -> core SCC + build, never verification.
        for prov in ["builtin", "meta", "attrs", "build"] {
            assert!(sysroot_package_may_depend_on("std", prov));
        }
        assert!(!sysroot_package_may_depend_on("std", "verification"));

        // verification -> all lower sysroot layers.
        for prov in ["builtin", "meta", "attrs", "build", "std"] {
            assert!(sysroot_package_may_depend_on("verification", prov));
        }
        assert!(!sysroot_package_may_depend_on("verification", "verification"));

        // User packages may access all six sysroot packages.
        for prov in ["builtin", "meta", "attrs", "build", "std", "verification"] {
            assert!(sysroot_package_may_depend_on("my_app", prov));
        }
    }
}

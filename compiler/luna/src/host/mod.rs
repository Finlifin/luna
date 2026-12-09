//! Native host delivery from the concrete IIR graph.
//! LLVM is a target representation, never a replacement for Flurry type identity.
mod discard;
pub mod fcu_codegen;
pub mod fcu_continuations;
pub mod intrinsic;
mod llvm;
pub mod llvm_capi_builder;
mod test_entry;

pub use discard::{
    llvm_ir_discarding_result, llvm_ir_discarding_result_with_options,
    llvm_ir_discarding_result_with_options_and_catalog,
};
pub(crate) use test_entry::{
    PreparedNativeTest, PreparedTestUnit, describe_error_branch, emit_batched_native_tests,
    emit_prepared_native_test, prepare_checked_test_in_context, prepare_unchecked_test_in_session,
    synthesize_error_test_adapter,
};

mod tools;

use nir::program::Package;
pub use tools::{
    HostEmitOptions, OptimizationLevel, TargetLayout, Toolchain, default_native_build_target,
};
pub(crate) use tools::{memory_bounded_workers, release_allocator_pages};

pub fn llvm_ir(package: &Package, entry: &str, fuel: u64) -> Result<String, String> {
    llvm_ir_with_options(package, entry, fuel, &HostEmitOptions::default())
}

pub fn llvm_ir_with_options(
    package: &Package,
    entry: &str,
    fuel: u64,
    emit_options: &HostEmitOptions,
) -> Result<String, String> {
    llvm_ir_selected(package, entry, fuel, None, emit_options)
}

/// Native emission after source protocol selection and full cleanup acquisition.
/// Cleanup admission accepts only boundaries with implemented native lowering.
pub fn llvm_ir_with_protocols(
    package: &Package,
    entry: &str,
    fuel: u64,
    copy: nir::DeclarationId,
    drop: nir::DeclarationId,
) -> Result<String, String> {
    llvm_ir_with_protocols_and_options(
        package,
        entry,
        fuel,
        copy,
        drop,
        &HostEmitOptions::default(),
    )
}

pub fn llvm_ir_with_protocols_and_options(
    package: &Package,
    entry: &str,
    fuel: u64,
    copy: nir::DeclarationId,
    drop: nir::DeclarationId,
    emit_options: &HostEmitOptions,
) -> Result<String, String> {
    llvm_ir_selected(package, entry, fuel, Some((copy, drop)), emit_options)
}

/// Expand eligible inline calls and handlers, then rebuild and validate all
/// resource schedules from the transformed source. Never reuse pre-pass cleanup.
pub fn llvm_ir_inlined_with_protocols(
    package: &Package,
    entry: &str,
    fuel: u64,
    copy: nir::DeclarationId,
    drop: nir::DeclarationId,
) -> Result<String, String> {
    llvm_ir_inlined_with_protocols_and_options(
        package,
        entry,
        fuel,
        copy,
        drop,
        &HostEmitOptions::default(),
    )
}

pub fn llvm_ir_inlined_with_protocols_and_options(
    package: &Package,
    entry: &str,
    fuel: u64,
    copy: nir::DeclarationId,
    drop: nir::DeclarationId,
    emit_options: &HostEmitOptions,
) -> Result<String, String> {
    let expanded = inline_package(package, fuel)?;
    let (package, declaration) =
        crate::invocation::prepare_runtime_entry(&expanded, entry, None, fuel)?;
    let prepared = prepare_declaration_with_protocols(
        &package,
        declaration,
        fuel,
        copy,
        drop,
        emit_options.source_locator.as_deref(),
    )?;
    llvm_ir_prepared_with_options(&prepared, fuel, emit_options)
}

pub(crate) fn inline_package(package: &Package, fuel: u64) -> Result<Package, String> {
    let mut steps = host_budget(fuel)?;
    let mut expanded = package.clone();
    elaboration::program::inlining::expand(&mut expanded, &mut steps)
        .map_err(|error| format!("cannot prepare optional host inlining: {error}"))?;
    Ok(expanded)
}

/// Host entry selection for an explicit semantic package identity.
pub fn llvm_ir_in_package(
    package: &Package,
    identity: u64,
    entry: &str,
    fuel: u64,
    protocols: Option<(nir::DeclarationId, nir::DeclarationId)>,
    inline: bool,
) -> Result<String, String> {
    llvm_ir_in_package_with_options(
        package,
        identity,
        entry,
        fuel,
        protocols,
        inline,
        &HostEmitOptions::default(),
    )
}

pub fn llvm_ir_in_package_with_options(
    package: &Package,
    identity: u64,
    entry: &str,
    fuel: u64,
    protocols: Option<(nir::DeclarationId, nir::DeclarationId)>,
    inline: bool,
    emit_options: &HostEmitOptions,
) -> Result<String, String> {
    llvm_ir_in_package_with_options_and_catalog(
        package,
        identity,
        entry,
        fuel,
        protocols,
        inline,
        emit_options,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn llvm_ir_in_package_with_options_and_catalog(
    package: &Package,
    identity: u64,
    entry: &str,
    fuel: u64,
    protocols: Option<(nir::DeclarationId, nir::DeclarationId)>,
    inline: bool,
    emit_options: &HostEmitOptions,
    prepared_catalog: Option<elaboration::materialization::PreparedCatalog>,
) -> Result<String, String> {
    if inline && protocols.is_none() {
        return Err("host inlining requires Copy and Drop bindings".into());
    }
    let expanded;
    let (package, prepared_catalog) = if inline {
        expanded = inline_package(package, fuel)?;
        (&expanded, None)
    } else {
        (package, prepared_catalog)
    };
    let (package, declaration) =
        crate::invocation::prepare_runtime_entry(package, entry, Some(identity), fuel)?;
    llvm_ir_declaration_with_entry_mode_and_catalog(
        package,
        declaration,
        fuel,
        protocols,
        llvm::EntryMode::Display,
        emit_options,
        prepared_catalog,
    )
}

/// Immutable checked handoff between source preparation and host lowering.
/// The constructor is private so an empty or edited schedule cannot bypass
/// resource admission. Inspection uses the existing S-expression display.
pub struct Prepared {
    attributes: nir::program::DefinitionAttributes,
    safety_contracts: nir::program::SafetyContracts,
    executable: crate::cleanup::Executable,
}

impl Prepared {
    pub fn graph(&self) -> &iir::Package {
        &self.executable.graph
    }

    pub fn schedule(&self) -> &iir::cleanup::Schedule {
        &self.executable.schedule
    }
}

impl std::fmt::Display for Prepared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.executable.fmt(f)
    }
}

/// Freeze a checked native input while retaining all cleanup contexts and sites.
/// This stage does not execute user code or require LLVM tools. Unsupported
/// native destructor lowering is diagnosed only by `llvm_ir_prepared`.
pub fn prepare_with_protocols(
    package: &Package,
    entry: &str,
    fuel: u64,
    copy: nir::DeclarationId,
    drop: nir::DeclarationId,
) -> Result<Prepared, String> {
    let (package, declaration) =
        crate::invocation::prepare_runtime_entry(package, entry, None, fuel)?;
    prepare_declaration_with_protocols(&package, declaration, fuel, copy, drop, None)
}

fn prepare_declaration_with_protocols(
    package: &Package,
    declaration: nir::DeclarationId,
    fuel: u64,
    copy: nir::DeclarationId,
    drop: nir::DeclarationId,
    source_locator: Option<&elaboration::program::CallSourceLocator>,
) -> Result<Prepared, String> {
    prepare_declaration_with_protocols_and_catalog(
        std::borrow::Cow::Borrowed(package),
        declaration,
        fuel,
        copy,
        drop,
        source_locator,
        None,
    )
}

pub(super) fn prepare_declaration_with_protocols_and_catalog(
    package: std::borrow::Cow<'_, Package>,
    declaration: nir::DeclarationId,
    fuel: u64,
    copy: nir::DeclarationId,
    drop: nir::DeclarationId,
    source_locator: Option<&elaboration::program::CallSourceLocator>,
    prepared_catalog: Option<elaboration::materialization::PreparedCatalog>,
) -> Result<Prepared, String> {
    let _timing = crate::timings::phase("host_prepare_cleanup");
    let mut steps = host_budget(fuel)?;
    let budget = elaboration::ptc::Budget {
        steps,
        ..Default::default()
    };
    let t_ctx = crate::timings::phase("host_prep_protocol_context");
    let arc_package = std::sync::Arc::new(package.into_owned());
    let snapshot = match prepared_catalog {
        Some(catalog) => elaboration::materialization::DeclarationSnapshot::from_prepared(
            std::sync::Arc::clone(&arc_package),
            catalog,
        ),
        None => elaboration::materialization::DeclarationSnapshot::new(std::sync::Arc::clone(
            &arc_package,
        )),
    };
    let context = crate::resources::ProtocolContext::selected_in_source(
        snapshot,
        crate::resources::Selection::Identity(copy),
        Some(crate::resources::Selection::Identity(drop)),
        budget,
    )?;
    std::mem::drop(t_ctx);
    let executable = crate::cleanup::prepare_checked_source(
        &context,
        iir::InstanceKey {
            declaration,
            arguments: vec![].into(),
        },
        &mut steps,
        budget,
    )
    .map_err(|e| {
        crate::diagnostic_render::emit_and_format_verification_error(
            Some("cannot prepare resource-checked native compilation"),
            &e,
            &arc_package.expansion_sources,
            source_locator,
            None,
            None,
        )
    })?;
    // `executable.graph` was already validated by `InstantiationSession::extend`
    // inside `prepare_checked_source_with_scratch`; `certify_iir_package` only
    // attaches behavior attributes that `Package::validate` does not inspect.
    let attributes = resolve_generated_definition_attributes(&arc_package, &executable.graph);
    Ok(Prepared {
        executable,
        attributes,
        safety_contracts: arc_package.safety_contracts.clone(),
    })
}

const GENERATED_FUNCTION_PACKAGE: u64 = u64::MAX - 1;

/// Propagate `DefinitionAttributes` from source template declarations (e.g.
/// generic functions and methods containing `inline if` / `inline when` /
/// `quote`) to their elaborated generated specializations
/// (`declaration.package == u64::MAX - 1`), which share the exact source span
/// of their originating template.
fn resolve_generated_definition_attributes(
    package: &Package,
    graph: &iir::Package,
) -> nir::program::DefinitionAttributes {
    let nir::program::DefinitionAttributes::Frozen(existing) = &package.definition_attributes
    else {
        return package.definition_attributes.clone();
    };
    if existing.is_empty() {
        return package.definition_attributes.clone();
    }
    let has_unresolved_generated = graph.functions.iter().any(|inst| {
        let decl = inst.function.declaration;
        decl.package == GENERATED_FUNCTION_PACKAGE && !existing.contains_key(&decl)
    });
    if !has_unresolved_generated {
        return package.definition_attributes.clone();
    }
    let mut by_source: std::collections::BTreeMap<
        nir::program::SourceRange,
        Option<nir::DeclarationId>,
    > = std::collections::BTreeMap::new();
    let mut record = |source: nir::program::SourceRange, decl: nir::DeclarationId| {
        if decl.package == GENERATED_FUNCTION_PACKAGE || !existing.contains_key(&decl) {
            return;
        }
        by_source
            .entry(source)
            .and_modify(|slot| {
                if *slot != Some(decl) {
                    *slot = None;
                }
            })
            .or_insert(Some(decl));
    };
    for id in &package.runtime_function_identities {
        record(id.source, id.declaration);
    }
    for link in &package.open_function_identities {
        record(link.source, link.declaration);
    }
    for link in &package.method_links {
        record(link.source, link.declaration);
    }
    for f in &package.functions {
        record(f.source, f.declaration);
    }
    if by_source.is_empty() {
        return package.definition_attributes.clone();
    }
    let mut merged: Option<
        std::collections::BTreeMap<nir::DeclarationId, std::sync::Arc<nir::Term>>,
    > = None;
    for inst in &graph.functions {
        let decl = inst.function.declaration;
        if decl.package != GENERATED_FUNCTION_PACKAGE || existing.contains_key(&decl) {
            continue;
        }
        if let Some(Some(origin_decl)) = by_source.get(&inst.function.source)
            && let Some(attr) = existing.get(origin_decl)
        {
            merged
                .get_or_insert_with(|| (**existing).clone())
                .insert(decl, std::sync::Arc::clone(attr));
        }
    }
    match merged {
        Some(map) => nir::program::DefinitionAttributes::Frozen(map.into()),
        None => package.definition_attributes.clone(),
    }
}

/// Lower exactly the graph/schedule pair produced by checked preparation.
/// Preserve the schedule until admission; never discard Invoke responsibilities.
pub fn llvm_ir_prepared(prepared: &Prepared, fuel: u64) -> Result<String, String> {
    llvm_ir_prepared_with_options(prepared, fuel, &HostEmitOptions::default())
}

pub fn llvm_ir_prepared_with_options(
    prepared: &Prepared,
    fuel: u64,
    emit_options: &HostEmitOptions,
) -> Result<String, String> {
    llvm_ir_prepared_with_entry_mode(prepared, fuel, llvm::EntryMode::Display, emit_options)
}

fn llvm_ir_prepared_with_entry_mode(
    prepared: &Prepared,
    fuel: u64,
    mode: llvm::EntryMode,
    emit_options: &HostEmitOptions,
) -> Result<String, String> {
    let executable = &prepared.executable;
    let mut steps = host_budget(fuel)?;
    let t_val = crate::timings::phase("llvm_prep_validate");
    // `Prepared` is private-constructed and immutable; `executable.graph.validate`
    // already ran when constructing `Prepared`.
    llvm::validate_cleanup(&executable.graph, &executable.schedule, &mut steps)?;
    std::mem::drop(t_val);
    llvm::emit_with_entry_mode_and_contracts(
        &executable.graph,
        steps,
        true,
        Some(&executable.schedule),
        Some(&executable.entry),
        &executable.dyn_cleanups,
        mode,
        &prepared.attributes,
        Some(&prepared.safety_contracts),
        emit_options,
    )
}

fn host_budget(fuel: u64) -> Result<usize, String> {
    let steps = usize::try_from(fuel).map_err(|_| "host pipeline budget is too large")?;
    if steps == 0 {
        return Err("host pipeline budget must be positive".into());
    }
    Ok(steps)
}

fn llvm_ir_selected(
    package: &Package,
    entry: &str,
    fuel: u64,
    protocols: Option<(nir::DeclarationId, nir::DeclarationId)>,
    emit_options: &HostEmitOptions,
) -> Result<String, String> {
    if let Some((copy, drop)) = protocols {
        let (package, declaration) =
            crate::invocation::prepare_runtime_entry(package, entry, None, fuel)?;
        let executable = prepare_declaration_with_protocols(
            &package,
            declaration,
            fuel,
            copy,
            drop,
            emit_options.source_locator.as_deref(),
        )?;
        return llvm_ir_prepared_with_options(&executable, fuel, emit_options);
    }
    let (package, declaration) =
        crate::invocation::prepare_runtime_entry(package, entry, None, fuel)?;
    llvm_ir_declaration_with_options(&package, declaration, fuel, None, emit_options)
}

/// Internal identity entry used by source tests; test labels are not names.
pub(crate) fn llvm_ir_declaration(
    package: &Package,
    declaration: nir::DeclarationId,
    fuel: u64,
    protocols: Option<(nir::DeclarationId, nir::DeclarationId)>,
) -> Result<String, String> {
    llvm_ir_declaration_with_options(
        package,
        declaration,
        fuel,
        protocols,
        &HostEmitOptions::default(),
    )
}

pub(crate) fn llvm_ir_declaration_with_options(
    package: &Package,
    declaration: nir::DeclarationId,
    fuel: u64,
    protocols: Option<(nir::DeclarationId, nir::DeclarationId)>,
    emit_options: &HostEmitOptions,
) -> Result<String, String> {
    llvm_ir_declaration_with_entry_mode(
        package,
        declaration,
        fuel,
        protocols,
        llvm::EntryMode::Display,
        emit_options,
    )
}

fn llvm_ir_declaration_with_entry_mode(
    package: &Package,
    declaration: nir::DeclarationId,
    fuel: u64,
    protocols: Option<(nir::DeclarationId, nir::DeclarationId)>,
    mode: llvm::EntryMode,
    emit_options: &HostEmitOptions,
) -> Result<String, String> {
    llvm_ir_declaration_with_entry_mode_and_catalog(
        std::borrow::Cow::Borrowed(package),
        declaration,
        fuel,
        protocols,
        mode,
        emit_options,
        None,
    )
}

fn llvm_ir_declaration_with_entry_mode_and_catalog(
    package: std::borrow::Cow<'_, Package>,
    declaration: nir::DeclarationId,
    fuel: u64,
    protocols: Option<(nir::DeclarationId, nir::DeclarationId)>,
    mode: llvm::EntryMode,
    emit_options: &HostEmitOptions,
    prepared_catalog: Option<elaboration::materialization::PreparedCatalog>,
) -> Result<String, String> {
    if let Some((copy, drop)) = protocols {
        let prepared = prepare_declaration_with_protocols_and_catalog(
            package,
            declaration,
            fuel,
            copy,
            drop,
            emit_options.source_locator.as_deref(),
            prepared_catalog,
        )?;
        return llvm_ir_prepared_with_entry_mode(&prepared, fuel, mode, emit_options);
    }
    let steps = host_budget(fuel)?;
    let budget = elaboration::ptc::Budget {
        steps,
        ..Default::default()
    };
    let roots = [iir::InstanceKey {
        declaration,
        arguments: vec![].into(),
    }];
    let mut graph = if let Some(catalog) = prepared_catalog {
        let borrowed =
            elaboration::materialization::BorrowedCatalog::from_prepared(&package, catalog);
        elaboration::materialization::instantiate_in_source(
            elaboration::materialization::DeclarationSource::Prepared(&borrowed),
            &roots,
            Default::default(),
            budget,
        )?
    } else {
        elaboration::materialization::instantiate(&package, &roots, Default::default(), budget)?
    };
    let mut validation_steps = steps;
    graph.validate(&mut validation_steps)?;
    let mut cert_fuel = steps.max(250_000).min(2_000_000);
    elaboration::verification::behavior::certify_iir_package(&mut graph, None, &mut cert_fuel);
    let attributes = resolve_generated_definition_attributes(&package, &graph);
    llvm::emit_with_entry_mode_and_contracts(
        &graph,
        steps,
        false,
        None,
        None,
        &[],
        mode,
        &attributes,
        Some(&package.safety_contracts),
        emit_options,
    )
}

/// Generate and verify LLVM, emit a native object, then link a complete executable.
/// The caller publishes the returned bytes atomically after source-output checks.
pub fn executable(ir: &str, toolchain: &Toolchain) -> Result<Vec<u8>, String> {
    toolchain.compile(ir)
}

/// Generate a verified, optimized native relocatable object without linking.
/// This uses the same host target checks as executable generation. The caller
/// owns publication and linking (including any required host runtime libraries).
/// Entry adapters and private function ABIs remain those of the supplied IR;
/// emitting an object does not turn internal Flurry functions into FFI exports.
pub fn object(ir: &str, toolchain: &Toolchain) -> Result<Vec<u8>, String> {
    toolchain.object(ir)
}

#[cfg(test)]
mod method_contract_tests;

/// Binary host delivery stages. Bitcode and objects do not invoke a linker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOutput {
    Executable,
    Object,
    Bitcode,
}

pub fn bitcode(ir: &str, toolchain: &Toolchain) -> Result<Vec<u8>, String> {
    toolchain.bitcode(ir)
}

pub fn binary(ir: &str, toolchain: &Toolchain, output: BinaryOutput) -> Result<Vec<u8>, String> {
    match output {
        BinaryOutput::Executable => executable(ir, toolchain),
        BinaryOutput::Object => object(ir, toolchain),
        BinaryOutput::Bitcode => bitcode(ir, toolchain),
    }
}

#[cfg(test)]
mod hotloop_host_tests {
    use super::*;

    #[test]
    fn unannotated_i64_load_gets_target_datalayout_align8() {
        let ir =
            "define i64 @read_qword(ptr %p) {\nentry:\n  %v = load i64, ptr %p\n  ret i64 %v\n}\n";
        let toolchain = Toolchain {
            optimization: OptimizationLevel::O0,
            ..Default::default()
        };
        let optimized = toolchain.optimized_ir(ir).unwrap();
        assert!(
            optimized.contains("load i64, ptr %p, align 8"),
            "expected 64-bit target datalayout align 8 on unannotated load i64, got:\n{optimized}"
        );
    }

    #[test]
    fn resolves_definition_attributes_for_generated_template_specializations() {
        let mut package = Package::default();
        let origin_decl = nir::DeclarationId {
            package: 2,
            local: 42,
        };
        let gen_decl = nir::DeclarationId {
            package: GENERATED_FUNCTION_PACKAGE,
            local: 7,
        };
        let span = nir::program::SourceRange {
            start: 100,
            end: 200,
        };
        package
            .runtime_function_identities
            .push(nir::program::RuntimeFunctionIdentity {
                source: span,
                declaration: origin_decl,
                type_parameters: vec![],
                signature: nir::Term::Function {
                    parameters: vec![],
                    result: Box::new(nir::Term::Primitive(nir::Primitive::Void)),
                },
                requirements: vec![],
                capabilities: vec![],
            });
        let attr_val = std::sync::Arc::new(nir::Term::Bool(true));
        let mut attrs_map = std::collections::BTreeMap::new();
        attrs_map.insert(origin_decl, std::sync::Arc::clone(&attr_val));
        package.definition_attributes =
            nir::program::DefinitionAttributes::Frozen(attrs_map.into());

        let mut graph = iir::Package::default();
        graph.functions.push(iir::FunctionInstance::new(
            iir::InstanceKey {
                declaration: gen_decl,
                arguments: vec![].into(),
            },
            nir::program::Function {
                interface: nir::program::FunctionDeclaration {
                    source: span,
                    phase: nir::program::FunctionPhase::Runtime,
                    inline: false,
                    pure: false,
                    is_unsafe: false,
                    preconditions: vec![],
                    postconditions: vec![],
                    outcomes: None,
                    result_reachability: vec![],
                    result_binding: None,
                    result_type_binder: None,
                    result_guarantees: vec![],
                    entry_snapshots: vec![],
                    capabilities: vec![],
                    requirements: vec![],
                    type_parameters: vec![],
                    declaration: gen_decl,
                    name: "gen_helper".into(),
                    signature: nir::Term::Function {
                        parameters: vec![],
                        result: Box::new(nir::Term::Primitive(nir::Primitive::Void)),
                    },
                    parameters: vec![],
                    env_parameters: vec![],
                    defaults: vec![],
                },
                body: nir::program::Expr {
                    source: span,
                    ty: nir::Term::Primitive(nir::Primitive::Void),
                    kind: nir::program::ExprKind::Unit,
                },
                runtime_deliveries: std::collections::BTreeMap::new(),
            },
        ));

        let resolved = resolve_generated_definition_attributes(&package, &graph);
        assert_eq!(resolved.lookup(gen_decl).unwrap(), Some(attr_val.as_ref()));
    }
}

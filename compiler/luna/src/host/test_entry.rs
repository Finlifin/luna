//! Source test adapters for void and `!E void` test functions.
use super::*;
use nir::program::{
    Expr, ExprKind as K, Function, FunctionPhase, Literal, MatchArm, Pattern, SourceRange,
};
use nir::{DeclarationId, Primitive, Term};

/// Describe one error branch type as canonical S-expression text for failure reports.
pub(crate) fn describe_error_type(package: &Package, ty: &Term) -> String {
    let name = match ty {
        Term::Nominal { declaration, .. } => package
            .enums
            .iter()
            .find(|def| def.declaration == *declaration)
            .map(|def| def.name.as_str())
            .or_else(|| {
                package
                    .structs
                    .iter()
                    .find(|def| def.declaration == *declaration)
                    .map(|def| def.name.as_str())
            })
            .or_else(|| {
                package
                    .newtypes
                    .iter()
                    .find(|def| def.declaration == *declaration)
                    .map(|def| def.name.as_str())
            }),
        _ => None,
    };
    match name {
        Some(name) => format!(
            "(error-type {}) (type {ty})",
            Literal::String(name.to_owned())
        ),
        None => format!("(type {ty})"),
    }
}

/// Describe the error branch at `index` within an `ErrorResult` type.
pub(crate) fn describe_error_branch(package: &Package, ty: &Term, index: usize) -> String {
    if let Term::ErrorResult { errors, .. } = ty
        && let Some(err_ty) = errors.get(index)
    {
        return describe_error_type(package, err_ty);
    }
    format!("(type {ty})")
}

/// Synthesize a `() -> u32` runtime wrapper that evaluates a `!E void` test
/// function, drops any non-`Copy` error payload cleanly, and returns `0` on
/// success or the 1-based error branch tag on failure.
pub(crate) fn synthesize_error_test_adapter(
    package: &mut Package,
    target: DeclarationId,
) -> Result<(DeclarationId, Vec<String>), String> {
    let original = package
        .functions
        .iter()
        .find(|f| f.declaration == target)
        .ok_or("test declaration is missing")?
        .clone();
    let Term::Function { parameters, result } = original.signature.callable_signature() else {
        return Err("test is not callable".into());
    };
    if original.phase != FunctionPhase::Runtime
        || !original.type_parameters.is_empty()
        || !original.parameters.is_empty()
        || !original.env_parameters.is_empty()
        || !parameters.is_empty()
    {
        return Err("test must be a non-generic zero-argument runtime function".into());
    }
    let Term::ErrorResult { errors, result: ok } = result.as_ref() else {
        return Err("test must return void or !E void".into());
    };
    if **ok != Term::Primitive(Primitive::Void) {
        return Err("test must return void or !E void".into());
    }

    let error_descriptions = errors
        .iter()
        .map(|err_ty| describe_error_type(package, err_ty))
        .collect::<Vec<_>>();

    let mut declaration = DeclarationId {
        package: u64::MAX,
        local: u32::MAX,
    };
    while package
        .functions
        .iter()
        .any(|f| f.declaration == declaration)
        || package.tests.contains(&declaration)
    {
        declaration.local = declaration
            .local
            .checked_sub(1)
            .ok_or("host test adapter identity space exhausted")?;
    }

    let mut cursor = 0u32;
    let mut next_source = || {
        let start = cursor;
        cursor += 1;
        SourceRange { start, end: cursor }
    };

    let u32_ty = Term::Primitive(Primitive::U32);
    let callee_expr = Expr {
        source: next_source(),
        ty: original.signature.clone(),
        kind: K::Function(target),
    };
    let call_expr = Expr {
        source: next_source(),
        ty: (**result).clone(),
        kind: K::Call {
            callee: Box::new(callee_expr),
            arguments: vec![],
            env_arguments: vec![],
            parameter_bindings: vec![],
        },
    };

    let mut arms = Vec::with_capacity(errors.len() + 1);
    arms.push(MatchArm {
        pattern: Pattern::ErrorResult {
            label: None,
            inner: Box::new(Pattern::Wild),
        },
        guard: None,
        body: Expr {
            source: next_source(),
            ty: u32_ty.clone(),
            kind: K::Literal(Literal::UnsignedInteger(0)),
        },
    });
    for (index, err_ty) in errors.iter().enumerate() {
        let tag = u32::try_from(index + 1).map_err(|_| "test error branch limit exceeded")?;
        arms.push(MatchArm {
            pattern: Pattern::ErrorResult {
                label: Some(err_ty.clone()),
                inner: Box::new(Pattern::Wild),
            },
            guard: None,
            body: Expr {
                source: next_source(),
                ty: u32_ty.clone(),
                kind: K::Literal(Literal::UnsignedInteger(u128::from(tag))),
            },
        });
    }

    let match_expr = Expr {
        source: next_source(),
        ty: u32_ty.clone(),
        kind: K::Match {
            value: Box::new(call_expr),
            arms,
        },
    };
    let body_source = next_source();
    let wrapper_source = next_source();
    let wrapper = Function {
        interface: nir::program::FunctionDeclaration {
            source: wrapper_source,
            declaration,
            name: format!("<host-test-adapter:{}>", original.name),
            phase: FunctionPhase::Runtime,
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
            type_parameters: vec![],
            requirements: vec![],
            capabilities: vec![],
            parameters: vec![],
            env_parameters: vec![],
            defaults: vec![],
            signature: Term::Function {
                parameters: vec![],
                result: Box::new(u32_ty.clone()),
            },
        },
        runtime_deliveries: Default::default(),
        body: Expr {
            source: body_source,
            ty: u32_ty,
            kind: K::Block {
                statements: vec![],
                result: Some(Box::new(match_expr)),
            },
        },
    };
    package.functions.push(wrapper);
    Ok((declaration, error_descriptions))
}

/// Emit standalone LLVM IR for a `void` or `!E void` source test declaration.
#[allow(dead_code)]
pub(crate) fn llvm_ir_test_declaration_with_options(
    package: &Package,
    declaration: DeclarationId,
    fuel: u64,
    protocols: Option<(DeclarationId, DeclarationId)>,
    emit_options: &HostEmitOptions,
) -> Result<String, String> {
    let function = package
        .functions
        .iter()
        .find(|f| f.declaration == declaration)
        .ok_or("test declaration has no executable body")?;
    let Term::Function { parameters, result } = function.signature.callable_signature() else {
        return Err("test must return void or !E void".into());
    };
    if !parameters.is_empty() {
        return Err("test must be a non-generic zero-argument runtime function".into());
    }
    match result.as_ref() {
        Term::Primitive(Primitive::Void) => llvm_ir_declaration_with_entry_mode(
            package,
            declaration,
            fuel,
            protocols,
            llvm::EntryMode::TestVoid,
            emit_options,
        ),
        Term::ErrorResult { result: ok, .. } if **ok == Term::Primitive(Primitive::Void) => {
            let mut owned = package.clone();
            let (adapter, error_descriptions) =
                synthesize_error_test_adapter(&mut owned, declaration)?;
            llvm_ir_declaration_with_entry_mode(
                &owned,
                adapter,
                fuel,
                protocols,
                llvm::EntryMode::TestErrorTag { error_descriptions },
                emit_options,
            )
        }
        _ => Err("test must return void or !E void".into()),
    }
}

pub(crate) enum PreparedTestUnit {
    Checked(crate::cleanup::Executable),
    Unchecked(iir::Package),
}

pub(crate) struct PreparedNativeTest {
    pub(crate) index: usize,
    pub(crate) unit: PreparedTestUnit,
    pub(crate) error_descriptions: Option<Vec<String>>,
}

pub(crate) struct BatchedTestModule {
    pub(crate) ir: Option<String>,
    pub(crate) included: Vec<(usize, usize)>,
    pub(crate) errors: Vec<(usize, String)>,
    pub(crate) standalone: Vec<usize>,
}

/// Prepare and validate one checked native test unit against a shared
/// [`ProtocolContext`] and reusable [`InstantiationSession`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_checked_test_in_context<'a>(
    context: &'a crate::resources::ProtocolContext,
    declaration: DeclarationId,
    fuel: u64,
    source_locator: Option<&elaboration::program::CallSourceLocator>,
    scratch_package: &mut Option<Package>,
    instantiation: &mut elaboration::materialization::InstantiationSession<'a>,
) -> Result<crate::cleanup::Executable, String> {
    let mut steps = host_budget(fuel)?;
    let budget = elaboration::ptc::Budget {
        steps,
        ..Default::default()
    };
    let executable = crate::cleanup::prepare_checked_source_with_scratch(
        context,
        iir::InstanceKey {
            declaration,
            arguments: vec![].into(),
        },
        &mut steps,
        budget,
        scratch_package,
        instantiation,
    )
    .map_err(|e| {
        crate::diagnostic_render::emit_and_format_verification_error(
            Some("cannot prepare resource-checked native compilation"),
            &e,
            &context.package().expansion_sources,
            source_locator,
            None,
            None,
        )
    })?;
    executable.graph.validate(&mut steps)?;
    let mut validate_steps = host_budget(fuel)?;
    llvm::validate_cleanup(&executable.graph, &executable.schedule, &mut validate_steps)?;
    Ok(executable)
}

/// Prepare and validate one unchecked native test unit against a reusable
/// [`InstantiationSession`].
pub(crate) fn prepare_unchecked_test_in_session<'a>(
    declaration: DeclarationId,
    fuel: u64,
    instantiation: &mut elaboration::materialization::InstantiationSession<'a>,
) -> Result<iir::Package, String> {
    let steps = host_budget(fuel)?;
    let mut budget = elaboration::ptc::Budget {
        steps,
        ..Default::default()
    };
    let mut graph = elaboration::materialization::instantiate_with_types_in_session(
        instantiation,
        &[iir::InstanceKey {
            declaration,
            arguments: vec![].into(),
        }],
        &[],
        Default::default(),
        &mut budget,
    )?;
    let mut validation_steps = steps;
    graph.validate(&mut validation_steps)?;
    let mut cert_fuel = steps.max(250_000).min(2_000_000);
    elaboration::verification::behavior::certify_iir_package(&mut graph, None, &mut cert_fuel);
    Ok(graph)
}

/// Emit standalone LLVM IR for one already-prepared native test unit.
pub(crate) fn emit_prepared_native_test(
    test: &PreparedNativeTest,
    attributes: &nir::program::DefinitionAttributes,
    safety_contracts: Option<&nir::program::SafetyContracts>,
    fuel: u64,
    emit_options: &HostEmitOptions,
) -> Result<String, String> {
    let steps = host_budget(fuel)?;
    let mode = match &test.error_descriptions {
        Some(descriptions) => llvm::EntryMode::TestErrorTag {
            error_descriptions: descriptions.clone(),
        },
        None => llvm::EntryMode::TestVoid,
    };
    match &test.unit {
        PreparedTestUnit::Checked(executable) => llvm::emit_with_entry_mode_and_contracts(
            &executable.graph,
            steps,
            true,
            Some(&executable.schedule),
            Some(&executable.entry),
            &executable.dyn_cleanups,
            mode,
            attributes,
            safety_contracts,
            emit_options,
        ),
        PreparedTestUnit::Unchecked(graph) => llvm::emit_with_entry_mode_and_contracts(
            graph,
            steps,
            false,
            None,
            None,
            &[],
            mode,
            attributes,
            safety_contracts,
            emit_options,
        ),
    }
}

/// Emit one combined multi-test LLVM module for multiple prepared native tests.
pub(crate) fn emit_batched_native_tests(
    tests: &[PreparedNativeTest],
    checked: bool,
    attributes: &nir::program::DefinitionAttributes,
    safety_contracts: Option<&nir::program::SafetyContracts>,
    fuel: u64,
    emit_options: &HostEmitOptions,
) -> Result<BatchedTestModule, String> {
    let inputs: Vec<llvm::BatchedTestInput<'_>> = tests
        .iter()
        .map(|test| match &test.unit {
            PreparedTestUnit::Checked(executable) => llvm::BatchedTestInput {
                index: test.index,
                graph: &executable.graph,
                schedule: Some(&executable.schedule),
                entry: Some(&executable.entry),
                dyn_cleanups: &executable.dyn_cleanups,
                error_descriptions: test.error_descriptions.as_deref(),
            },
            PreparedTestUnit::Unchecked(graph) => llvm::BatchedTestInput {
                index: test.index,
                graph,
                schedule: None,
                entry: None,
                dyn_cleanups: &[],
                error_descriptions: test.error_descriptions.as_deref(),
            },
        })
        .collect();
    let emitted = llvm::emit_batched_tests(
        &inputs,
        fuel,
        checked,
        attributes,
        safety_contracts,
        emit_options,
    )?;
    Ok(BatchedTestModule {
        ir: emitted.ir,
        included: emitted.included,
        errors: emitted.errors,
        standalone: emitted.standalone,
    })
}

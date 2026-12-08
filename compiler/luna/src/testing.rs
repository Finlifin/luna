//! Ordinary source tests support bounded reference execution and native LLVM
//! execution. Test labels never become callable source names.
use nir::{DeclarationId, program::Package};
use std::fmt;

#[derive(Debug)]
pub struct TestResult {
    pub declaration: DeclarationId,
    pub name: String,
    pub failure: Option<String>,
}

#[derive(Debug, Default)]
pub struct TestReport {
    pub results: Vec<TestResult>,
    pub filtered_out: usize,
}

impl TestReport {
    pub fn failures(&self) -> usize {
        self.results
            .iter()
            .filter(|result| result.failure.is_some())
            .count()
    }

    pub fn is_success(&self) -> bool {
        self.failures() == 0
    }
}

impl fmt::Display for TestReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use nir::program::Literal;
        f.write_str("(test-results")?;
        for result in &self.results {
            write!(
                f,
                " ({} (declaration {}) (name {})",
                if result.failure.is_some() {
                    "failed"
                } else {
                    "passed"
                },
                result.declaration,
                Literal::String(result.name.clone())
            )?;
            if let Some(error) = &result.failure {
                write!(f, " (error {})", Literal::String(error.clone()))?;
            }
            f.write_str(")")?;
        }
        write!(
            f,
            " (count {}) (failures {}) (filtered-out {}))",
            self.results.len(),
            self.failures(),
            self.filtered_out
        )
    }
}

/// Compatibility adapter for CLI actions: failure reports go to the error
/// channel and cannot replace an existing successful output artifact.
pub fn run(
    package: &Package,
    identity: u64,
    fuel: u64,
    inline: bool,
    protocols: Option<&elaboration::program::Protocols>,
) -> Result<String, String> {
    run_filtered(package, identity, fuel, inline, protocols, None)
}

pub fn run_filtered(
    package: &Package,
    identity: u64,
    fuel: u64,
    inline: bool,
    protocols: Option<&elaboration::program::Protocols>,
    filter: Option<&str>,
) -> Result<String, String> {
    run_filtered_with_jobs(package, identity, fuel, inline, protocols, filter, 1)
}

pub fn run_filtered_with_jobs(
    package: &Package,
    identity: u64,
    fuel: u64,
    inline: bool,
    protocols: Option<&elaboration::program::Protocols>,
    filter: Option<&str>,
    jobs: usize,
) -> Result<String, String> {
    let report =
        run_report_filtered_with_jobs(package, identity, fuel, inline, protocols, filter, jobs)?;
    if report.is_success() {
        Ok(report.to_string())
    } else {
        Err(format!("source tests failed: {report}"))
    }
}

/// Each test receives a fresh interpreter and per-stage budget. A failed test
/// does not prevent independent tests from producing their own evidence.
pub fn run_report(
    package: &Package,
    identity: u64,
    fuel: u64,
    inline: bool,
    protocols: Option<&elaboration::program::Protocols>,
) -> Result<TestReport, String> {
    run_report_filtered(package, identity, fuel, inline, protocols, None)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TestReturnKind {
    Void,
    ErrorResultVoid,
}

fn classify_test_return(function: &nir::program::Function) -> Option<TestReturnKind> {
    let nir::Term::Function { parameters, result } = function.signature.callable_signature() else {
        return None;
    };
    if !parameters.is_empty() {
        return None;
    }
    match result.as_ref() {
        nir::Term::Primitive(nir::Primitive::Void) => Some(TestReturnKind::Void),
        nir::Term::ErrorResult { result: ok, .. }
            if **ok == nir::Term::Primitive(nir::Primitive::Void) =>
        {
            Some(TestReturnKind::ErrorResultVoid)
        }
        _ => None,
    }
}

pub fn run_report_filtered(
    package: &Package,
    identity: u64,
    fuel: u64,
    inline: bool,
    protocols: Option<&elaboration::program::Protocols>,
    filter: Option<&str>,
) -> Result<TestReport, String> {
    run_report_filtered_with_jobs(package, identity, fuel, inline, protocols, filter, 1)
}

pub fn run_report_filtered_with_jobs(
    package: &Package,
    identity: u64,
    fuel: u64,
    inline: bool,
    protocols: Option<&elaboration::program::Protocols>,
    filter: Option<&str>,
    jobs: usize,
) -> Result<TestReport, String> {
    if fuel == 0 {
        return Err("test fuel must be positive".into());
    }
    if inline && protocols.is_none() {
        return Err("inline tests require Copy and Drop bindings".into());
    }
    let selected = protocols
        .map(|protocols| {
            Ok::<_, String>((
                protocols.copy.ok_or("missing test Copy binding")?,
                protocols.drop.ok_or("missing test Drop binding")?,
            ))
        })
        .transpose()?;
    let functions = test_functions(package, identity)?;
    let mut report = TestReport::default();
    let mut selected_functions = Vec::new();
    for function in functions {
        let label = test_label(function);
        if filter.is_some_and(|text| !label.contains(text)) {
            report.filtered_out += 1;
            continue;
        }
        selected_functions.push((function, label));
    }
    let (adapted_package, error_adapters) = if selected.is_some()
        && selected_functions.iter().any(|(function, _)| {
            classify_test_return(function) == Some(TestReturnKind::ErrorResultVoid)
        }) {
        let mut adapted = package.clone();
        let mut adapters = std::collections::BTreeMap::new();
        for (function, _) in &selected_functions {
            if classify_test_return(function) == Some(TestReturnKind::ErrorResultVoid) {
                let entry =
                    crate::host::synthesize_error_test_adapter(&mut adapted, function.declaration)?;
                adapters.insert(function.declaration, entry);
            }
        }
        (std::borrow::Cow::Owned(adapted), adapters)
    } else {
        (
            std::borrow::Cow::Borrowed(package),
            std::collections::BTreeMap::new(),
        )
    };
    let run_one_checked = |session: &Result<crate::execution::CheckedSession, String>,
                           function: &nir::program::Function,
                           kind: TestReturnKind|
     -> Option<String> {
        match (session, kind) {
            (Ok(session), TestReturnKind::Void) => {
                match session.invoke(function.declaration, &function.name) {
                    Ok(comptime_interpretor::Value::Unit) => None,
                    Ok(_) => Some("test must return void or !E void".into()),
                    Err(error) => Some(error),
                }
            }
            (Ok(session), TestReturnKind::ErrorResultVoid) => {
                let (adapter, error_descriptions) = &error_adapters[&function.declaration];
                match session.invoke(*adapter, &function.name) {
                    Ok(comptime_interpretor::Value::UnsignedInteger(0)) => None,
                    Ok(comptime_interpretor::Value::UnsignedInteger(tag)) => {
                        let branch = usize::try_from(tag)
                            .ok()
                            .and_then(|value| value.checked_sub(1))
                            .and_then(|index| {
                                error_descriptions
                                    .get(index)
                                    .map(|desc| (index, desc.as_str()))
                            });
                        match branch {
                            Some((index, desc)) => Some(format!(
                                "test returned error (branch (error {index})) {desc}"
                            )),
                            None => Some(format!("unexpected error test tag: {tag}")),
                        }
                    }
                    Ok(other) => Some(format!("unexpected error test adapter result: {other}")),
                    Err(error) => Some(error),
                }
            }
            (Err(error), _) => Some(error.clone()),
        }
    };
    let run_one_reference = |session: &Result<crate::execution::ReferenceSession, String>,
                             function: &nir::program::Function,
                             kind: TestReturnKind|
     -> Option<String> {
        let result = match session {
            Ok(session) => session.invoke(function.declaration, &function.name),
            Err(error) => Err(error.clone()),
        };
        match (result, kind) {
            (Ok(comptime_interpretor::Value::Unit), TestReturnKind::Void) => None,
            (
                Ok(comptime_interpretor::Value::ErrorResult {
                    error: None, value, ..
                }),
                TestReturnKind::ErrorResultVoid,
            ) if *value == comptime_interpretor::Value::Unit => None,
            (
                Ok(comptime_interpretor::Value::ErrorResult {
                    ty,
                    error: Some(index),
                    value,
                }),
                TestReturnKind::ErrorResultVoid,
            ) => {
                let desc = crate::host::describe_error_branch(package, &ty, index);
                Some(format!(
                    "test returned error (branch (error {index})) {desc} (value {value})"
                ))
            }
            (Ok(_), _) => Some("test must return void or !E void".into()),
            (Err(error), _) => Some(error),
        }
    };

    let worker_count = jobs.max(1).min(selected_functions.len().max(1));
    if worker_count <= 1 || selected_functions.len() <= 1 {
        let mut pending_adapted = Some(adapted_package);
        let mut checked = None;
        let mut reference = None;
        for (function, label) in selected_functions {
            let Some(kind) = classify_test_return(function) else {
                report.results.push(TestResult {
                    declaration: function.declaration,
                    name: label.to_owned(),
                    failure: Some("test must return void or !E void".into()),
                });
                continue;
            };
            let failure = if let Some((copy, drop)) = selected {
                let locator = protocols.and_then(|p| p.source_locator.clone());
                let session = checked.get_or_insert_with(|| {
                    let input = pending_adapted
                        .take()
                        .expect("adapted test package available for checked session");
                    crate::execution::CheckedSession::new(
                        input,
                        crate::resources::Selection::Identity(copy),
                        crate::resources::Selection::Identity(drop),
                        fuel,
                        inline,
                    )
                    .map(|session| session.with_source_locator(locator))
                });
                run_one_checked(session, function, kind)
            } else {
                let session = reference.get_or_insert_with(|| {
                    crate::execution::ReferenceSession::new(
                        std::borrow::Cow::Borrowed(package),
                        fuel,
                    )
                });
                run_one_reference(session, function, kind)
            };
            report.results.push(TestResult {
                declaration: function.declaration,
                name: label.to_owned(),
                failure,
            });
        }
        return Ok(report);
    }

    let next_index = std::sync::atomic::AtomicUsize::new(0);
    let adapted_ref = adapted_package.as_ref();
    let selected_ref = &selected_functions;
    let run_one_checked_ref = &run_one_checked;
    let run_one_reference_ref = &run_one_reference;
    let mut worker_results: Vec<Vec<(usize, TestResult)>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let next_index = &next_index;
            let builder = std::thread::Builder::new().stack_size(8 * 1024 * 1024);
            let handle = builder
                .spawn_scoped(scope, move || {
                    let mut local_checked = None;
                    let mut local_reference = None;
                    let mut local_out = Vec::new();
                    loop {
                        let idx = next_index.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if idx >= selected_ref.len() {
                            break;
                        }
                        let (function, label) = selected_ref[idx];
                        let Some(kind) = classify_test_return(function) else {
                            local_out.push((
                                idx,
                                TestResult {
                                    declaration: function.declaration,
                                    name: label.to_owned(),
                                    failure: Some("test must return void or !E void".into()),
                                },
                            ));
                            continue;
                        };
                        let failure = if let Some((copy, drop)) = selected {
                            let locator = protocols.and_then(|p| p.source_locator.clone());
                            let session = local_checked.get_or_insert_with(|| {
                                crate::execution::CheckedSession::new(
                                    std::borrow::Cow::Borrowed(adapted_ref),
                                    crate::resources::Selection::Identity(copy),
                                    crate::resources::Selection::Identity(drop),
                                    fuel,
                                    inline,
                                )
                                .map(|session| session.with_source_locator(locator))
                            });
                            run_one_checked_ref(session, function, kind)
                        } else {
                            let session = local_reference.get_or_insert_with(|| {
                                crate::execution::ReferenceSession::new(
                                    std::borrow::Cow::Borrowed(package),
                                    fuel,
                                )
                            });
                            run_one_reference_ref(session, function, kind)
                        };
                        local_out.push((
                            idx,
                            TestResult {
                                declaration: function.declaration,
                                name: label.to_owned(),
                                failure,
                            },
                        ));
                    }
                    local_out
                })
                .expect("failed to spawn test worker thread");
            handles.push(handle);
        }
        handles
            .into_iter()
            .map(|h| h.join().expect("test worker thread panicked"))
            .collect()
    });

    let mut ordered: Vec<(usize, TestResult)> = worker_results.drain(..).flatten().collect();
    ordered.sort_by_key(|(idx, _)| *idx);
    report.results = ordered.into_iter().map(|(_, r)| r).collect();
    Ok(report)
}

fn test_functions(
    package: &Package,
    identity: u64,
) -> Result<Vec<&nir::program::Function>, String> {
    // Index once, but diagnose only declarations selected by primary identity.
    // Keep the tests vector as the authority for stable execution order.
    let mut definitions = std::collections::BTreeMap::new();
    for function in &package.functions {
        definitions
            .entry(function.declaration)
            .and_modify(|value| *value = None)
            .or_insert(Some(function));
    }
    let mut seen = std::collections::BTreeSet::new();
    package
        .tests
        .iter()
        .filter(|id| id.package == identity)
        .map(|id| {
            if !seen.insert(*id) {
                return Err("duplicate source test identity".to_owned());
            }
            let function = definitions
                .get(id)
                .ok_or("test declaration has no executable body")?
                .ok_or("test declaration has ambiguous executable bodies")?;
            if function.phase != nir::program::FunctionPhase::Runtime
                || !function.type_parameters.is_empty()
                || !function.parameters.is_empty()
                || !function.env_parameters.is_empty()
            {
                return Err("test must be a non-generic zero-argument runtime function".into());
            }
            Ok(function)
        })
        .collect::<Result<Vec<_>, String>>()
}

#[derive(Debug)]
pub struct TestEntry {
    pub declaration: DeclarationId,
    pub name: String,
}

#[derive(Debug, Default)]
pub struct TestInventory {
    pub entries: Vec<TestEntry>,
    pub filtered_out: usize,
}

impl fmt::Display for TestInventory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(test-inventory")?;
        for entry in &self.entries {
            write!(
                f,
                " (test (declaration {}) (name {}))",
                entry.declaration,
                nir::program::Literal::String(entry.name.clone())
            )?;
        }
        write!(
            f,
            " (count {}) (filtered-out {}))",
            self.entries.len(),
            self.filtered_out
        )
    }
}

/// Discover validated primary-package test identities without execution.
pub fn discover(
    package: &Package,
    identity: u64,
    filter: Option<&str>,
) -> Result<TestInventory, String> {
    let mut inventory = TestInventory::default();
    for function in test_functions(package, identity)? {
        let name = test_label(function);
        if filter.is_some_and(|text| !name.contains(text)) {
            inventory.filtered_out += 1;
        } else {
            inventory.entries.push(TestEntry {
                declaration: function.declaration,
                name: name.into(),
            });
        }
    }
    Ok(inventory)
}

fn test_label(function: &nir::program::Function) -> &str {
    function
        .name
        .rsplit('$')
        .next()
        .filter(|label| !label.is_empty())
        .unwrap_or("anonymous")
}

/// LLVM execution of ordinary source tests, isolated by declaration identity.
/// Each runtime deadline starts after compilation; a failed test does not stop
/// the remaining selected tests. Native stdout is not the structured report.
pub fn run_native_report_filtered(
    package: &Package,
    identity: u64,
    fuel: u64,
    protocols: Option<&elaboration::program::Protocols>,
    filter: Option<&str>,
    toolchain: &crate::host::Toolchain,
    timeout: std::time::Duration,
) -> Result<TestReport, String> {
    run_native_report_filtered_with_inlining(
        package, identity, fuel, protocols, filter, toolchain, timeout, false,
    )
}

/// Native tests share a lazily expanded source copy, but regenerate each test's
/// checked instance and cleanup schedule by declaration identity.
pub fn run_native_report_filtered_with_inlining(
    package: &Package,
    identity: u64,
    fuel: u64,
    protocols: Option<&elaboration::program::Protocols>,
    filter: Option<&str>,
    toolchain: &crate::host::Toolchain,
    timeout: std::time::Duration,
    inline: bool,
) -> Result<TestReport, String> {
    run_native_report_filtered_with_inlining_and_jobs(
        package, identity, fuel, protocols, filter, toolchain, timeout, inline, 1,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_native_report_filtered_with_inlining_and_jobs(
    package: &Package,
    identity: u64,
    fuel: u64,
    protocols: Option<&elaboration::program::Protocols>,
    filter: Option<&str>,
    toolchain: &crate::host::Toolchain,
    timeout: std::time::Duration,
    inline: bool,
    jobs: usize,
) -> Result<TestReport, String> {
    let emit_options = crate::host::HostEmitOptions {
        optimization: toolchain.optimization,
        build_modes: protocols
            .map(|protocols| protocols.build_modes.clone())
            .unwrap_or_default(),
        source_locator: protocols.and_then(|protocols| protocols.source_locator.clone()),
    };
    run_native_report_filtered_with_options(
        package,
        identity,
        fuel,
        protocols,
        &emit_options,
        filter,
        toolchain,
        timeout,
        inline,
        jobs,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_native_report_filtered_with_options(
    package: &Package,
    identity: u64,
    fuel: u64,
    protocols: Option<&elaboration::program::Protocols>,
    emit_options: &crate::host::HostEmitOptions,
    filter: Option<&str>,
    toolchain: &crate::host::Toolchain,
    timeout: std::time::Duration,
    inline: bool,
    jobs: usize,
) -> Result<TestReport, String> {
    run_native_report_filtered_with_options_and_catalog(
        package,
        identity,
        fuel,
        protocols,
        emit_options,
        filter,
        toolchain,
        timeout,
        inline,
        jobs,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_native_report_filtered_with_options_and_catalog(
    package: &Package,
    identity: u64,
    fuel: u64,
    protocols: Option<&elaboration::program::Protocols>,
    emit_options: &crate::host::HostEmitOptions,
    filter: Option<&str>,
    toolchain: &crate::host::Toolchain,
    timeout: std::time::Duration,
    inline: bool,
    jobs: usize,
    prepared_catalog: Option<elaboration::materialization::PreparedCatalog>,
) -> Result<TestReport, String> {
    run_native_report_filtered_cow(
        std::borrow::Cow::Borrowed(package),
        identity,
        fuel,
        protocols,
        emit_options,
        filter,
        toolchain,
        timeout,
        inline,
        jobs,
        prepared_catalog,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_native_report_filtered_owned_with_options_and_catalog(
    package: Package,
    identity: u64,
    fuel: u64,
    protocols: Option<&elaboration::program::Protocols>,
    emit_options: &crate::host::HostEmitOptions,
    filter: Option<&str>,
    toolchain: &crate::host::Toolchain,
    timeout: std::time::Duration,
    inline: bool,
    jobs: usize,
    prepared_catalog: Option<elaboration::materialization::PreparedCatalog>,
    single_shot: bool,
) -> Result<TestReport, String> {
    run_native_report_filtered_cow(
        std::borrow::Cow::Owned(package),
        identity,
        fuel,
        protocols,
        emit_options,
        filter,
        toolchain,
        timeout,
        inline,
        jobs,
        prepared_catalog,
        single_shot,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_native_report_filtered_cow(
    package: std::borrow::Cow<'_, Package>,
    identity: u64,
    fuel: u64,
    protocols: Option<&elaboration::program::Protocols>,
    emit_options: &crate::host::HostEmitOptions,
    filter: Option<&str>,
    toolchain: &crate::host::Toolchain,
    timeout: std::time::Duration,
    inline: bool,
    jobs: usize,
    prepared_catalog: Option<elaboration::materialization::PreparedCatalog>,
    single_shot: bool,
) -> Result<TestReport, String> {
    if fuel == 0 {
        return Err("test fuel must be positive".into());
    }
    if timeout.is_zero() {
        return Err("native test timeout must be positive".into());
    }
    if inline && protocols.is_none() {
        return Err("inline native tests require Copy and Drop bindings".into());
    }
    let selected = protocols
        .map(|protocols| {
            Ok::<_, String>((
                protocols.copy.ok_or("missing test Copy binding")?,
                protocols.drop.ok_or("missing test Drop binding")?,
            ))
        })
        .transpose()?;
    let mut report = TestReport::default();
    struct SelectedTestMeta {
        declaration: DeclarationId,
        label: String,
        kind: Option<TestReturnKind>,
    }
    let mut selected_meta = Vec::new();
    for function in test_functions(package.as_ref(), identity)? {
        let label = test_label(function);
        if filter.is_some_and(|filter| !label.contains(filter)) {
            report.filtered_out += 1;
            continue;
        }
        selected_meta.push(SelectedTestMeta {
            declaration: function.declaration,
            label: label.to_owned(),
            kind: classify_test_return(function),
        });
    }
    if selected_meta.is_empty() {
        return Ok(report);
    }

    let mut results: Vec<Option<TestResult>> = (0..selected_meta.len()).map(|_| None).collect();
    let mut valid_tests: Vec<(usize, DeclarationId, TestReturnKind)> =
        Vec::with_capacity(selected_meta.len());
    for (idx, meta) in selected_meta.iter().enumerate() {
        if let Some(kind) = meta.kind {
            valid_tests.push((idx, meta.declaration, kind));
        } else {
            results[idx] = Some(TestResult {
                declaration: meta.declaration,
                name: meta.label.clone(),
                failure: Some("test must return void or !E void".into()),
            });
        }
    }

    let finish_report = |mut report: TestReport, results: Vec<Option<TestResult>>| -> TestReport {
        report.results = results
            .into_iter()
            .map(|r| r.expect("every selected test produces a result"))
            .collect();
        report
    };

    if valid_tests.is_empty() {
        return Ok(finish_report(report, results));
    }

    let (mut working_package, prepared_catalog) = if inline {
        match crate::host::inline_package(package.as_ref(), fuel) {
            Ok(expanded) => (std::borrow::Cow::Owned(expanded), None),
            Err(err) => {
                for (idx, declaration, _) in valid_tests {
                    results[idx] = Some(TestResult {
                        declaration,
                        name: selected_meta[idx].label.clone(),
                        failure: Some(err.clone()),
                    });
                }
                return Ok(finish_report(report, results));
            }
        }
    } else {
        (package, prepared_catalog)
    };

    let has_error_result = valid_tests
        .iter()
        .any(|(_, _, kind)| *kind == TestReturnKind::ErrorResultVoid);
    struct RunnableTest {
        index: usize,
        entry_declaration: DeclarationId,
        error_descriptions: Option<Vec<String>>,
    }
    let mut runnable = Vec::with_capacity(valid_tests.len());
    if has_error_result {
        let adapted = working_package.to_mut();
        for (idx, declaration, kind) in valid_tests {
            match kind {
                TestReturnKind::Void => runnable.push(RunnableTest {
                    index: idx,
                    entry_declaration: declaration,
                    error_descriptions: None,
                }),
                TestReturnKind::ErrorResultVoid => {
                    match crate::host::synthesize_error_test_adapter(adapted, declaration) {
                        Ok((adapter, error_descriptions)) => runnable.push(RunnableTest {
                            index: idx,
                            entry_declaration: adapter,
                            error_descriptions: Some(error_descriptions),
                        }),
                        Err(err) => {
                            results[idx] = Some(TestResult {
                                declaration,
                                name: selected_meta[idx].label.clone(),
                                failure: Some(err),
                            });
                        }
                    }
                }
            }
        }
    } else {
        for (idx, declaration, _) in valid_tests {
            runnable.push(RunnableTest {
                index: idx,
                entry_declaration: declaration,
                error_descriptions: None,
            });
        }
    }

    if runnable.is_empty() {
        return Ok(finish_report(report, results));
    }

    let steps = match usize::try_from(fuel) {
        Ok(steps) => steps,
        Err(_) => {
            for item in runnable {
                let meta = &selected_meta[item.index];
                results[item.index] = Some(TestResult {
                    declaration: meta.declaration,
                    name: meta.label.clone(),
                    failure: Some("host pipeline budget is too large".into()),
                });
            }
            return Ok(finish_report(report, results));
        }
    };
    let budget = elaboration::ptc::Budget {
        steps,
        ..Default::default()
    };

    let prep_workers = jobs.max(1).min(runnable.len().max(1));
    // Partition large test suites into balanced round-robin shards (target ~3
    // tests per shard when multiple workers are available, or 1 unified batch
    // when single-threaded or small). Each shard materializes and cleanup-checks
    // its shared std/library closure once, cutting total materialization CPU
    // dramatically while keeping multi-core wall time well below per-test prep.
    let batch_shards: Vec<(DeclarationId, Vec<usize>)> = if runnable.len() > 1 {
        let shard_count = if prep_workers <= 1 || runnable.len() <= 3 {
            1
        } else {
            runnable.len().div_ceil(3).min(prep_workers).max(1)
        };
        let mut buckets: Vec<Vec<usize>> = (0..shard_count).map(|_| Vec::new()).collect();
        for pos in 0..runnable.len() {
            buckets[pos % shard_count].push(pos);
        }
        let adapted = working_package.to_mut();
        let mut shards = Vec::with_capacity(shard_count);
        for (shard_idx, positions) in buckets.into_iter().enumerate() {
            if positions.len() <= 1 {
                continue;
            }
            let entries: Vec<DeclarationId> = positions
                .iter()
                .map(|&p| runnable[p].entry_declaration)
                .collect();
            if let Some(root_decl) = synthesize_batch_test_root(adapted, &entries, shard_idx) {
                shards.push((root_decl, positions));
            }
        }
        shards
    } else {
        Vec::new()
    };

    let arc_package = std::sync::Arc::new(working_package.into_owned());
    let snapshot = match prepared_catalog {
        Some(catalog) => elaboration::materialization::DeclarationSnapshot::from_prepared(
            std::sync::Arc::clone(&arc_package),
            catalog,
        ),
        None => elaboration::materialization::DeclarationSnapshot::new(std::sync::Arc::clone(
            &arc_package,
        )),
    };

    let mut prepared_tests: Vec<crate::host::PreparedNativeTest> =
        Vec::with_capacity(runnable.len());
    let _prep_timing = crate::timings::phase("test_prepare_cleanup");

    if let Some((copy, drop)) = selected {
        let context = match crate::resources::ProtocolContext::selected_in_source(
            snapshot,
            crate::resources::Selection::Identity(copy),
            Some(crate::resources::Selection::Identity(drop)),
            budget,
        ) {
            Ok(context) => context,
            Err(err) => {
                for item in runnable {
                    let meta = &selected_meta[item.index];
                    results[item.index] = Some(TestResult {
                        declaration: meta.declaration,
                        name: meta.label.clone(),
                        failure: Some(err.clone()),
                    });
                }
                return Ok(finish_report(report, results));
            }
        };
        let mut base_session = {
            let _precheck_timing = crate::timings::phase("test_prep_precheck");
            let mut sort_fuel = steps;
            let _ = context.source().warm_parameter_sorts(&mut sort_fuel);
            let mut session =
                elaboration::materialization::InstantiationSession::new(context.source());
            if runnable.len() > 1 {
                let roots: Vec<iir::InstanceKey> = if !batch_shards.is_empty() {
                    batch_shards
                        .iter()
                        .map(|(root, _)| iir::InstanceKey {
                            declaration: *root,
                            arguments: vec![].into(),
                        })
                        .collect()
                } else {
                    runnable
                        .iter()
                        .map(|item| iir::InstanceKey {
                            declaration: item.entry_declaration,
                            arguments: vec![].into(),
                        })
                        .collect()
                };
                let mut precheck_fuel = steps;
                let _ = session.precheck_reachable_roots(&roots, &mut precheck_fuel);
            }
            session
        };

        let locator = emit_options.source_locator.as_deref();
        let mut per_pos_outcomes: Vec<Option<Result<crate::cleanup::Executable, String>>> =
            (0..runnable.len()).map(|_| None).collect();

        if !batch_shards.is_empty() {
            let shard_slots: Vec<
                std::sync::Mutex<Option<Vec<(usize, crate::cleanup::Executable)>>>,
            > = (0..batch_shards.len())
                .map(|_| std::sync::Mutex::new(None))
                .collect();
            let shard_workers = prep_workers.min(batch_shards.len()).max(1);
            let context_ref = &context;
            let runnable_ref = &runnable;
            let batch_shards_ref = &batch_shards;
            let shard_slots_ref = &shard_slots;
            let split_workers = if shard_workers <= 1 {
                prep_workers
            } else {
                1
            };
            if shard_workers <= 1 {
                let mut scratch_package = None;
                for (shard_idx, (root_decl, positions)) in batch_shards_ref.iter().enumerate() {
                    if let Ok(batch_exec) = crate::host::prepare_checked_test_in_context(
                        context_ref,
                        *root_decl,
                        fuel,
                        locator,
                        &mut scratch_package,
                        &mut base_session,
                    ) {
                        let entries: Vec<DeclarationId> = positions
                            .iter()
                            .map(|&p| runnable_ref[p].entry_declaration)
                            .collect();
                        if let Some(split_execs) =
                            split_checked_batch_executable(&batch_exec, &entries, split_workers)
                        {
                            let paired = positions.iter().copied().zip(split_execs).collect();
                            *shard_slots_ref[shard_idx]
                                .lock()
                                .expect("shard prep lock poisoned") = Some(paired);
                        }
                        if single_shot {
                            std::mem::forget(batch_exec);
                        }
                    }
                }
                if single_shot {
                    std::mem::forget(scratch_package);
                }
            } else {
                let next_shard = std::sync::atomic::AtomicUsize::new(0);
                let base_session_ref = &base_session;
                let _outer_parallel = crate::cleanup::enter_outer_parallel_scope();
                crate::package_cache::run_in_scoped_pool(shard_workers, &|| {
                    let mut scratch_package = None;
                    let mut local_session = base_session_ref.clone_phase_state();
                    loop {
                        let s = next_shard.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if s >= batch_shards_ref.len() {
                            break;
                        }
                        let (root_decl, ref positions) = batch_shards_ref[s];
                        if let Ok(batch_exec) = crate::host::prepare_checked_test_in_context(
                            context_ref,
                            root_decl,
                            fuel,
                            locator,
                            &mut scratch_package,
                            &mut local_session,
                        ) {
                            let entries: Vec<DeclarationId> = positions
                                .iter()
                                .map(|&p| runnable_ref[p].entry_declaration)
                                .collect();
                            if let Some(split_execs) =
                                split_checked_batch_executable(&batch_exec, &entries, split_workers)
                            {
                                let paired = positions.iter().copied().zip(split_execs).collect();
                                *shard_slots_ref[s]
                                    .lock()
                                    .expect("shard prep lock poisoned") = Some(paired);
                            }
                            if single_shot {
                                std::mem::forget(batch_exec);
                            }
                        }
                    }
                    if single_shot {
                        std::mem::forget(local_session);
                        std::mem::forget(scratch_package);
                    }
                });
            }
            for slot in shard_slots {
                if let Some(paired) = slot.into_inner().expect("shard prep lock poisoned") {
                    for (pos, exec) in paired {
                        per_pos_outcomes[pos] = Some(Ok(exec));
                    }
                }
            }
        }

        let remaining: Vec<usize> = per_pos_outcomes
            .iter()
            .enumerate()
            .filter_map(|(pos, outcome)| outcome.is_none().then_some(pos))
            .collect();

        if !remaining.is_empty() {
            if prep_workers <= 1 || remaining.len() <= 1 {
                let mut scratch_package = None;
                for pos in remaining {
                    per_pos_outcomes[pos] = Some(crate::host::prepare_checked_test_in_context(
                        &context,
                        runnable[pos].entry_declaration,
                        fuel,
                        locator,
                        &mut scratch_package,
                        &mut base_session,
                    ));
                }
            } else {
                let next_pos = std::sync::atomic::AtomicUsize::new(0);
                let slots: Vec<
                    std::sync::Mutex<Option<Result<crate::cleanup::Executable, String>>>,
                > = (0..remaining.len())
                    .map(|_| std::sync::Mutex::new(None))
                    .collect();
                let remaining_ref = &remaining;
                let runnable_ref = &runnable;
                let context_ref = &context;
                let base_session_ref = &base_session;
                let _outer_parallel = crate::cleanup::enter_outer_parallel_scope();
                crate::package_cache::run_in_scoped_pool(
                    prep_workers.min(remaining.len()),
                    &|| {
                        let mut scratch_package = None;
                        let mut local_session = base_session_ref.clone_phase_state();
                        loop {
                            let idx = next_pos.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            if idx >= remaining_ref.len() {
                                break;
                            }
                            let pos = remaining_ref[idx];
                            let outcome = crate::host::prepare_checked_test_in_context(
                                context_ref,
                                runnable_ref[pos].entry_declaration,
                                fuel,
                                locator,
                                &mut scratch_package,
                                &mut local_session,
                            );
                            *slots[idx].lock().expect("native test prep lock poisoned") =
                                Some(outcome);
                        }
                    },
                );
                for (pos, slot) in remaining.into_iter().zip(slots) {
                    per_pos_outcomes[pos] = slot
                        .into_inner()
                        .expect("native test prep lock poisoned");
                }
            }
        }

        for (item, outcome) in runnable.into_iter().zip(per_pos_outcomes) {
            match outcome.expect("native test slot populated") {
                Ok(executable) => prepared_tests.push(crate::host::PreparedNativeTest {
                    index: item.index,
                    unit: crate::host::PreparedTestUnit::Checked(executable),
                    error_descriptions: item.error_descriptions,
                }),
                Err(err) => {
                    let meta = &selected_meta[item.index];
                    results[item.index] = Some(TestResult {
                        declaration: meta.declaration,
                        name: meta.label.clone(),
                        failure: Some(err),
                    });
                }
            }
        }
        if single_shot {
            std::mem::forget(base_session);
            std::mem::forget(context);
        }
    } else {
        let source = elaboration::materialization::DeclarationSource::Snapshot(&snapshot);
        let mut sort_fuel = steps;
        let _ = source.warm_parameter_sorts(&mut sort_fuel);
        let mut base_session = elaboration::materialization::InstantiationSession::new(source);
        if runnable.len() > 1 {
            let roots: Vec<iir::InstanceKey> = if !batch_shards.is_empty() {
                batch_shards
                    .iter()
                    .map(|(root, _)| iir::InstanceKey {
                        declaration: *root,
                        arguments: vec![].into(),
                    })
                    .collect()
            } else {
                runnable
                    .iter()
                    .map(|item| iir::InstanceKey {
                        declaration: item.entry_declaration,
                        arguments: vec![].into(),
                    })
                    .collect()
            };
            let mut precheck_fuel = steps;
            let _ = base_session.precheck_reachable_roots(&roots, &mut precheck_fuel);
        }

        let mut per_pos_outcomes: Vec<Option<Result<iir::Package, String>>> =
            (0..runnable.len()).map(|_| None).collect();

        if !batch_shards.is_empty() {
            let shard_slots: Vec<std::sync::Mutex<Option<Vec<(usize, iir::Package)>>>> =
                (0..batch_shards.len())
                    .map(|_| std::sync::Mutex::new(None))
                    .collect();
            let shard_workers = prep_workers.min(batch_shards.len()).max(1);
            let run_shard = |shard_idx: usize,
                             local_session: &mut elaboration::materialization::InstantiationSession<
                '_,
            >| {
                let (root_decl, ref positions) = batch_shards[shard_idx];
                if let Ok(batch_graph) = crate::host::prepare_unchecked_test_in_session(
                    root_decl,
                    fuel,
                    local_session,
                ) {
                    let entries: Vec<DeclarationId> = positions
                        .iter()
                        .map(|&p| runnable[p].entry_declaration)
                        .collect();
                    let split_workers = if shard_workers <= 1 {
                        prep_workers
                    } else {
                        1
                    };
                    if let Some(split_graphs) =
                        split_unchecked_batch_graph(&batch_graph, &entries, split_workers)
                    {
                        let paired = positions.iter().copied().zip(split_graphs).collect();
                        *shard_slots[shard_idx]
                            .lock()
                            .expect("shard prep lock poisoned") = Some(paired);
                    }
                    if single_shot {
                        std::mem::forget(batch_graph);
                    }
                }
            };
            if shard_workers <= 1 {
                for shard_idx in 0..batch_shards.len() {
                    run_shard(shard_idx, &mut base_session);
                }
            } else {
                let next_shard = std::sync::atomic::AtomicUsize::new(0);
                crate::package_cache::run_in_scoped_pool(shard_workers, &|| {
                    let mut local_session = base_session.clone_phase_state();
                    loop {
                        let s = next_shard.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if s >= batch_shards.len() {
                            break;
                        }
                        run_shard(s, &mut local_session);
                    }
                    if single_shot {
                        std::mem::forget(local_session);
                    }
                });
            }
            for slot in shard_slots {
                if let Some(paired) = slot.into_inner().expect("shard prep lock poisoned") {
                    for (pos, graph) in paired {
                        per_pos_outcomes[pos] = Some(Ok(graph));
                    }
                }
            }
        }

        let remaining: Vec<usize> = per_pos_outcomes
            .iter()
            .enumerate()
            .filter_map(|(pos, outcome)| outcome.is_none().then_some(pos))
            .collect();

        if !remaining.is_empty() {
            if prep_workers <= 1 || remaining.len() <= 1 {
                for pos in remaining {
                    per_pos_outcomes[pos] = Some(crate::host::prepare_unchecked_test_in_session(
                        runnable[pos].entry_declaration,
                        fuel,
                        &mut base_session,
                    ));
                }
            } else {
                let next_pos = std::sync::atomic::AtomicUsize::new(0);
                let slots: Vec<std::sync::Mutex<Option<Result<iir::Package, String>>>> =
                    (0..remaining.len())
                        .map(|_| std::sync::Mutex::new(None))
                        .collect();
                let remaining_ref = &remaining;
                let runnable_ref = &runnable;
                let base_session_ref = &base_session;
                crate::package_cache::run_in_scoped_pool(
                    prep_workers.min(remaining.len()),
                    &|| {
                        let mut local_session = base_session_ref.clone_phase_state();
                        loop {
                            let idx = next_pos.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            if idx >= remaining_ref.len() {
                                break;
                            }
                            let pos = remaining_ref[idx];
                            let outcome = crate::host::prepare_unchecked_test_in_session(
                                runnable_ref[pos].entry_declaration,
                                fuel,
                                &mut local_session,
                            );
                            *slots[idx].lock().expect("native test prep lock poisoned") =
                                Some(outcome);
                        }
                    },
                );
                for (pos, slot) in remaining.into_iter().zip(slots) {
                    per_pos_outcomes[pos] = slot
                        .into_inner()
                        .expect("native test prep lock poisoned");
                }
            }
        }

        for (item, outcome) in runnable.into_iter().zip(per_pos_outcomes) {
            match outcome.expect("native test slot populated") {
                Ok(graph) => prepared_tests.push(crate::host::PreparedNativeTest {
                    index: item.index,
                    unit: crate::host::PreparedTestUnit::Unchecked(graph),
                    error_descriptions: item.error_descriptions,
                }),
                Err(err) => {
                    let meta = &selected_meta[item.index];
                    results[item.index] = Some(TestResult {
                        declaration: meta.declaration,
                        name: meta.label.clone(),
                        failure: Some(err),
                    });
                }
            }
        }
        if single_shot {
            std::mem::forget(base_session);
            std::mem::forget(snapshot);
        }
    }

    drop(_prep_timing);
    if prepared_tests.is_empty() {
        if single_shot {
            std::mem::forget(arc_package);
        }
        return Ok(finish_report(report, results));
    }

    let attributes = &arc_package.definition_attributes;
    let safety_contracts = Some(&arc_package.safety_contracts);
    let run_standalone = |tests: &[&crate::host::PreparedNativeTest],
                          results: &mut [Option<TestResult>]|
     -> Result<(), String> {
        let worker_count = jobs.max(1).min(tests.len().max(1));
        let outcomes = crate::package_cache::parallel_map_ordered(tests, worker_count, |&test| {
            let outcome = crate::host::emit_prepared_native_test(
                test,
                attributes,
                safety_contracts,
                fuel,
                emit_options,
            )
            .and_then(|ir| toolchain.execute_test(&ir, timeout));
            Ok::<_, String>((test.index, outcome.err()))
        })?;
        for (idx, failure) in outcomes {
            let meta = &selected_meta[idx];
            results[idx] = Some(TestResult {
                declaration: meta.declaration,
                name: meta.label.clone(),
                failure,
            });
        }
        Ok(())
    };

    if prepared_tests.len() == 1 {
        let single = [&prepared_tests[0]];
        run_standalone(&single, &mut results)?;
        if single_shot {
            std::mem::forget((prepared_tests, arc_package));
        }
        return Ok(finish_report(report, results));
    }

    let batched = crate::host::emit_batched_native_tests(
        &prepared_tests,
        selected.is_some(),
        attributes,
        safety_contracts,
        fuel,
        emit_options,
    )?;
    for (idx, err) in batched.errors {
        let meta = &selected_meta[idx];
        results[idx] = Some(TestResult {
            declaration: meta.declaration,
            name: meta.label.clone(),
            failure: Some(err),
        });
    }

    let by_index: std::collections::BTreeMap<usize, &crate::host::PreparedNativeTest> =
        prepared_tests.iter().map(|t| (t.index, t)).collect();
    let mut standalone_indices = batched.standalone;

    if batched.included.len() == 1 {
        standalone_indices.push(batched.included[0].1);
    } else if batched.included.len() > 1 {
        let combined_ir = batched
            .ir
            .as_deref()
            .expect("combined IR present for batched native tests");
        match toolchain.compile_executable_file(combined_ir) {
            Ok(compiled_exe) => {
                let exec_workers = jobs.max(1).min(batched.included.len().max(1));
                let outcomes = crate::package_cache::parallel_map_ordered(
                    &batched.included,
                    exec_workers,
                    |&(slot, orig_idx)| {
                        let arg = slot.to_string();
                        let outcome = compiled_exe.run_test_with_args(&[arg.as_str()], timeout);
                        Ok::<_, String>((orig_idx, outcome.err()))
                    },
                )?;
                for (orig_idx, failure) in outcomes {
                    let meta = &selected_meta[orig_idx];
                    results[orig_idx] = Some(TestResult {
                        declaration: meta.declaration,
                        name: meta.label.clone(),
                        failure,
                    });
                }
            }
            Err(_) => {
                // Automatic per-test fallback so backend or toolchain errors are
                // attributed individually without blocking passing tests.
                for (_, orig_idx) in batched.included {
                    standalone_indices.push(orig_idx);
                }
            }
        }
    }

    if !standalone_indices.is_empty() {
        let standalone_refs: Vec<&crate::host::PreparedNativeTest> = standalone_indices
            .into_iter()
            .map(|idx| by_index[&idx])
            .collect();
        run_standalone(&standalone_refs, &mut results)?;
    }

    if single_shot {
        std::mem::forget((batched.ir, prepared_tests, arc_package));
    }

    Ok(finish_report(report, results))
}

/// Synthesize a single zero-argument `() -> void` NIR root function that invokes
/// every runnable test entry sequentially inside a block.
///
/// This wrapper is never executed at runtime; materializing and cleanup-verifying
/// it once allows all tests in a suite to share materialized `std`/library
/// instances, nominal layouts, cleanup schedules, text-region inference, and
/// behavior certification, before pruning the verified graph per test entry for
/// isolated native execution.
fn synthesize_batch_test_root(
    package: &mut Package,
    entries: &[DeclarationId],
    shard_index: usize,
) -> Option<DeclarationId> {
    use nir::{
        Primitive, Term,
        program::{Expr, ExprKind as K, Function, FunctionPhase, SourceRange},
    };
    if entries.len() <= 1 {
        return None;
    }

    let void_ty = Term::Primitive(Primitive::Void);
    let mut entry_sigs: Vec<(DeclarationId, Term, Term)> = Vec::with_capacity(entries.len());
    for &decl in entries {
        let func = package.functions.iter().find(|f| f.declaration == decl)?;
        let Term::Function { parameters, result } = func.signature.callable_signature() else {
            return None;
        };
        if func.phase != FunctionPhase::Runtime
            || !func.type_parameters.is_empty()
            || !func.parameters.is_empty()
            || !func.env_parameters.is_empty()
            || !parameters.is_empty()
        {
            return None;
        }
        entry_sigs.push((decl, func.signature.clone(), (**result).clone()));
    }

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
        declaration.local = declaration.local.checked_sub(1)?;
    }

    let mut cursor = 0u32;
    let mut next_source = || {
        let start = cursor;
        cursor = cursor.wrapping_add(1);
        SourceRange { start, end: cursor }
    };

    let statements: Vec<Expr> = entry_sigs
        .iter()
        .map(|(decl, sig, res_ty)| Expr {
            source: next_source(),
            ty: res_ty.clone(),
            kind: K::Call {
                callee: Box::new(Expr {
                    source: next_source(),
                    ty: sig.clone(),
                    kind: K::Function(*decl),
                }),
                arguments: vec![],
                env_arguments: vec![],
                parameter_bindings: vec![],
            },
        })
        .collect();

    let unit_result = Expr {
        source: next_source(),
        ty: void_ty.clone(),
        kind: K::Unit,
    };
    let body_source = next_source();
    let wrapper_source = next_source();
    let wrapper = Function {
        interface: nir::program::FunctionDeclaration {
            source: wrapper_source,
            declaration,
            name: format!("<host-test-batch-root-{shard_index}>"),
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
                result: Box::new(void_ty.clone()),
            },
        },
        runtime_deliveries: Default::default(),
        body: Expr {
            source: body_source,
            ty: void_ty,
            kind: K::Block {
                statements,
                result: Some(Box::new(unit_result)),
            },
        },
    };
    package.functions.push(wrapper);
    Some(declaration)
}

struct BatchGraphIndex<'a> {
    graph: &'a iir::Package,
    schedule: Option<&'a iir::cleanup::Schedule>,
    dyn_cleanups: &'a [crate::cleanup::DynCleanup],
    key_to_fn_idx: std::collections::HashMap<&'a iir::InstanceKey, usize>,
    decl_no_args_idx: std::collections::HashMap<DeclarationId, usize>,
    dispatch_by_iface_member:
        std::collections::HashMap<(DeclarationId, DeclarationId), Vec<usize>>,
    sched_fns_by_key: std::collections::HashMap<&'a iir::InstanceKey, Vec<usize>>,
    aliases_by_key: std::collections::HashMap<&'a iir::InstanceKey, Vec<usize>>,
    closures_by_key: std::collections::HashMap<&'a iir::InstanceKey, Vec<usize>>,
    base_seed_fns: Vec<usize>,
    base_seed_vtables: Vec<usize>,
    base_seed_templates: Vec<usize>,
    base_seed_dyn_cleanups: bool,
}

impl<'a> BatchGraphIndex<'a> {
    fn build(
        graph: &'a iir::Package,
        schedule: Option<&'a iir::cleanup::Schedule>,
        dyn_cleanups: &'a [crate::cleanup::DynCleanup],
    ) -> Self {
        use std::collections::HashMap;
        let mut key_to_fn_idx = HashMap::with_capacity(graph.functions.len());
        let mut decl_no_args_idx = HashMap::new();
        for (idx, func) in graph.functions.iter().enumerate() {
            key_to_fn_idx.insert(&func.key, idx);
            if func.key.arguments.is_empty() {
                decl_no_args_idx.insert(func.key.declaration, idx);
            }
        }
        let mut dispatch_by_iface_member: HashMap<(DeclarationId, DeclarationId), Vec<usize>> =
            HashMap::new();
        for (d_idx, disp) in graph.dispatch.iter().enumerate() {
            for method in &disp.methods {
                dispatch_by_iface_member
                    .entry((disp.interface, method.member))
                    .or_default()
                    .push(d_idx);
            }
        }
        let mut sched_fns_by_key: HashMap<&'a iir::InstanceKey, Vec<usize>> = HashMap::new();
        let mut aliases_by_key: HashMap<&'a iir::InstanceKey, Vec<usize>> = HashMap::new();
        let mut closures_by_key: HashMap<&'a iir::InstanceKey, Vec<usize>> = HashMap::new();
        if let Some(sched) = schedule {
            for (i, fs) in sched.functions.iter().enumerate() {
                sched_fns_by_key.entry(&fs.instance).or_default().push(i);
            }
            for (i, alias) in sched.aliases.iter().enumerate() {
                aliases_by_key.entry(&alias.instance).or_default().push(i);
            }
            for (i, closure) in sched.closure_definitions.iter().enumerate() {
                closures_by_key.entry(&closure.instance).or_default().push(i);
            }
        }
        let mut index = Self {
            graph,
            schedule,
            dyn_cleanups,
            key_to_fn_idx,
            decl_no_args_idx,
            dispatch_by_iface_member,
            sched_fns_by_key,
            aliases_by_key,
            closures_by_key,
            base_seed_fns: Vec::new(),
            base_seed_vtables: Vec::new(),
            base_seed_templates: Vec::new(),
            base_seed_dyn_cleanups: false,
        };
        // Pre-scan package-level statics, global deliveries, and interface
        // contract expressions once so every per-test BFS starts closed over them.
        let mut seed_fns = Vec::new();
        let mut seed_vtables = Vec::new();
        let mut seed_templates = Vec::new();
        let mut seed_dyn_cleanups = false;
        for static_def in &graph.statics {
            if let Some(init) = &static_def.initializer {
                index.scan_expr(
                    init,
                    &mut seed_fns,
                    &mut seed_vtables,
                    &mut seed_templates,
                );
            }
        }
        for expr in graph.global_runtime_deliveries.values() {
            index.scan_expr(
                expr,
                &mut seed_fns,
                &mut seed_vtables,
                &mut seed_templates,
            );
        }
        for iface in &graph.interfaces {
            for method in &iface.methods {
                if let Ok(program) = nir::contracts::CallableProgram::method(method) {
                    let mut walk_fuel = usize::MAX / 4;
                    let _ = nir::visit::program_expressions(program, &mut walk_fuel, |expr, _| {
                        index.observe_expr_node(
                            expr,
                            &mut seed_fns,
                            &mut seed_vtables,
                            &mut seed_templates,
                        );
                        Ok(())
                    });
                }
            }
        }
        if !graph.dyn_vtables.is_empty() && !dyn_cleanups.is_empty() {
            // Static initializers referencing dyn_vtables may need dyn cleanups.
            if !seed_vtables.is_empty() {
                seed_dyn_cleanups = true;
            }
        }
        seed_fns.sort_unstable();
        seed_fns.dedup();
        seed_vtables.sort_unstable();
        seed_vtables.dedup();
        seed_templates.sort_unstable();
        seed_templates.dedup();
        index.base_seed_fns = seed_fns;
        index.base_seed_vtables = seed_vtables;
        index.base_seed_templates = seed_templates;
        index.base_seed_dyn_cleanups = seed_dyn_cleanups;
        index
    }

    fn lookup_key(&self, key: &iir::InstanceKey) -> Option<usize> {
        self.key_to_fn_idx.get(key).copied()
    }

    fn observe_expr_node(
        &self,
        expr: &nir::program::Expr,
        out_fns: &mut Vec<usize>,
        out_vtables: &mut Vec<usize>,
        out_templates: &mut Vec<usize>,
    ) {
        use nir::program::ExprKind as K;
        if !self.graph.templates.is_empty() {
            for (t_idx, table) in self.graph.templates.iter().enumerate() {
                if expr.ty == *table.logical_type() {
                    out_templates.push(t_idx);
                }
            }
        }
        match &expr.kind {
            K::Function(decl) => {
                if let Some(&idx) = self.decl_no_args_idx.get(decl) {
                    out_fns.push(idx);
                }
            }
            K::FunctionInstance {
                declaration,
                arguments,
            } => {
                let probe = iir::InstanceKey {
                    declaration: *declaration,
                    arguments: arguments.as_slice().into(),
                };
                if let Some(idx) = self.lookup_key(&probe) {
                    out_fns.push(idx);
                }
            }
            K::TraitMethod {
                method_arguments,
                interface_arguments,
                interface,
                member,
                subject,
            } => {
                if let Some(disp_indices) =
                    self.dispatch_by_iface_member.get(&(*interface, *member))
                {
                    for &d_idx in disp_indices {
                        let disp = &self.graph.dispatch[d_idx];
                        if disp.interface_arguments == *interface_arguments
                            && disp.subject == *subject
                        {
                            for m in &disp.methods {
                                if m.member == *member && m.method_arguments == *method_arguments {
                                    let probe = iir::InstanceKey {
                                        declaration: m.body,
                                        arguments: m.arguments.as_slice().into(),
                                    };
                                    if let Some(idx) = self.lookup_key(&probe) {
                                        out_fns.push(idx);
                                    }
                                }
                            }
                            for (_, assoc_expr) in &disp.associated {
                                self.scan_expr(assoc_expr, out_fns, out_vtables, out_templates);
                            }
                        }
                    }
                }
            }
            K::DynCast(cast) => {
                for (vt_idx, vt) in self.graph.dyn_vtables.iter().enumerate() {
                    if vt.interface == cast.interface && vt.subject == cast.subject {
                        out_vtables.push(vt_idx);
                    }
                }
            }
            _ => {}
        }
    }

    fn scan_expr(
        &self,
        expr: &nir::program::Expr,
        out_fns: &mut Vec<usize>,
        out_vtables: &mut Vec<usize>,
        out_templates: &mut Vec<usize>,
    ) {
        let mut walk_fuel = usize::MAX / 4;
        let _ = nir::visit::expression(expr, &mut walk_fuel, |node, _| {
            self.observe_expr_node(node, out_fns, out_vtables, out_templates);
            Ok(())
        });
    }

    fn scan_cleanup_steps(
        &self,
        steps: &[iir::cleanup::Step],
        out_fns: &mut Vec<usize>,
        needs_dyn_cleanups: &mut bool,
    ) {
        use iir::cleanup::Step;
        for step in steps {
            match step {
                Step::Invoke { method, .. } => {
                    if let Some(idx) = self.lookup_key(method) {
                        out_fns.push(idx);
                    }
                }
                Step::IfConstructed { steps, .. } => {
                    self.scan_cleanup_steps(steps, out_fns, needs_dyn_cleanups);
                }
                Step::Switch { branches, .. } => {
                    for branch in branches {
                        self.scan_cleanup_steps(branch, out_fns, needs_dyn_cleanups);
                    }
                }
                Step::Select { cases } => {
                    for case in cases {
                        self.scan_cleanup_steps(&case.steps, out_fns, needs_dyn_cleanups);
                    }
                }
                Step::DropTraitObject { .. } => {
                    *needs_dyn_cleanups = true;
                }
                Step::Release { .. } => {}
            }
        }
    }

    fn prune_for_entry(
        &self,
        entry: &iir::InstanceKey,
    ) -> Option<(iir::Package, Option<iir::cleanup::Schedule>)> {
        let entry_idx = self.lookup_key(entry)?;
        let fn_count = self.graph.functions.len();
        let mut visited_fns = vec![false; fn_count];
        let mut visited_vtables = vec![false; self.graph.dyn_vtables.len()];
        let mut visited_templates = vec![false; self.graph.templates.len()];
        let mut dyn_cleanups_enqueued = false;
        let mut queue = std::collections::VecDeque::new();

        let enqueue_fn = |idx: usize,
                          visited: &mut [bool],
                          queue: &mut std::collections::VecDeque<usize>| {
            if !visited[idx] {
                visited[idx] = true;
                queue.push_back(idx);
            }
        };

        enqueue_fn(entry_idx, &mut visited_fns, &mut queue);
        for &idx in &self.base_seed_fns {
            enqueue_fn(idx, &mut visited_fns, &mut queue);
        }

        let mut pending_vtables = self.base_seed_vtables.clone();
        let mut pending_templates = self.base_seed_templates.clone();
        let mut needs_dyn_cleanups = self.base_seed_dyn_cleanups;
        let mut discovered_fns = Vec::new();

        loop {
            while let Some(vt_idx) = pending_vtables.pop() {
                if !visited_vtables[vt_idx] {
                    visited_vtables[vt_idx] = true;
                    let vt = &self.graph.dyn_vtables[vt_idx];
                    for method in &vt.methods {
                        let probe = iir::InstanceKey {
                            declaration: method.body,
                            arguments: method.arguments.as_slice().into(),
                        };
                        if let Some(idx) = self.lookup_key(&probe) {
                            enqueue_fn(idx, &mut visited_fns, &mut queue);
                        }
                    }
                    if !vt.by_pointer {
                        for dc in self.dyn_cleanups {
                            if dc.subject == vt.subject {
                                discovered_fns.clear();
                                self.scan_cleanup_steps(
                                    &dc.program.steps,
                                    &mut discovered_fns,
                                    &mut needs_dyn_cleanups,
                                );
                                for &idx in &discovered_fns {
                                    enqueue_fn(idx, &mut visited_fns, &mut queue);
                                }
                            }
                        }
                    }
                }
            }
            while let Some(t_idx) = pending_templates.pop() {
                if !visited_templates[t_idx] {
                    visited_templates[t_idx] = true;
                    for target in self.graph.templates[t_idx].targets() {
                        if let Some(idx) = self.lookup_key(target) {
                            enqueue_fn(idx, &mut visited_fns, &mut queue);
                        }
                    }
                }
            }
            if needs_dyn_cleanups && !dyn_cleanups_enqueued {
                dyn_cleanups_enqueued = true;
                for dc in self.dyn_cleanups {
                    discovered_fns.clear();
                    self.scan_cleanup_steps(
                        &dc.program.steps,
                        &mut discovered_fns,
                        &mut needs_dyn_cleanups,
                    );
                    for &idx in &discovered_fns {
                        enqueue_fn(idx, &mut visited_fns, &mut queue);
                    }
                }
            }
            let Some(fn_idx) = queue.pop_front() else {
                break;
            };
            let inst = &self.graph.functions[fn_idx];
            discovered_fns.clear();
            let mut walk_fuel = usize::MAX / 4;
            let _ = nir::visit::expressions(&inst.function, &mut walk_fuel, |node, _| {
                self.observe_expr_node(
                    node,
                    &mut discovered_fns,
                    &mut pending_vtables,
                    &mut pending_templates,
                );
                Ok(())
            });
            for &idx in &discovered_fns {
                enqueue_fn(idx, &mut visited_fns, &mut queue);
            }

            if let Some(sched) = self.schedule {
                if let Some(fs_indices) = self.sched_fns_by_key.get(&inst.key) {
                    for &fs_idx in fs_indices {
                        let fs = &sched.functions[fs_idx];
                        for ctx in &fs.context {
                            if let iir::cleanup::ContextKey::Function { callee, .. } = ctx
                                && let Some(idx) = self.lookup_key(callee)
                            {
                                enqueue_fn(idx, &mut visited_fns, &mut queue);
                            }
                        }
                        discovered_fns.clear();
                        for site in &fs.sites {
                            for action in &site.actions {
                                self.scan_cleanup_steps(
                                    &action.program.steps,
                                    &mut discovered_fns,
                                    &mut needs_dyn_cleanups,
                                );
                            }
                        }
                        for discard in &fs.discards {
                            self.scan_cleanup_steps(
                                &discard.program.steps,
                                &mut discovered_fns,
                                &mut needs_dyn_cleanups,
                            );
                        }
                        for &idx in &discovered_fns {
                            enqueue_fn(idx, &mut visited_fns, &mut queue);
                        }
                    }
                }
                if let Some(alias_indices) = self.aliases_by_key.get(&inst.key) {
                    for &a_idx in alias_indices {
                        let alias = &sched.aliases[a_idx];
                        for ctx in alias.context.iter().chain(&alias.target) {
                            if let iir::cleanup::ContextKey::Function { callee, .. } = ctx
                                && let Some(idx) = self.lookup_key(callee)
                            {
                                enqueue_fn(idx, &mut visited_fns, &mut queue);
                            }
                        }
                    }
                }
                if let Some(closure_indices) = self.closures_by_key.get(&inst.key) {
                    for &c_idx in closure_indices {
                        discovered_fns.clear();
                        self.scan_expr(
                            &sched.closure_definitions[c_idx].definition,
                            &mut discovered_fns,
                            &mut pending_vtables,
                            &mut pending_templates,
                        );
                        for &idx in &discovered_fns {
                            enqueue_fn(idx, &mut visited_fns, &mut queue);
                        }
                    }
                }
            }
        }

        let functions: Vec<iir::FunctionInstance> = self
            .graph
            .functions
            .iter()
            .enumerate()
            .filter(|(idx, _)| visited_fns[*idx])
            .map(|(_, f)| f.clone())
            .collect();
        let is_reachable = |key: &iir::InstanceKey| -> bool {
            self.lookup_key(key).is_some_and(|idx| visited_fns[idx])
        };
        let dyn_vtables = self
            .graph
            .dyn_vtables
            .iter()
            .enumerate()
            .filter(|(idx, _)| visited_vtables[*idx])
            .map(|(_, vt)| vt.clone())
            .collect();
        let templates = self
            .graph
            .templates
            .iter()
            .enumerate()
            .filter(|(idx, _)| visited_templates[*idx])
            .map(|(_, t)| t.clone())
            .collect();
        let callable_identities = self
            .graph
            .callable_identities
            .iter()
            .filter(|id| is_reachable(&id.key))
            .cloned()
            .collect();
        let dispatch: Vec<nir::program::DispatchInstance> = self
            .graph
            .dispatch
            .iter()
            .map(|d| {
                let mut filtered = d.clone();
                filtered.methods.retain(|m| {
                    let probe = iir::InstanceKey {
                        declaration: m.body,
                        arguments: m.arguments.as_slice().into(),
                    };
                    is_reachable(&probe)
                });
                filtered
            })
            .collect();

        let pruned_graph = iir::Package {
            target: self.graph.target,
            expansion_sources: self.graph.expansion_sources.clone(),
            roots: vec![entry.clone()],
            nominals: self.graph.nominals.clone(),
            interfaces: self.graph.interfaces.clone(),
            dyn_interfaces: self.graph.dyn_interfaces.clone(),
            dyn_vtables,
            normal_forms: self.graph.normal_forms.clone(),
            callable_identities,
            functions,
            effect_contracts: self.graph.effect_contracts.clone(),
            templates,
            dispatch,
            runtime_bindings: self.graph.runtime_bindings.clone(),
            runtime_domains: self.graph.runtime_domains.clone(),
            global_runtime_deliveries: self.graph.global_runtime_deliveries.clone(),
            volatile_storage: self.graph.volatile_storage.clone(),
            layout_alignments: self.graph.layout_alignments.clone(),
            match_plans: self.graph.match_plans.clone(),
            statics: self.graph.statics.clone(),
        };

        let pruned_schedule = self.schedule.map(|sched| iir::cleanup::Schedule {
            closure_definitions: sched
                .closure_definitions
                .iter()
                .filter(|c| is_reachable(&c.instance))
                .cloned()
                .collect(),
            borrowed_callable_functions: sched
                .borrowed_callable_functions
                .iter()
                .filter(|k| is_reachable(k))
                .cloned()
                .collect(),
            functions: sched
                .functions
                .iter()
                .filter(|f| is_reachable(&f.instance))
                .cloned()
                .collect(),
            aliases: sched
                .aliases
                .iter()
                .filter(|a| is_reachable(&a.instance))
                .cloned()
                .collect(),
        });

        Some((pruned_graph, pruned_schedule))
    }
}

fn split_checked_batch_executable(
    batch_exec: &crate::cleanup::Executable,
    entries: &[DeclarationId],
    workers: usize,
) -> Option<Vec<crate::cleanup::Executable>> {
    let _split_timing = crate::timings::phase("test_prep_split");
    let index = BatchGraphIndex::build(
        &batch_exec.graph,
        Some(&batch_exec.schedule),
        &batch_exec.dyn_cleanups,
    );
    let results =
        crate::package_cache::parallel_map_ordered(entries, workers, |&decl| -> Result<_, ()> {
            let entry = iir::InstanceKey {
                declaration: decl,
                arguments: vec![].into(),
            };
            let (graph, schedule) = index.prune_for_entry(&entry).ok_or(())?;
            let schedule = schedule.ok_or(())?;
            #[cfg(debug_assertions)]
            {
                let mut fuel = 16_000_000usize;
                if graph.validate(&mut fuel).is_err() {
                    return Err(());
                }
            }
            Ok(crate::cleanup::Executable {
                entry,
                graph,
                schedule,
                dyn_cleanups: batch_exec.dyn_cleanups.clone(),
            })
        });
    results.ok()
}

fn split_unchecked_batch_graph(
    batch_graph: &iir::Package,
    entries: &[DeclarationId],
    workers: usize,
) -> Option<Vec<iir::Package>> {
    let index = BatchGraphIndex::build(batch_graph, None, &[]);
    let results =
        crate::package_cache::parallel_map_ordered(entries, workers, |&decl| -> Result<_, ()> {
            let entry = iir::InstanceKey {
                declaration: decl,
                arguments: vec![].into(),
            };
            let (graph, _) = index.prune_for_entry(&entry).ok_or(())?;
            #[cfg(debug_assertions)]
            {
                let mut fuel = 16_000_000usize;
                if graph.validate(&mut fuel).is_err() {
                    return Err(());
                }
            }
            Ok(graph)
        });
    results.ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn compile_test_source(source: &str) -> (Package, elaboration::program::Protocols) {
        let dir = std::env::temp_dir().join(format!(
            "luna-testing-unit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let entry = dir.join("unit.fl");
        std::fs::write(&entry, source).unwrap();
        let crate::cli::Command::Compile(options) = crate::cli::parse_options([
            std::ffi::OsString::from("--emit"),
            std::ffi::OsString::from("nir"),
            entry.into_os_string(),
        ])
        .unwrap() else {
            panic!("expected compile command");
        };
        let (artifact, protocols) =
            crate::frontend::compile_bound_with_resource_protocols(&options, None, None).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let crate::frontend::Artifact::Nir(package) = artifact else {
            panic!("expected NIR artifact");
        };
        (package, protocols)
    }

    #[test]
    fn batched_native_tests_preserve_isolation_and_prepared_catalog_parity() {
        let (mut package, _) = compile_test_source(
            r#"
            typealias bool = .bool'builtin;
            typealias void = .void'builtin;
            fn err_ok() -> !bool void {}
            fn err_fail() -> !bool void { error true }
            test pass_a {}
            test trap_b { assumes false; }
            test spin_c { while true {} }
            test pass_d {}
            "#,
        );
        for name in ["err_ok", "err_fail"] {
            let decl = package
                .functions
                .iter()
                .find(|f| f.name == name)
                .unwrap()
                .declaration;
            package.tests.push(decl);
        }

        let toolchain = crate::host::Toolchain::default();
        let emit_options = crate::host::HostEmitOptions::from_optimization(toolchain.optimization);
        let timeout = Duration::from_millis(120);

        let build_catalog = || {
            let borrowed = elaboration::materialization::BorrowedCatalog::new(&package);
            let mut budget = elaboration::ptc::Budget {
                steps: 100_000,
                ..Default::default()
            };
            borrowed.prepare(&mut budget).unwrap();
            borrowed.into_prepared()
        };

        let report_none_j1 = run_native_report_filtered_with_options_and_catalog(
            &package,
            0,
            100_000,
            None,
            &emit_options,
            None,
            &toolchain,
            timeout,
            false,
            1,
            None,
        )
        .unwrap();
        let report_cat_j4 = run_native_report_filtered_with_options_and_catalog(
            &package,
            0,
            100_000,
            None,
            &emit_options,
            None,
            &toolchain,
            timeout,
            false,
            4,
            Some(build_catalog()),
        )
        .unwrap();

        for report in [&report_none_j1, &report_cat_j4] {
            assert_eq!(report.results.len(), 6, "{report}");
            assert_eq!(report.failures(), 3, "{report}");
            assert!(report.results[0].failure.is_none(), "{report}");
            assert!(
                report.results[1]
                    .failure
                    .as_deref()
                    .unwrap()
                    .contains("native test failed"),
                "{report}"
            );
            assert!(
                report.results[2]
                    .failure
                    .as_deref()
                    .unwrap()
                    .contains("timed out"),
                "{report}"
            );
            assert!(report.results[3].failure.is_none(), "{report}");
            assert!(report.results[4].failure.is_none(), "{report}");
            let err_msg = report.results[5].failure.as_deref().unwrap();
            assert!(
                err_msg.contains("exit status: 104")
                    && err_msg.contains("(test-failure (reason error-result) (branch (error 0))"),
                "{err_msg}"
            );
        }
        assert_eq!(report_none_j1.to_string(), report_cat_j4.to_string());
    }

    #[test]
    fn host_ir_with_prepared_catalog_is_byte_identical() {
        let (package, _) = compile_test_source(
            r#"
            typealias bool = .bool'builtin;
            trait Duplicate {}
            trait Retire { fn drop(*self); }
            impl Duplicate for bool {}
            fn helper(x: bool) -> bool { not x }
            fn main() -> bool { helper(false) }
            "#,
        );
        let copy = package
            .traits
            .iter()
            .find(|t| t.name == "Duplicate")
            .unwrap()
            .declaration;
        let drop = package
            .traits
            .iter()
            .find(|t| t.name == "Retire")
            .unwrap()
            .declaration;
        let opts = crate::host::HostEmitOptions::default();

        let make_catalog = || {
            let borrowed = elaboration::materialization::BorrowedCatalog::new(&package);
            let mut budget = elaboration::ptc::Budget {
                steps: 100_000,
                ..Default::default()
            };
            borrowed.prepare(&mut budget).unwrap();
            borrowed.into_prepared()
        };

        let ir_plain = crate::host::llvm_ir_in_package_with_options(
            &package,
            0,
            "main",
            100_000,
            Some((copy, drop)),
            false,
            &opts,
        )
        .unwrap();
        let ir_cat = crate::host::llvm_ir_in_package_with_options_and_catalog(
            &package,
            0,
            "main",
            100_000,
            Some((copy, drop)),
            false,
            &opts,
            Some(make_catalog()),
        )
        .unwrap();
        assert_eq!(ir_plain, ir_cat);

        let discard_plain = crate::host::llvm_ir_discarding_result_with_options(
            &package,
            Some(0),
            "main",
            100_000,
            (copy, drop),
            false,
            &opts,
        )
        .unwrap();
        let discard_cat = crate::host::llvm_ir_discarding_result_with_options_and_catalog(
            &package,
            Some(0),
            "main",
            100_000,
            (copy, drop),
            false,
            &opts,
            Some(make_catalog()),
        )
        .unwrap();
        assert_eq!(discard_plain, discard_cat);
    }

    #[test]
    fn checked_batched_tests_share_materialization_and_isolate_cleanup_failures() {
        let (package, _) = compile_test_source(
            r#"
            typealias bool = .bool'builtin;
            typealias void = .void'builtin;
            trait Duplicate {}
            trait Retire { fn drop(*self); }
            impl Duplicate for bool {}
            struct Token { flag: bool }
            impl Retire for Token { fn drop(*self) {} }
            fn consume(t: Token) {}
            test checked_pass_a { let t = Token { flag: true }; consume(t); }
            test checked_pass_b { let t = Token { flag: false }; consume(t); }
            test checked_use_after_move { let t = Token { flag: true }; consume(t); consume(t); }
            "#,
        );
        let copy = package
            .traits
            .iter()
            .find(|t| t.name == "Duplicate")
            .unwrap()
            .declaration;
        let drop = package
            .traits
            .iter()
            .find(|t| t.name == "Retire")
            .unwrap()
            .declaration;
        let mut protocols = elaboration::program::Protocols::default();
        protocols.copy = Some(copy);
        protocols.drop = Some(drop);

        let toolchain = crate::host::Toolchain::default();
        let emit_options = crate::host::HostEmitOptions::from_optimization(toolchain.optimization);
        let timeout = Duration::from_millis(500);

        // 1. All-passing checked batch shares one materialization & cleanup pass.
        let report_pass = run_native_report_filtered_with_options_and_catalog(
            &package,
            0,
            100_000,
            Some(&protocols),
            &emit_options,
            Some("checked_pass_"),
            &toolchain,
            timeout,
            false,
            2,
            None,
        )
        .unwrap();
        assert_eq!(report_pass.results.len(), 2, "{report_pass}");
        assert_eq!(report_pass.failures(), 0, "{report_pass}");

        // 2. Mixed passing + resource-error test falls back cleanly to per-test prep.
        let report_mixed = run_native_report_filtered_with_options_and_catalog(
            &package,
            0,
            100_000,
            Some(&protocols),
            &emit_options,
            None,
            &toolchain,
            timeout,
            false,
            2,
            None,
        )
        .unwrap();
        assert_eq!(report_mixed.results.len(), 3, "{report_mixed}");
        assert_eq!(report_mixed.failures(), 1, "{report_mixed}");
        assert!(report_mixed.results[0].failure.is_none(), "{report_mixed}");
        assert!(report_mixed.results[1].failure.is_none(), "{report_mixed}");
        assert!(report_mixed.results[2].failure.is_some(), "{report_mixed}");
    }
}

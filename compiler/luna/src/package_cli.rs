//! Versioned process boundary for build tools supplying explicit source packages.
use crate::{
    cli::{self, Command, Emit, Options},
    frontend::Artifact,
    packages::SourcePackage,
};
use std::ffi::OsString;

struct ExpandedSysroot {
    packages: Vec<SourcePackage>,
    dependencies: Vec<resolve::DependencyEdge>,
    builtin: Option<u32>,
    builtin_implementation_packages: std::collections::BTreeSet<u64>,
    preludes: Vec<u32>,
    extra_config_files: Vec<std::path::PathBuf>,
    sysroot_bindings: Option<crate::protocols::type_constructors::SysrootBindings>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub packages: Vec<SourcePackage>,
    pub dependencies: Vec<(u32, String, u32)>,
    pub primary: u32,
    pub builtin: Option<u32>,
    pub builtin_implementation_packages: std::collections::BTreeSet<u32>,
    pub options: Options,
    pub action: Action,
    pub with_inputs: bool,
    /// Typed embedding input, included in the complete request cache key.
    /// None is unavailable; Some(empty) explicitly installs an empty snapshot.
    /// Process requests encode this with --package-metadata-v1.
    pub metadata: Option<Vec<crate::build_context::metadata::Input>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Compile,
    Build {
        output: crate::host::BinaryOutput,
        host_fma: Option<String>,
        host_sqrt: Option<String>,
        host_copysign: Option<String>,
        host_intrinsics: Vec<(nir::intrinsics::Operation, String)>,
        discard: bool,
        entry: String,
        fuel: u64,
        inline: bool,
        optimization: Option<crate::host::OptimizationLevel>,
        protocols: Option<(String, String)>,
    },
    EmitHost {
        assembly: bool,
        host_fma: Option<String>,
        host_sqrt: Option<String>,
        host_copysign: Option<String>,
        host_intrinsics: Vec<(nir::intrinsics::Operation, String)>,
        discard: bool,
        entry: String,
        fuel: u64,
        inline: bool,
        optimization: Option<crate::host::OptimizationLevel>,
        protocols: Option<(String, String)>,
    },
    Tests {
        host_fma: Option<String>,
        host_sqrt: Option<String>,
        host_copysign: Option<String>,
        host_intrinsics: Vec<(nir::intrinsics::Operation, String)>,
        timeout: std::time::Duration,
        optimization: Option<crate::host::OptimizationLevel>,
        native: bool,
        list_only: bool,
        filter: Option<String>,
        fuel: u64,
        inline: bool,
        protocols: Option<(String, String)>,
    },
    Invoke {
        definition_fuel: usize,
        protocols: Option<(String, String)>,
        entry: String,
        fuel: u64,
    },
    Instantiate {
        entry: String,
        fuel: u64,
    },
    Interpret {
        entry: String,
        fuel: u64,
        inline: bool,
        protocols: Option<(String, String)>,
    },
    AnalyzeTextRegions {
        entry: String,
        fuel: u64,
        inline: bool,
    },
    Analyze {
        entry: String,
        fuel: u64,
        copy: String,
        drop: Option<String>,
    },
}

fn take(args: &mut impl Iterator<Item = OsString>, what: &str) -> Result<OsString, String> {
    args.next()
        .ok_or_else(|| format!("missing {what} in --packages-v1 request"))
}

fn text(args: &mut impl Iterator<Item = OsString>, what: &str) -> Result<String, String> {
    take(args, what)?
        .into_string()
        .map_err(|_| format!("{what} must be UTF-8"))
}

fn number<T: std::str::FromStr>(
    args: &mut impl Iterator<Item = OsString>,
    what: &str,
) -> Result<T, String> {
    let value = text(args, what)?;
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("{what} must be an unsigned decimal integer"));
    }
    value.parse().map_err(|_| format!("{what} is out of range"))
}

pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Request, String> {
    let mut args = args.into_iter();
    let mut packages = Vec::new();
    let mut dependencies = Vec::new();
    let mut primary = None;
    let mut builtin = None;
    let mut builtin_implementation_packages = std::collections::BTreeSet::new();
    let mut forwarded = Vec::new();
    let mut with_inputs = false;
    let mut metadata = None;
    while let Some(argument) = args.next() {
        match argument.to_str() {
            Some("--package-metadata-v1") => {
                if metadata.is_some() {
                    return Err("--package-metadata-v1 supplied more than once".into());
                }
                metadata = Some(crate::build_context::metadata::wire::decode_hex(&text(
                    &mut args,
                    "metadata payload",
                )?)?);
            }
            Some("--with-inputs") => {
                if std::mem::replace(&mut with_inputs, true) {
                    return Err("--with-inputs supplied more than once".into());
                }
            }
            Some("--package") => packages.push(SourcePackage {
                resolution_id: number(&mut args, "package resolution ID")?,
                identity: number(&mut args, "package semantic identity")?,
                name: text(&mut args, "package name")?,
                entry: take(&mut args, "package entry path")?.into(),
            }),
            Some("--dependency") => dependencies.push((
                number(&mut args, "requesting package ID")?,
                text(&mut args, "dependency alias")?,
                number(&mut args, "providing package ID")?,
            )),
            Some("--primary") => {
                if primary
                    .replace(number(&mut args, "primary package ID")?)
                    .is_some()
                {
                    return Err("--primary supplied more than once".into());
                }
            }
            Some("--builtin-impl-package") => {
                let id = number(&mut args, "builtin implementation package ID")?;
                if !builtin_implementation_packages.insert(id) {
                    return Err("duplicate --builtin-impl-package".into());
                }
            }
            Some("--builtin") => {
                if builtin
                    .replace(number(&mut args, "builtin package ID")?)
                    .is_some()
                {
                    return Err("--builtin supplied more than once".into());
                }
            }
            Some(
                "--discard-result" | "--inline-functions" | "--no-cache" | "--test"
                | "--test-native" | "--list-tests",
            ) => forwarded.push(argument),
            Some(
                flag @ ("--build-target" | "--package-build-target" | "--package-build-feature"),
            ) => {
                let count = match flag {
                    "--build-target" => 3,
                    "--package-build-target" => 4,
                    _ => 2,
                };
                forwarded.push(argument);
                for _ in 0..count {
                    forwarded.push(take(&mut args, "build target value")?);
                }
            }
            Some(
                "--build"
                | "--cache-dir"
                | "-j"
                | "--jobs"
                | "--sysroot"
                | "--emit-llvm"
                | "--emit-asm"
                | "--emit-object"
                | "--emit-bitcode"
                | "--invoke-comptime"
                | "--instantiate"
                | "--interpret"
                | "--analyze-resources"
                | "--analyze-text-regions"
                | "--test-filter"
                | "--test-timeout-ms"
                | "--fuel"
                | "--dispatch-fuel"
                | "--definition-fuel"
                | "--build-feature"
                | "--target-cpu"
                | "--build-mode"
                | "--package-build-mode"
                | "--host-fma"
                | "--host-sqrt"
                | "--host-copysign"
                | "--host-intrinsic"
                | "--comptime-intrinsic"
                | "--opt-level"
                | "--copy-protocol"
                | "--drop-protocol"
                | "--emit"
                | "--output"
                | "--splice-protocol"
                | "--meta-list-type"
                | "--tuple-type"
                | "--array-type"
                | "--maybe-uninit-storage-type"
                | "--manually-drop-storage-type"
                | "--list-pattern-protocol"
                | "--comptime-list-pattern-protocol"
                | "--stable-list-pattern-protocol"
                | "--list-pattern-endless-protocol"
                | "--stable-list-pattern-endless-protocol"
                | "--range-full-type"
                | "--range-from-type"
                | "--range-to-type"
                | "--range-to-inclusive-type"
                | "--range-type"
                | "--range-inclusive-type"
                | "--range-end-type"
                | "--range-pattern-protocol"
                | "--stable-range-pattern-protocol"
                | "--concat-protocol"
                | "--comptime-concat-protocol"
                | "--concat-pattern-protocol"
                | "--stable-concat-pattern-protocol"
                | "--index-protocol"
                | "--index-mut-protocol"
                | "--space-apply-protocol"
                | "--comptime-index-protocol"
                | "--ord-protocol"
                | "--eq-protocol"
                | "--literal-into-protocol"
                | "--implies-protocol"
                | "--comptime-implies-protocol"
                | "--deref-protocol"
                | "--deref-mut-protocol"
                | "--reference-protocol"
                | "--implicit-passing-protocol"
                | "--call-context-type"
                | "--call-description-type"
                | "--source-span-type"
                | "--add-protocol"
                | "--sub-protocol"
                | "--mul-protocol"
                | "--div-protocol"
                | "--rem-protocol"
                | "--neg-protocol"
                | "--not-protocol"
                | "--add-assign-protocol"
                | "--sub-assign-protocol"
                | "--mul-assign-protocol"
                | "--div-assign-protocol"
                | "--rem-assign-protocol"
                | "--comptime-add-assign-protocol"
                | "--comptime-sub-assign-protocol"
                | "--comptime-mul-assign-protocol"
                | "--comptime-div-assign-protocol"
                | "--comptime-rem-assign-protocol"
                | "--comptime-add-protocol"
                | "--comptime-sub-protocol"
                | "--comptime-mul-protocol"
                | "--comptime-div-protocol"
                | "--comptime-rem-protocol"
                | "--comptime-neg-protocol"
                | "--comptime-not-protocol",
            ) => {
                let value = take(&mut args, "option value")?;
                forwarded.extend([argument, value]);
            }
            _ => {
                return Err(format!(
                    "unsupported --packages-v1 argument: {}",
                    argument.to_string_lossy()
                ));
            }
        }
    }
    let primary = primary.ok_or("--packages-v1 requires --primary")?;
    let entry = packages
        .iter()
        .find(|p| p.resolution_id == primary)
        .ok_or("primary source package is absent")?
        .entry
        .clone();
    // Parse ordinary compile options once, preserving their duplicate checks
    // and source selector grammar. Paths remain OS strings throughout.
    let mut ordinary = forwarded;
    ordinary.push("--".into());
    ordinary.push(entry.into_os_string());
    let (options, action) = match cli::parse_options(ordinary)? {
        Command::Compile(options) => (options, Action::Compile),
        Command::Invoke {
            definition_fuel,
            protocols,
            options,
            entry,
            fuel,
        } => (
            options,
            Action::Invoke {
                definition_fuel,
                entry,
                fuel,
                protocols,
            },
        ),
        Command::Instantiate {
            options,
            entry,
            fuel,
        } => (options, Action::Instantiate { entry, fuel }),
        Command::Host {
            host_fma,
            host_sqrt,
            host_copysign,
            host_intrinsics,
            options,
            entry,
            fuel,
            output_kind:
                output_kind @ (crate::cli::HostOutput::Llvm | crate::cli::HostOutput::Assembly),
            discard_result,
            inline_functions,
            optimization,
            protocols,
        } => (
            options,
            Action::EmitHost {
                assembly: output_kind == crate::cli::HostOutput::Assembly,
                host_fma,
                host_sqrt,
                host_copysign,
                host_intrinsics,
                discard: discard_result,
                entry,
                fuel,
                inline: inline_functions,
                optimization,
                protocols,
            },
        ),
        Command::Host {
            host_fma,
            host_sqrt,
            host_copysign,
            host_intrinsics,
            options,
            entry,
            fuel,
            output_kind,
            discard_result,
            inline_functions,
            optimization,
            protocols,
        } => (
            options,
            Action::Build {
                output: match output_kind {
                    crate::cli::HostOutput::Object => crate::host::BinaryOutput::Object,
                    crate::cli::HostOutput::Bitcode => crate::host::BinaryOutput::Bitcode,
                    _ => crate::host::BinaryOutput::Executable,
                },
                host_fma,
                host_sqrt,
                host_copysign,
                host_intrinsics,
                discard: discard_result,
                entry,
                fuel,
                inline: inline_functions,
                optimization,
                protocols,
            },
        ),
        Command::Test {
            host_fma,
            host_sqrt,
            host_copysign,
            host_intrinsics,
            timeout,
            optimization,
            native,
            list_only,
            filter,
            options,
            inline_functions,
            protocols,
            fuel,
        } => (
            options,
            Action::Tests {
                host_fma,
                host_sqrt,
                host_copysign,
                host_intrinsics,
                timeout,
                optimization,
                native,
                list_only,
                filter,
                fuel,
                inline: inline_functions,
                protocols,
            },
        ),
        Command::Interpret {
            options,
            entry,
            fuel,
            inline_functions,
            protocols,
        } => (
            options,
            Action::Interpret {
                entry,
                fuel,
                inline: inline_functions,
                protocols,
            },
        ),
        Command::AnalyzeTextRegions {
            options,
            entry,
            fuel,
            inline_functions,
        } => (
            options,
            Action::AnalyzeTextRegions {
                entry,
                fuel,
                inline: inline_functions,
            },
        ),
        Command::AnalyzeResources {
            options,
            entry,
            fuel,
            copy_protocol,
            drop_protocol,
        } => (
            options,
            Action::Analyze {
                entry,
                fuel,
                copy: copy_protocol,
                drop: drop_protocol,
            },
        ),
        _ => return Err("--packages-v1 requires a compilation action".into()),
    };
    if with_inputs && matches!(action, Action::Build { .. }) {
        return Err("--with-inputs cannot wrap a native binary artifact; use --emit-llvm for an observed text artifact".into());
    }
    if options.emit == Emit::Ast {
        return Err("--packages-v1 supports --emit hir, nir or attributes".into());
    }
    Ok(Request {
        packages,
        dependencies,
        primary,
        builtin,
        builtin_implementation_packages,
        options,
        action,
        with_inputs,
        metadata,
    })
}

impl Request {
    /// Execute the selected action using the semantic identity, never the
    /// request-local resolution ID or an assumed primary identity of zero.
    pub fn run(&self) -> Result<String, String> {
        if matches!(self.action, Action::Build { .. }) {
            return Err("native build returns bytes; use Request::build".into());
        }
        let mut inputs = crate::packages::CompilationInputs::default();
        let mut structural_fuel = match self.action {
            Action::Invoke {
                definition_fuel, ..
            } => definition_fuel,
            _ => 1_000_000,
        };
        let mut invocation = match &self.action {
            Action::Invoke { entry, fuel, .. } => Some(crate::packages::BuilderInvocation {
                entry,
                structural_fuel: &mut structural_fuel,
                invocation_fuel: *fuel,
                value: None,
            }),
            _ => None,
        };
        let (artifact, bindings, prepared_catalog) = self
            .compile_observed_with_invocation_and_catalog(
                if self.with_inputs {
                    Some(&mut inputs)
                } else {
                    None
                },
                invocation.as_mut(),
            )?;
        let identity = self
            .packages
            .iter()
            .find(|p| p.resolution_id == self.primary)
            .ok_or("primary source package is absent")?
            .identity;
        let single_shot = self.options.incremental.single_shot;
        let result = if let Some(invocation) = invocation {
            let value = invocation
                .value
                .ok_or("comptime invocation requires NIR")?
                .to_string();
            if single_shot {
                std::mem::forget((artifact, prepared_catalog));
            }
            value
        } else {
            self.action.run_with_jobs_and_catalog_and_cpu(
                artifact,
                &bindings,
                identity,
                self.options.incremental.effective_jobs(),
                prepared_catalog,
                single_shot,
                self.options.build_targets.target_cpu.as_deref(),
            )?
        };
        if single_shot {
            std::mem::forget(bindings);
        }
        let result = if self.with_inputs && matches!(self.action, Action::EmitHost { .. }) {
            let kind = if matches!(self.action, Action::EmitHost { assembly: true, .. }) {
                "host-assembly"
            } else {
                "llvm-ir"
            };
            format!("({kind} {})", nir::program::Literal::String(result))
        } else {
            result
        };
        Ok(if self.with_inputs {
            format!("(compilation-result (version 1) (result {result}) {inputs})")
        } else {
            result
        })
    }

    /// Produce executable, object, or LLVM bitcode bytes without publishing them. All package
    /// sources are checked against the requested output during compilation.
    pub fn build(&self) -> Result<Vec<u8>, String> {
        let Action::Build {
            output,
            host_fma: _,
            host_sqrt: _,
            host_copysign: _,
            host_intrinsics: _,
            discard,
            entry,
            fuel,
            inline,
            optimization,
            protocols,
        } = &self.action
        else {
            return Err("Request::build requires a native build action".into());
        };
        if self.with_inputs {
            return Err("--with-inputs cannot wrap a native binary artifact".into());
        }
        let (artifact, bindings, prepared_catalog) = self.compile_bound_with_catalog()?;
        let Artifact::Nir(package) = artifact else {
            return Err("action requires NIR".into());
        };
        let identity = self
            .packages
            .iter()
            .find(|p| p.resolution_id == self.primary)
            .ok_or("primary source package is absent")?
            .identity;
        let ir = Action::emit_raw_host_llvm_with_catalog(
            &package,
            identity,
            &bindings,
            *discard,
            entry,
            *fuel,
            *inline,
            protocols,
            *optimization,
            prepared_catalog,
        )?;
        let single_shot = self.options.incremental.single_shot;
        if single_shot {
            std::mem::forget((package, bindings));
        }
        let mut toolchain = crate::host::Toolchain {
            optimization: optimization.unwrap_or_default(),
            ..Default::default()
        };
        if let Some(cpu) = &self.options.build_targets.target_cpu {
            toolchain.target_cpu = Some(cpu.clone());
        }
        let bytes = cached_host_binary(&ir, &toolchain, *output, &self.options.incremental);
        if single_shot {
            std::mem::forget(ir);
        }
        bytes
    }

    pub fn compile(&self) -> Result<Artifact, String> {
        self.compile_bound().map(|(artifact, _)| artifact)
    }

    /// Type-check through NIR and run flow and Copy/Drop resource verification across
    /// all primary-package runtime functions when Copy and Drop protocols are bound.
    pub fn check(&self) -> Result<(), String> {
        if self.options.emit == Emit::Nir {
            return self.check_via_incremental();
        }
        let (artifact, protocols) = self.compile_bound()?;
        let Artifact::Nir(package) = artifact else {
            return Ok(());
        };
        let primary_identity = self
            .packages
            .iter()
            .find(|package| package.resolution_id == self.primary)
            .ok_or("primary source package is absent")?
            .identity;
        let jobs = crate::package_cache::resolve_jobs(self.options.incremental.jobs);
        crate::frontend::check_nir_package_owned(package, &protocols, primary_identity, jobs)
    }

    fn check_via_incremental(&self) -> Result<(), String> {
        let expanded = self.expand_with_sysroot()?;
        let options = &self.options;
        options.build_modes.validate_stage(options.emit)?;
        options.build_targets.validate_stage(options.emit)?;
        let (copy, drop) = match &self.action {
            Action::Tests {
                protocols: Some((copy, drop)),
                ..
            }
            | Action::Build {
                protocols: Some((copy, drop)),
                ..
            }
            | Action::EmitHost {
                protocols: Some((copy, drop)),
                ..
            }
            | Action::Invoke {
                protocols: Some((copy, drop)),
                ..
            }
            | Action::Interpret {
                protocols: Some((copy, drop)),
                ..
            } => (Some(copy.as_str()), Some(drop.as_str())),
            Action::Analyze { copy, drop, .. } => (Some(copy.as_str()), drop.as_deref()),
            _ => (None, None),
        };
        let target = self.semantic_target()?;
        let primary_identity = expanded
            .packages
            .iter()
            .find(|package| package.resolution_id == self.primary)
            .ok_or("primary source package is absent")?
            .identity;
        let configured = options.build_modes.bind(
            expanded.packages.iter().map(|package| package.identity),
            primary_identity,
            &Default::default(),
        )?;
        let mut configured = options.build_targets.bind(
            expanded.packages.iter().map(|package| package.identity),
            primary_identity,
            &configured,
        )?;
        let all_ids: Vec<u64> = expanded
            .packages
            .iter()
            .map(|package| package.identity)
            .collect();
        let include_primary_and_deps = self.options.sysroot.is_some()
            || matches!(
                &self.action,
                Action::Build { .. } | Action::EmitHost { .. } | Action::Tests { native: true, .. }
            );
        crate::build_context::TargetOptions::fill_default_host_targets(
            &mut configured,
            expanded.builtin_implementation_packages.iter().copied(),
            all_ids,
            primary_identity,
            include_primary_and_deps,
            target,
        );
        configured
            .builtin_implementation_packages
            .extend(expanded.builtin_implementation_packages.iter().copied());
        if let Some(inputs) = &self.metadata {
            let mut fuel = 100_000usize
                .checked_sub(inputs.len())
                .ok_or("package metadata input budget exceeded")?;
            for input in inputs {
                fuel = fuel
                    .checked_sub(input.fields.len())
                    .ok_or("package metadata input budget exceeded")?;
                for (name, entry) in &input.fields {
                    fuel = fuel
                        .checked_sub(name.len())
                        .ok_or("package metadata input budget exceeded")?;
                    for term in [entry.ty(), entry.value()] {
                        nir::type_computations::charge_term(term, &mut fuel)
                            .map_err(|_| "package metadata input budget exceeded")?;
                    }
                }
            }
            crate::build_context::metadata::Snapshot::new(
                crate::build_context::metadata::VERSION,
                &expanded.packages,
                &expanded.dependencies,
                inputs.clone(),
                &mut fuel,
            )
            .map_err(|error| error.to_string())?
            .configure(&mut configured);
        }
        let base_selectors = crate::protocols::type_constructors::Selectors {
            dispatch_fuel: self.options.dispatch_fuel,
            comptime_intrinsics: &options.comptime_intrinsics,
            copy,
            drop,
            splice: options.splice_protocol.as_deref(),
            meta_list: options.meta_list_type.as_deref(),
            tuple: options.tuple_type.as_deref(),
            array: options.array_type.as_deref(),
            maybe_uninit_storage: options.maybe_uninit_storage_type.as_deref(),
            manually_drop_storage: options.manually_drop_storage_type.as_deref(),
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
            deref: options.deref_protocol.as_deref(),
            deref_mut: options.deref_mut_protocol.as_deref(),
            reference: options.reference_protocol.as_deref(),
            as_cell: None,
            implicit_passing: options.implicit_passing_protocol.as_deref(),
            call_context: options.call_context_type.as_deref(),
            call_description: options.call_description_type.as_deref(),
            source_span: options.source_span_type.as_deref(),
            arithmetic: std::array::from_fn(|i| options.arithmetic_protocols[i].as_deref()),
            compound_arithmetic: std::array::from_fn(|i| {
                options.compound_arithmetic_protocols[i].as_deref()
            }),
            comptime_compound_arithmetic: std::array::from_fn(|i| {
                options.comptime_compound_arithmetic_protocols[i].as_deref()
            }),
            comptime_arithmetic: std::array::from_fn(|i| {
                options.comptime_arithmetic_protocols[i].as_deref()
            }),
            ..Default::default()
        };
        if let Some(defaults) = &expanded.sysroot_bindings {
            let host_intrinsics = defaults.merged_host_intrinsics(base_selectors, &configured);
            let comptime_intrinsics =
                defaults.merged_comptime_intrinsics(base_selectors, &configured);
            let full_selectors = defaults.apply(
                crate::protocols::type_constructors::Selectors {
                    host_intrinsics: &host_intrinsics,
                    comptime_intrinsics: &comptime_intrinsics,
                    ..base_selectors
                },
                &configured,
            );
            crate::packages::check_packages_with_incremental(
                &expanded.packages,
                &expanded.dependencies,
                self.primary,
                expanded.builtin,
                options.output.as_deref(),
                &configured,
                full_selectors,
                Some(full_selectors),
                target,
                &expanded.preludes,
                &self.options.incremental,
                &expanded.extra_config_files,
            )
        } else {
            crate::packages::check_for_target_with_incremental(
                &expanded.packages,
                &expanded.dependencies,
                self.primary,
                expanded.builtin,
                options.output.as_deref(),
                &configured,
                base_selectors,
                target,
                &self.options.incremental,
            )
        }
    }

    fn compile_bound(&self) -> Result<(Artifact, elaboration::program::Protocols), String> {
        self.compile_observed(None)
    }

    fn compile_bound_with_catalog(
        &self,
    ) -> Result<
        (
            Artifact,
            elaboration::program::Protocols,
            Option<elaboration::materialization::PreparedCatalog>,
        ),
        String,
    > {
        self.compile_observed_with_invocation_and_catalog(None, None)
    }

    pub(crate) fn semantic_target(&self) -> Result<Option<nir::target::TargetData>, String> {
        let primary = self
            .packages
            .iter()
            .find(|package| package.resolution_id == self.primary)
            .ok_or("primary source package is absent")?
            .identity;
        if let Some(configured) = self.options.build_targets.resolve_layout(primary, None)? {
            return Ok(Some(configured));
        }
        let target = if matches!(&self.action, Action::Build { .. } | Action::EmitHost { .. }) {
            Some(
                crate::host::Toolchain::default()
                    .target_layout()?
                    .semantic_target()?,
            )
        } else if matches!(&self.action, Action::Tests { native: true, .. }) {
            crate::frontend::native_test_target()
        } else if self.options.sysroot.is_some() {
            nir::target::TargetData::new(usize::BITS).ok()
        } else {
            None
        };
        Ok(target)
    }

    fn expand_with_sysroot(&self) -> Result<ExpandedSysroot, String> {
        let mut packages = self.packages.clone();
        let mut dependencies = self
            .dependencies
            .iter()
            .map(|(requester, alias, provider)| resolve::DependencyEdge {
                requester: *requester,
                alias: alias.clone(),
                provider: *provider,
            })
            .collect::<Vec<_>>();
        let mut builtin = self.builtin;
        let mut builtin_implementation_packages = std::collections::BTreeSet::new();
        for id in &self.builtin_implementation_packages {
            let package = packages
                .iter()
                .find(|package| package.resolution_id == *id)
                .ok_or_else(|| format!("builtin implementation package {id} is absent"))?;
            builtin_implementation_packages.insert(package.identity);
        }
        let Some(root) = &self.options.sysroot else {
            return Ok(ExpandedSysroot {
                packages,
                dependencies,
                builtin,
                builtin_implementation_packages,
                preludes: Vec::new(),
                extra_config_files: Vec::new(),
                sysroot_bindings: None,
            });
        };
        if !intrinsic::sysroot::Sysroot::is_valid_minimal_dir(root) {
            return Err(format!(
                "invalid sysroot '{}': expected a directory containing builtin/",
                root.display()
            ));
        }
        let mut next_res_id = packages
            .iter()
            .map(|p| p.resolution_id)
            .max()
            .map_or(0, |id| id + 1);
        let mut next_identity = packages
            .iter()
            .map(|p| p.identity)
            .max()
            .map_or(1, |id| id + 1);
        let mut sysroot_entries: Vec<(u32, String)> = Vec::new();
        for name in ["builtin", "std", "meta", "build", "attrs", "verification"] {
            if let Some(existing) = packages.iter().find(|p| p.name == name) {
                let res_id = existing.resolution_id;
                let ident = existing.identity;
                if name == "builtin" && builtin.is_none() {
                    builtin = Some(res_id);
                }
                builtin_implementation_packages.insert(ident);
                sysroot_entries.push((res_id, name.to_string()));
                continue;
            }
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
            let res_id = next_res_id;
            next_res_id += 1;
            let identity = next_identity;
            next_identity += 1;
            if name == "builtin" && builtin.is_none() {
                builtin = Some(res_id);
            }
            builtin_implementation_packages.insert(identity);
            sysroot_entries.push((res_id, name.to_string()));
            packages.push(SourcePackage {
                resolution_id: res_id,
                identity,
                name: name.into(),
                entry,
            });
        }
        let existing_edges: std::collections::BTreeSet<(u32, String)> = dependencies
            .iter()
            .map(|edge| (edge.requester, edge.alias.clone()))
            .collect();
        for requester in &packages {
            for (provider_id, provider_name) in &sysroot_entries {
                if requester.resolution_id != *provider_id
                    && crate::frontend::sysroot_package_may_depend_on(
                        &requester.name,
                        provider_name,
                    )
                    && !existing_edges.contains(&(requester.resolution_id, provider_name.clone()))
                {
                    dependencies.push(resolve::DependencyEdge {
                        requester: requester.resolution_id,
                        alias: provider_name.clone(),
                        provider: *provider_id,
                    });
                }
            }
        }
        let preludes = sysroot_entries
            .iter()
            .filter(|(_, name)| name != "std")
            .map(|(res_id, _)| *res_id)
            .collect();
        let config_path = root.join("language-items.conf");
        crate::packages::protect_source_output(&config_path, self.options.output.as_deref())?;
        let sysroot_bindings = crate::protocols::type_constructors::SysrootBindings::load(root)?;
        Ok(ExpandedSysroot {
            packages,
            dependencies,
            builtin,
            builtin_implementation_packages,
            preludes,
            extra_config_files: vec![config_path],
            sysroot_bindings: Some(sysroot_bindings),
        })
    }

    pub(crate) fn compile_observed(
        &self,
        inputs: Option<&mut crate::packages::CompilationInputs>,
    ) -> Result<(Artifact, elaboration::program::Protocols), String> {
        self.compile_observed_with_invocation_and_catalog(inputs, None)
            .map(|(artifact, bindings, _)| (artifact, bindings))
    }

    fn compile_observed_with_invocation_and_catalog(
        &self,
        inputs: Option<&mut crate::packages::CompilationInputs>,
        invocation: Option<&mut crate::packages::BuilderInvocation<'_>>,
    ) -> Result<
        (
            Artifact,
            elaboration::program::Protocols,
            Option<elaboration::materialization::PreparedCatalog>,
        ),
        String,
    > {
        let expanded = self.expand_with_sysroot()?;
        let options = &self.options;
        options.build_modes.validate_stage(options.emit)?;
        options.build_targets.validate_stage(options.emit)?;
        let (copy, drop) = match &self.action {
            Action::Tests {
                protocols: Some((copy, drop)),
                ..
            }
            | Action::Build {
                protocols: Some((copy, drop)),
                ..
            }
            | Action::EmitHost {
                protocols: Some((copy, drop)),
                ..
            }
            | Action::Invoke {
                protocols: Some((copy, drop)),
                ..
            }
            | Action::Interpret {
                protocols: Some((copy, drop)),
                ..
            } => (Some(copy.as_str()), Some(drop.as_str())),
            Action::Analyze { copy, drop, .. } => (Some(copy.as_str()), drop.as_deref()),
            _ => (None, None),
        };
        let target = self.semantic_target()?;
        let primary_identity = expanded
            .packages
            .iter()
            .find(|package| package.resolution_id == self.primary)
            .ok_or("primary source package is absent")?
            .identity;
        let configured = options.build_modes.bind(
            expanded.packages.iter().map(|package| package.identity),
            primary_identity,
            &Default::default(),
        )?;
        let mut configured = options.build_targets.bind(
            expanded.packages.iter().map(|package| package.identity),
            primary_identity,
            &configured,
        )?;
        let all_ids: Vec<u64> = expanded
            .packages
            .iter()
            .map(|package| package.identity)
            .collect();
        let include_primary_and_deps = self.options.sysroot.is_some()
            || matches!(
                &self.action,
                Action::Build { .. } | Action::EmitHost { .. } | Action::Tests { native: true, .. }
            );
        crate::build_context::TargetOptions::fill_default_host_targets(
            &mut configured,
            expanded.builtin_implementation_packages.iter().copied(),
            all_ids,
            primary_identity,
            include_primary_and_deps,
            target,
        );
        configured
            .builtin_implementation_packages
            .extend(expanded.builtin_implementation_packages.iter().copied());
        if let Some(inputs) = &self.metadata {
            if options.emit != Emit::Nir {
                return Err("package metadata requires --emit nir".into());
            }
            // Charge descriptor copies before cloning input into the snapshot.
            // The same budget covers graph validation and field installation.
            let mut fuel = 100_000usize
                .checked_sub(inputs.len())
                .ok_or("package metadata input budget exceeded")?;
            for input in inputs {
                fuel = fuel
                    .checked_sub(input.fields.len())
                    .ok_or("package metadata input budget exceeded")?;
                for (name, entry) in &input.fields {
                    fuel = fuel
                        .checked_sub(name.len())
                        .ok_or("package metadata input budget exceeded")?;
                    for term in [entry.ty(), entry.value()] {
                        nir::type_computations::charge_term(term, &mut fuel)
                            .map_err(|_| "package metadata input budget exceeded")?;
                    }
                }
            }
            crate::build_context::metadata::Snapshot::new(
                crate::build_context::metadata::VERSION,
                &expanded.packages,
                &expanded.dependencies,
                inputs.clone(),
                &mut fuel,
            )
            .map_err(|error| error.to_string())?
            .configure(&mut configured);
        }
        let reachable_upstream_only = inputs.is_none()
            && invocation.is_none()
            && options.emit == Emit::Nir
            && matches!(
                &self.action,
                Action::Build { .. }
                    | Action::EmitHost { .. }
                    | Action::Instantiate { .. }
                    | Action::Tests { native: true, .. }
                    | Action::Tests {
                        list_only: true,
                        ..
                    }
            );
        let base_selectors = crate::protocols::type_constructors::Selectors {
            dispatch_fuel: self.options.dispatch_fuel,
            comptime_intrinsics: &options.comptime_intrinsics,
            host_fma: match &self.action {
                Action::Build { host_fma, .. }
                | Action::EmitHost { host_fma, .. }
                | Action::Tests { host_fma, .. } => host_fma.as_deref(),
                _ => None,
            },
            host_sqrt: match &self.action {
                Action::Build { host_sqrt, .. }
                | Action::EmitHost { host_sqrt, .. }
                | Action::Tests { host_sqrt, .. } => host_sqrt.as_deref(),
                _ => None,
            },
            host_copysign: match &self.action {
                Action::Build { host_copysign, .. }
                | Action::EmitHost { host_copysign, .. }
                | Action::Tests { host_copysign, .. } => host_copysign.as_deref(),
                _ => None,
            },
            host_intrinsics: match &self.action {
                Action::Build {
                    host_intrinsics, ..
                }
                | Action::EmitHost {
                    host_intrinsics, ..
                }
                | Action::Tests {
                    host_intrinsics, ..
                } => host_intrinsics,
                _ => &[],
            },
            copy,
            drop,
            splice: options.splice_protocol.as_deref(),
            meta_list: options.meta_list_type.as_deref(),
            tuple: options.tuple_type.as_deref(),
            array: options.array_type.as_deref(),
            maybe_uninit_storage: options.maybe_uninit_storage_type.as_deref(),
            manually_drop_storage: options.manually_drop_storage_type.as_deref(),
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
            deref: options.deref_protocol.as_deref(),
            deref_mut: options.deref_mut_protocol.as_deref(),
            reference: options.reference_protocol.as_deref(),
            as_cell: None,
            implicit_passing: options.implicit_passing_protocol.as_deref(),
            call_context: options.call_context_type.as_deref(),
            call_description: options.call_description_type.as_deref(),
            source_span: options.source_span_type.as_deref(),
            arithmetic: std::array::from_fn(|i| options.arithmetic_protocols[i].as_deref()),
            compound_arithmetic: std::array::from_fn(|i| {
                options.compound_arithmetic_protocols[i].as_deref()
            }),
            comptime_compound_arithmetic: std::array::from_fn(|i| {
                options.comptime_compound_arithmetic_protocols[i].as_deref()
            }),
            comptime_arithmetic: std::array::from_fn(|i| {
                options.comptime_arithmetic_protocols[i].as_deref()
            }),
            ..Default::default()
        };
        if let Some(defaults) = &expanded.sysroot_bindings {
            let host_intrinsics = defaults.merged_host_intrinsics(base_selectors, &configured);
            let comptime_intrinsics =
                defaults.merged_comptime_intrinsics(base_selectors, &configured);
            let full_selectors = defaults.apply(
                crate::protocols::type_constructors::Selectors {
                    host_intrinsics: &host_intrinsics,
                    comptime_intrinsics: &comptime_intrinsics,
                    ..base_selectors
                },
                &configured,
            );
            crate::packages::compile_observed_with_preludes_and_macro_selectors_and_incremental_with_catalog(
                &expanded.packages,
                &expanded.dependencies,
                self.primary,
                expanded.builtin,
                options.emit,
                options.output.as_deref(),
                &configured,
                full_selectors,
                Some(full_selectors),
                inputs,
                target,
                &expanded.preludes,
                invocation,
                &self.options.incremental,
                &expanded.extra_config_files,
                reachable_upstream_only,
            )
        } else {
            crate::packages::compile_observed_for_target_with_incremental_and_catalog(
                &expanded.packages,
                &expanded.dependencies,
                self.primary,
                expanded.builtin,
                options.emit,
                options.output.as_deref(),
                &configured,
                base_selectors,
                inputs,
                target,
                invocation,
                &self.options.incremental,
                reachable_upstream_only,
            )
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    #[test]
    fn package_entry_os_paths_are_not_lossily_decoded() {
        let entry = OsString::from_vec(b"--source-\xff.fl".to_vec());
        let args = ["--package", "1", "18446744073709551615", "app"]
            .into_iter()
            .map(OsString::from)
            .chain([entry.clone()])
            .chain(
                ["--primary", "1", "--emit", "nir"]
                    .into_iter()
                    .map(OsString::from),
            );
        let request = parse(args).unwrap();
        assert_eq!(request.packages[0].identity, u64::MAX);
        assert_eq!(request.packages[0].entry.as_os_str(), entry.as_os_str());
        assert_eq!(request.options.input.as_os_str(), entry.as_os_str());
    }

    #[test]
    fn explicit_build_target_skips_redundant_toolchain_probe_in_semantic_target() {
        let args = [
            "--package",
            "1",
            "100",
            "app",
            "app.fl",
            "--primary",
            "1",
            "--build",
            "main",
            "--output",
            "app.bin",
            "--build-target",
            "x86_64",
            "linux",
            "32",
        ]
        .into_iter()
        .map(OsString::from);
        let request = parse(args).unwrap();
        assert_eq!(
            request.semantic_target().unwrap(),
            Some(nir::target::TargetData::new(32).unwrap())
        );
    }

    #[test]
    fn native_binary_cache_round_trip_key_sensitivity_and_clean() {
        let base_tc = crate::host::Toolchain {
            optimization: crate::host::OptimizationLevel::O0,
            llvm_config: "llvm-config-21".into(),
            linker: "cc".into(),
            target_triple: None,
            target_cpu: None,
            target_attrs: None,
        };
        let k_exe_o0 = compute_native_binary_cache_key(
            "ir-a",
            &base_tc,
            crate::host::BinaryOutput::Executable,
        );
        let k_ir_b = compute_native_binary_cache_key(
            "ir-b",
            &base_tc,
            crate::host::BinaryOutput::Executable,
        );
        let k_obj =
            compute_native_binary_cache_key("ir-a", &base_tc, crate::host::BinaryOutput::Object);
        let k_bc =
            compute_native_binary_cache_key("ir-a", &base_tc, crate::host::BinaryOutput::Bitcode);
        let mut o2_tc = base_tc.clone();
        o2_tc.optimization = crate::host::OptimizationLevel::O2;
        let k_o2 =
            compute_native_binary_cache_key("ir-a", &o2_tc, crate::host::BinaryOutput::Executable);
        let mut triple_tc = base_tc.clone();
        triple_tc.target_triple = Some("aarch64-unknown-linux-gnu".into());
        let k_triple = compute_native_binary_cache_key(
            "ir-a",
            &triple_tc,
            crate::host::BinaryOutput::Executable,
        );
        let k_lld_off = compute_native_binary_cache_key_with_env(
            "ir-a",
            &base_tc,
            crate::host::BinaryOutput::Executable,
            None,
        );
        let k_lld_disabled = compute_native_binary_cache_key_with_env(
            "ir-a",
            &base_tc,
            crate::host::BinaryOutput::Executable,
            Some(std::ffi::OsStr::new("1")),
        );
        assert_ne!(k_lld_off, k_lld_disabled);
        for other in [k_ir_b, k_obj, k_bc, k_o2, k_triple] {
            assert_ne!(k_exe_o0, other);
        }

        let dir =
            std::env::temp_dir().join(format!("luna-native-bin-cache-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let payload = b"\x7fELFfake-native-binary-payload";
        assert!(load_native_binary_cache(&dir, &k_exe_o0).is_none());
        store_native_binary_cache(&dir, &k_exe_o0, payload).unwrap();
        let path = native_binary_cache_path(&dir, &k_exe_o0);
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("flbin"));
        assert_eq!(
            load_native_binary_cache(&dir, &k_exe_o0).as_deref(),
            Some(payload.as_slice())
        );
        assert!(load_native_binary_cache(&dir, &k_ir_b).is_none());

        // Corrupt a payload byte and confirm checksum validation rejects it.
        let path = native_binary_cache_path(&dir, &k_exe_o0);
        let mut raw = std::fs::read(&path).unwrap();
        *raw.last_mut().unwrap() ^= 0xff;
        std::fs::write(&path, &raw).unwrap();
        assert!(load_native_binary_cache(&dir, &k_exe_o0).is_none());

        // Confirm `luna clean` removes the cached native binary artifact cleanly.
        let report = crate::package_cache::clean_cache(Some(&dir)).unwrap();
        assert_eq!(report.removed_files, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

impl Action {
    #[allow(clippy::too_many_arguments)]
    fn emit_raw_host_llvm_with_catalog(
        package: &nir::program::Package,
        identity: u64,
        bindings: &elaboration::program::Protocols,
        discard: bool,
        entry: &str,
        fuel: u64,
        inline: bool,
        protocols: &Option<(String, String)>,
        optimization: Option<crate::host::OptimizationLevel>,
        prepared_catalog: Option<elaboration::materialization::PreparedCatalog>,
    ) -> Result<String, String> {
        let selected = if protocols.is_some() || bindings.copy.is_some() || bindings.drop.is_some()
        {
            Some((
                bindings.copy.ok_or("host Copy binding is missing")?,
                bindings.drop.ok_or("host Drop binding is missing")?,
            ))
        } else {
            None
        };
        let emit_options = crate::host::HostEmitOptions {
            optimization: optimization.unwrap_or_default(),
            build_modes: bindings.build_modes.clone(),
            source_locator: bindings.source_locator.clone(),
        };
        if discard {
            crate::host::llvm_ir_discarding_result_with_options_and_catalog(
                package,
                Some(identity),
                entry,
                fuel,
                selected.ok_or("discard result requires Copy/Drop bindings")?,
                inline,
                &emit_options,
                prepared_catalog,
            )
        } else {
            crate::host::llvm_ir_in_package_with_options_and_catalog(
                package,
                identity,
                entry,
                fuel,
                selected,
                inline,
                &emit_options,
                prepared_catalog,
            )
        }
    }

    /// Apply an action to checked IR and its resolved language-item bindings.
    /// Names are used only by frontend selectors, never re-resolved in NIR.
    pub fn run(
        &self,
        artifact: Artifact,
        bindings: &elaboration::program::Protocols,
        identity: u64,
    ) -> Result<String, String> {
        self.run_with_jobs(
            artifact,
            bindings,
            identity,
            crate::package_cache::resolve_jobs(None),
        )
    }

    pub fn run_with_jobs(
        &self,
        artifact: Artifact,
        bindings: &elaboration::program::Protocols,
        identity: u64,
        jobs: usize,
    ) -> Result<String, String> {
        self.run_with_jobs_and_catalog(artifact, bindings, identity, jobs, None, false)
    }

    pub fn run_with_jobs_and_catalog(
        &self,
        artifact: Artifact,
        bindings: &elaboration::program::Protocols,
        identity: u64,
        jobs: usize,
        prepared_catalog: Option<elaboration::materialization::PreparedCatalog>,
        single_shot: bool,
    ) -> Result<String, String> {
        self.run_with_jobs_and_catalog_and_cpu(
            artifact,
            bindings,
            identity,
            jobs,
            prepared_catalog,
            single_shot,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_with_jobs_and_catalog_and_cpu(
        &self,
        artifact: Artifact,
        bindings: &elaboration::program::Protocols,
        identity: u64,
        jobs: usize,
        prepared_catalog: Option<elaboration::materialization::PreparedCatalog>,
        single_shot: bool,
        target_cpu: Option<&str>,
    ) -> Result<String, String> {
        if *self == Action::Compile {
            let out = artifact.to_string();
            if single_shot {
                std::mem::forget((artifact, prepared_catalog));
            }
            return Ok(out);
        }
        let Artifact::Nir(mut package) = artifact else {
            return Err("action requires NIR".into());
        };
        match self {
            Action::Compile => unreachable!(),
            Action::Build { .. } => Err("native build returns bytes; use Request::build".into()),
            Action::EmitHost {
                assembly,
                host_fma: _,
                host_sqrt: _,
                host_copysign: _,
                host_intrinsics: _,
                discard,
                entry,
                fuel,
                inline,
                optimization,
                protocols,
            } => {
                let ir = Self::emit_raw_host_llvm_with_catalog(
                    &package,
                    identity,
                    bindings,
                    *discard,
                    entry,
                    *fuel,
                    *inline,
                    protocols,
                    *optimization,
                    prepared_catalog,
                )?;
                if single_shot {
                    std::mem::forget(package);
                }
                if *assembly {
                    let mut toolchain = crate::host::Toolchain {
                        optimization: optimization.unwrap_or_default(),
                        ..Default::default()
                    };
                    if let Some(cpu) = target_cpu {
                        toolchain.target_cpu = Some(cpu.to_owned());
                    }
                    let result = toolchain.assembly(&ir);
                    if single_shot {
                        std::mem::forget(ir);
                    }
                    result
                } else if let Some(optimization) = optimization {
                    let mut toolchain = crate::host::Toolchain {
                        optimization: *optimization,
                        ..Default::default()
                    };
                    if let Some(cpu) = target_cpu {
                        toolchain.target_cpu = Some(cpu.to_owned());
                    }
                    let result = toolchain.optimized_ir(&ir);
                    if single_shot {
                        std::mem::forget(ir);
                    }
                    result
                } else {
                    Ok(ir)
                }
            }

            Action::Tests {
                list_only: true,
                filter,
                ..
            } => {
                let result = crate::testing::discover(&package, identity, filter.as_deref())
                    .map(|tests| tests.to_string());
                if single_shot {
                    std::mem::forget((package, prepared_catalog));
                }
                result
            }
            Action::Tests {
                native: true,
                timeout,
                filter,
                fuel,
                protocols,
                optimization,
                inline,
                ..
            } => {
                let mut toolchain = crate::host::Toolchain {
                    optimization: optimization.unwrap_or_default(),
                    ..Default::default()
                };
                if let Some(cpu) = target_cpu {
                    toolchain.target_cpu = Some(cpu.to_owned());
                }
                let emit_options = crate::host::HostEmitOptions::from_toolchain_and_modes(
                    &toolchain,
                    &bindings.build_modes,
                )
                .with_source_locator(bindings.source_locator.clone());
                let report =
                    crate::testing::run_native_report_filtered_owned_with_options_and_catalog(
                        package,
                        identity,
                        *fuel,
                        (protocols.is_some() || bindings.copy.is_some() || bindings.drop.is_some())
                            .then_some(bindings),
                        &emit_options,
                        filter.as_deref(),
                        &toolchain,
                        *timeout,
                        *inline,
                        jobs,
                        prepared_catalog,
                        single_shot,
                    )?;
                let result = if report.is_success() {
                    Ok(report.to_string())
                } else {
                    Err(format!("source tests failed: {report}"))
                };
                if single_shot {
                    std::mem::forget((emit_options, report));
                }
                result
            }
            Action::Tests {
                filter,
                fuel,
                inline,
                protocols,
                ..
            } => {
                let result = crate::testing::run_filtered_with_jobs(
                    &package,
                    identity,
                    *fuel,
                    *inline,
                    (protocols.is_some() || bindings.copy.is_some() || bindings.drop.is_some())
                        .then_some(bindings),
                    filter.as_deref(),
                    jobs,
                );
                if single_shot {
                    std::mem::forget((package, prepared_catalog));
                }
                result
            }
            Action::Invoke { entry, fuel, .. } => {
                elaboration::verification::flow::validate_machine_operations(&package).map_err(
                    |failure| {
                        crate::diagnostic_render::emit_and_format_flow_error(
                            "flow verification failed",
                            &failure,
                            &package.expansion_sources,
                            bindings.source_locator.as_deref(),
                            None,
                            None,
                        )
                    },
                )?;
                elaboration::verification::optimization::elide_proven_checks(
                    &mut package,
                    &mut elaboration::verification::Limits::default(),
                );
                let result = crate::invocation::invoke_in_package(&package, identity, entry, *fuel)
                    .map(|v| v.to_string());
                if single_shot {
                    std::mem::forget((package, prepared_catalog));
                }
                result
            }
            Action::Instantiate { entry, fuel } => {
                let instantiated = instantiate_in_package_with_catalog(
                    &package,
                    identity,
                    entry,
                    *fuel,
                    prepared_catalog,
                )?;
                let out = instantiated.to_string();
                if single_shot {
                    std::mem::forget((instantiated, package));
                }
                Ok(out)
            }
            Action::Interpret {
                entry,
                fuel,
                inline,
                protocols,
            } => {
                let value = match protocols {
                    _ if *inline
                        || protocols.is_some()
                        || bindings.copy.is_some()
                        || bindings.drop.is_some() =>
                    {
                        crate::execution::interpret_protocols_selected_with_locator(
                            &package,
                            entry,
                            Some(identity),
                            crate::resources::Selection::Identity(
                                bindings.copy.ok_or("missing Copy binding")?,
                            ),
                            crate::resources::Selection::Identity(
                                bindings.drop.ok_or("missing Drop binding")?,
                            ),
                            *fuel,
                            *inline,
                            bindings.source_locator.clone(),
                        )
                    }
                    _ => crate::execution::interpret_in_package(&package, identity, entry, *fuel),
                };
                let result = value.map(|v| v.to_string());
                if single_shot {
                    std::mem::forget((package, prepared_catalog));
                }
                result
            }
            Action::AnalyzeTextRegions {
                entry,
                fuel,
                inline,
            } => {
                let result = if *inline {
                    crate::text_regions::analyze_inlined_in_package(package, identity, entry, *fuel)
                        .map(|summary| summary.to_string())
                } else {
                    let res =
                        crate::text_regions::analyze_in_package(&package, identity, entry, *fuel)
                            .map(|summary| summary.to_string());
                    if single_shot {
                        std::mem::forget(package);
                    }
                    res
                };
                if single_shot {
                    std::mem::forget(prepared_catalog);
                }
                result
            }
            Action::Analyze {
                entry, fuel, drop, ..
            } => {
                let result = crate::resources::analyze_selected(
                    &package,
                    entry,
                    Some(identity),
                    crate::resources::Selection::Identity(
                        bindings.copy.ok_or("missing Copy binding")?,
                    ),
                    if drop.is_some() {
                        Some(crate::resources::Selection::Identity(
                            bindings.drop.ok_or("missing Drop binding")?,
                        ))
                    } else {
                        None
                    },
                    *fuel,
                )
                .map(|v| v.to_string());
                if single_shot {
                    std::mem::forget((package, prepared_catalog));
                }
                result
            }
        }
    }
}

/// Concrete IIR entry instantiation reusing an elaboration [`PreparedCatalog`]
/// when available to avoid rebuilding the declaration theory and impl index.
pub fn instantiate_in_package_with_catalog(
    package: &nir::program::Package,
    identity: u64,
    entry: &str,
    fuel: u64,
    prepared_catalog: Option<elaboration::materialization::PreparedCatalog>,
) -> Result<iir::Package, String> {
    let Some(catalog) = prepared_catalog else {
        return crate::instantiation::instantiate_in_package(package, identity, entry, fuel);
    };
    let mut candidates = package
        .functions
        .iter()
        .filter(|f| f.name == entry && f.declaration.package == identity);
    let function = candidates
        .next()
        .ok_or_else(|| format!("IIR entry `{entry}` was not found"))?;
    if candidates.next().is_some() {
        return Err(format!("IIR entry `{entry}` is ambiguous"));
    }
    if function.phase != nir::program::FunctionPhase::Runtime
        || package.safety_contracts.is_spec(function.declaration)
    {
        return Err("IIR CLI entry must be an ordinary runtime function".into());
    }
    if !function.type_parameters.is_empty() {
        return Err(
            "IIR CLI entry needs concrete type arguments; provide a nongeneric wrapper".into(),
        );
    }
    let steps = usize::try_from(fuel).map_err(|_| "IIR fuel does not fit the host work counter")?;
    let borrowed = elaboration::materialization::BorrowedCatalog::from_prepared(package, catalog);
    elaboration::materialization::instantiate_in_source(
        elaboration::materialization::DeclarationSource::Prepared(&borrowed),
        &[iir::InstanceKey {
            declaration: function.declaration,
            arguments: vec![].into(),
        }],
        Default::default(),
        elaboration::ptc::Budget {
            steps,
            ..Default::default()
        },
    )
}

const NATIVE_BIN_MAGIC: [u8; 4] = *b"FLBN";

const NATIVE_BIN_FORMAT_VERSION: u32 = 1;

const NATIVE_BIN_MAX_BYTES: usize = 256 * 1024 * 1024;

static NATIVE_BIN_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Emit native host binary bytes (`executable`, `object`, or `bitcode`) with
/// content-addressed on-disk caching keyed by `(SHA-256(ir), target, opt, kind,
/// toolchain, compiler)` when caching is enabled and no custom toolchain env
/// override is active.
pub fn cached_host_binary(
    ir: &str,
    toolchain: &crate::host::Toolchain,
    output: crate::host::BinaryOutput,
    incremental: &crate::package_cache::IncrementalConfig,
) -> Result<Vec<u8>, String> {
    if !incremental.cache_enabled()
        || std::env::var_os("LUNA_LLVM_CONFIG").is_some()
        || std::env::var_os("LUNA_CC").is_some()
        || std::env::var_os("LUNA_LLVM_CLI_ONLY").is_some()
    {
        return crate::host::binary(ir, toolchain, output);
    }
    let disk_cache = incremental.disk_cache();
    if !disk_cache.is_enabled() {
        return crate::host::binary(ir, toolchain, output);
    }
    let key = compute_native_binary_cache_key(ir, toolchain, output);
    if let Some(bytes) = load_native_binary_cache(disk_cache.root(), &key) {
        return Ok(bytes);
    }
    let bytes = crate::host::binary(ir, toolchain, output)?;
    if let Err(err) = store_native_binary_cache(disk_cache.root(), &key, &bytes)
        && incremental.cache_dir.is_some()
    {
        return Err(err);
    }
    Ok(bytes)
}

fn compute_native_binary_cache_key(
    ir: &str,
    toolchain: &crate::host::Toolchain,
    output: crate::host::BinaryOutput,
) -> crate::package_cache::PackageSnapshotKey {
    let disable_lld = std::env::var_os("LUNA_DISABLE_LLD");
    compute_native_binary_cache_key_with_env(ir, toolchain, output, disable_lld.as_deref())
}

fn compute_native_binary_cache_key_with_env(
    ir: &str,
    toolchain: &crate::host::Toolchain,
    output: crate::host::BinaryOutput,
    disable_lld: Option<&std::ffi::OsStr>,
) -> crate::package_cache::PackageSnapshotKey {
    let mut hasher = crate::package_cache::Sha256::new();
    hasher.update_len_prefixed(b"flurry-native-binary-cache-v2");
    hasher.update_u8(match output {
        crate::host::BinaryOutput::Executable => 0,
        crate::host::BinaryOutput::Object => 1,
        crate::host::BinaryOutput::Bitcode => 2,
    });
    hasher.update_u8(match toolchain.optimization {
        crate::host::OptimizationLevel::O0 => 0,
        crate::host::OptimizationLevel::O1 => 1,
        crate::host::OptimizationLevel::O2 => 2,
        crate::host::OptimizationLevel::O3 => 3,
    });
    hasher.update_os_str(toolchain.llvm_config.as_os_str());
    hasher.update_os_str(toolchain.linker.as_os_str());
    hasher.update_bool(disable_lld.is_some());
    if let Some(val) = disable_lld {
        hasher.update_os_str(val);
    }
    let (effective_cpu, effective_attrs) = toolchain.effective_cache_cpu_and_attrs();
    for opt_str in [
        toolchain.target_triple.as_deref(),
        effective_cpu.as_deref(),
        effective_attrs.as_deref(),
    ] {
        hasher.update_bool(opt_str.is_some());
        if let Some(value) = opt_str {
            hasher.update_str(value);
        }
    }
    let path_env = std::env::var_os("PATH");
    hasher.update_bool(path_env.is_some());
    if let Some(path) = path_env.as_deref() {
        hasher.update_os_str(path);
    }
    let compiler_fp = crate::package_cache::compiler_fingerprint();
    hasher.update(&compiler_fp);
    hasher.update_len_prefixed(ir.as_bytes());
    crate::package_cache::PackageSnapshotKey(hasher.finalize())
}

fn native_binary_cache_path(
    root: &std::path::Path,
    key: &crate::package_cache::PackageSnapshotKey,
) -> std::path::PathBuf {
    root.join("v2")
        .join("native-bin")
        .join(key.prefix_dir())
        .join(format!("{}.flbin", key.to_hex()))
}

fn load_native_binary_cache(
    root: &std::path::Path,
    key: &crate::package_cache::PackageSnapshotKey,
) -> Option<Vec<u8>> {
    const HEADER_LEN: usize = 4 + 4 + 32 + 8 + 32;
    let path = native_binary_cache_path(root, key);
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() < HEADER_LEN || bytes.len() > HEADER_LEN + NATIVE_BIN_MAX_BYTES {
        return None;
    }
    if bytes[0..4] != NATIVE_BIN_MAGIC {
        return None;
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
    if version != NATIVE_BIN_FORMAT_VERSION {
        return None;
    }
    if bytes[8..40] != key.0 {
        return None;
    }
    let payload_len = usize::try_from(u64::from_le_bytes(bytes[40..48].try_into().ok()?)).ok()?;
    if payload_len > NATIVE_BIN_MAX_BYTES || bytes.len() != HEADER_LEN + payload_len {
        return None;
    }
    let expected_hash: [u8; 32] = bytes[48..80].try_into().ok()?;
    let payload = &bytes[80..];
    if crate::package_cache::Sha256::hash(payload) != expected_hash {
        return None;
    }
    Some(payload.to_vec())
}

fn store_native_binary_cache(
    root: &std::path::Path,
    key: &crate::package_cache::PackageSnapshotKey,
    payload: &[u8],
) -> Result<(), String> {
    use std::io::Write;
    if payload.len() > NATIVE_BIN_MAX_BYTES {
        return Err("native binary cache payload exceeds maximum size".into());
    }
    let target = native_binary_cache_path(root, key);
    let parent = target
        .parent()
        .ok_or_else(|| "native binary cache path has no parent directory".to_string())?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("cannot create cache dir '{}': {e}", parent.display()))?;
    let seq = NATIVE_BIN_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = parent.join(format!(
        ".{}.{}.{}.tmp",
        key.to_hex(),
        std::process::id(),
        seq
    ));
    let payload_hash = crate::package_cache::Sha256::hash(payload);
    let write_res = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&NATIVE_BIN_MAGIC)?;
        file.write_all(&NATIVE_BIN_FORMAT_VERSION.to_le_bytes())?;
        file.write_all(&key.0)?;
        file.write_all(&(payload.len() as u64).to_le_bytes())?;
        file.write_all(&payload_hash)?;
        file.write_all(payload)?;
        file.flush()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!(
            "cannot write native binary cache '{}': {err}",
            tmp.display()
        ));
    }
    std::fs::rename(&tmp, &target).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        format!(
            "cannot publish native binary cache '{}': {err}",
            target.display()
        )
    })
}

// Keep observed-input envelopes valid S-expressions while raw dumps remain LLVM.

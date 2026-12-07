//! Bounded program-behavior analysis. Type-domain coverage is checked separately;
//! no program-state or resource obligation is sent to PTC.
//! Runtime `pure` promises require P4, while runtime defaults also require finite
//! completion. Recursion/loops alone do not violate P4; neither mode authorizes
//! unknown calls, external storage effects or unaccounted resource cleanup.
mod defaults;
mod observations;
mod type_domains;

use crate::control;
use crate::memory::{CallableInput, CallablePlace};
pub use defaults::{copy_scalar, stable_default};
use nir::program::{self as n, ExprKind as K};
use nir::{DeclarationId, Primitive as P, Sort, Term};
pub use observations::{ObservationScope, StableObservation, validate_defaults};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

fn p(value: P) -> Term {
    Term::Primitive(value)
}

fn is_never(ty: &Term) -> bool {
    *ty == p(P::Never)
}

/// Declaration identities used to account for implicit resource behavior.
#[derive(Clone, Debug, Default)]
pub struct Protocols {
    pub copy: Option<DeclarationId>,
    pub drop: Option<DeclarationId>,
}

#[derive(Debug)]
pub struct Error {
    pub source: n::SourceRange,
    pub message: String,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}..{}: {}",
            self.source.start, self.source.end, self.message
        )
    }
}

impl std::error::Error for Error {}

impl Error {
    /// Stable diagnostic code in `7201..=7299` for purity verification errors.
    pub fn error_code(&self) -> u32 {
        let m = self.message.as_str();
        if m.contains("terminate")
            || m.contains("recursive")
            || m.contains("P5")
            || m.contains("P3")
            || m.contains("stability")
        {
            7201
        } else if m.contains("effect") {
            7202
        } else if m.contains("purity tier") || m.contains("below required") {
            7204
        } else if m.contains("volatile")
            || m.contains("mutate")
            || m.contains("storage")
            || m.contains("external")
        {
            7203
        } else if m.contains("trap") {
            7205
        } else if m.contains("depth") || m.contains("budget") || m.contains("exhausted") {
            7206
        } else {
            7207
        }
    }

    /// Concise human-readable diagnostic headline.
    pub fn headline(&self) -> String {
        match self.error_code() {
            7201 => "purity or termination guarantee is not satisfied".to_string(),
            7202 => "unclosed algebraic effect is not allowed in a pure context".to_string(),
            7203 => "side effect or external storage access is not allowed in a pure context"
                .to_string(),
            7204 => "callee does not satisfy the required purity tier".to_string(),
            7205 => "operation may trap in a no-trap pure context".to_string(),
            7206 => "purity verification limit exceeded".to_string(),
            _ => "purity verification failed".to_string(),
        }
    }

    /// Primary span label describing the purity violation at `self.source`.
    pub fn primary_label(&self) -> String {
        self.message.clone()
    }
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;

    #[test]
    fn purity_error_structured_diagnostics_cover_codes_and_headlines() {
        let cases = [
            ("recursive calls are not guaranteed to terminate", 7201),
            ("unclosed algebraic effects are forbidden", 7202),
            ("volatile storage access is forbidden", 7203),
            ("calls external function below required purity tier", 7204),
            ("preconditions or postconditions may trap", 7205),
            ("purity verification recursion depth exceeded", 7206),
            ("other purity failure", 7207),
        ];
        for (msg, expected_code) in cases {
            let err = Error {
                source: n::SourceRange { start: 0, end: 4 },
                message: msg.into(),
            };
            assert_eq!(err.error_code(), expected_code);
            assert!((7201..=7299).contains(&err.error_code()));
            assert!(!err.headline().is_empty());
            assert_eq!(err.primary_label(), msg);
        }
    }
}

fn error(source: n::SourceRange, message: impl Into<String>) -> Error {
    Error {
        source,
        message: message.into(),
    }
}

fn code_root(binding: n::LocalId) -> CallablePlace {
    CallablePlace {
        binding,
        fields: vec![],
    }
}

// Shared owned-path encoding: a variant marker, its index, then payload field.
const VARIANT_FIELD: usize = usize::MAX;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum CodeKey {
    Named(DeclarationId, Vec<Term>),
    Closure(usize),
}

type Inputs = BTreeMap<CallableInput, Vec<CodeKey>>;

#[derive(Clone, Debug, PartialEq)]
struct BehaviorCode {
    definition: n::Expr,
    captures: BTreeMap<CallablePlace, Vec<CodeKey>>,
}

impl BehaviorCode {
    fn plain(definition: n::Expr) -> Self {
        Self {
            definition,
            captures: BTreeMap::new(),
        }
    }

    fn charge(&self, fuel: &mut usize) -> bool {
        let mut tree_fuel = *fuel as u64;
        let valid = nir::copy_budget::charge_expression(&self.definition, &mut tree_fuel).is_ok();
        *fuel = tree_fuel as usize;
        if !valid {
            return false;
        }
        for (place, keys) in &self.captures {
            let Some(next) = fuel.checked_sub(place.fields.len().saturating_add(1)) else {
                *fuel = 0;
                return false;
            };
            *fuel = next;
            for key in keys {
                let Some(next) = fuel.checked_sub(1) else {
                    *fuel = 0;
                    return false;
                };
                *fuel = next;
                if let CodeKey::Named(_, types) = key {
                    for ty in types {
                        if crate::associated::charge_projection_copy(ty, fuel).is_err() {
                            return false;
                        }
                    }
                }
            }
        }
        true
    }
}

impl std::ops::Deref for BehaviorCode {
    type Target = n::Expr;

    fn deref(&self) -> &n::Expr {
        &self.definition
    }
}

type Codes = Vec<BehaviorCode>;

enum ReturnedCodeSource<'a> {
    Named(DeclarationId, &'a [Term]),
    Closure(&'a BehaviorCode),
}

/// Bottom is a pending loop equation, never evidence that a variant is absent.
#[derive(Clone, Debug, PartialEq)]
enum LoopCode {
    Bottom,
    Known(Codes),
    Unknown,
}

impl std::fmt::Display for LoopCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bottom => f.write_str("(loop-code bottom)"),
            Self::Unknown => f.write_str("(loop-code unknown)"),
            Self::Known(codes) if codes.is_empty() => f.write_str("(loop-code absent-variant)"),
            Self::Known(codes) => {
                f.write_str("(loop-code (candidates")?;
                for code in codes {
                    write!(f, " {code}")?;
                }
                f.write_str("))")
            }
        }
    }
}

fn copy_loop_code(code: &LoopCode, fuel: &mut usize) -> Option<LoopCode> {
    *fuel = fuel.checked_sub(1)?;
    Some(match code {
        LoopCode::Known(codes) => LoopCode::Known(copy_codes(codes, fuel)?),
        LoopCode::Bottom => LoopCode::Bottom,
        LoopCode::Unknown => LoopCode::Unknown,
    })
}

fn copy_codes(codes: &Codes, fuel: &mut usize) -> Option<Codes> {
    for code in codes {
        if !code.charge(fuel) {
            return None;
        }
    }
    Some(codes.clone())
}

impl std::fmt::Display for CodeKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closure(index) => write!(f, "(closure-key {index})"),
            Self::Named(declaration, arguments) => {
                write!(f, "(named-code (declaration {declaration}) (arguments")?;
                for ty in arguments {
                    write!(f, " {ty}")?;
                }
                f.write_str("))")
            }
        }
    }
}

impl std::fmt::Display for BehaviorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(behavior-code (definition {}) (captures",
            self.definition
        )?;
        for (binding, keys) in &self.captures {
            if keys.is_empty() && binding.fields.contains(&VARIANT_FIELD) {
                write!(f, " (capture (place {binding}) (absent-variant))")?;
                continue;
            }
            write!(f, " (capture (place {binding}) (candidates")?;
            for key in keys {
                write!(f, " {key}")?;
            }
            f.write_str("))")?;
        }
        f.write_str("))")
    }
}

#[cfg(test)]
mod behavior_code_snapshot_tests {
    use super::*;

    #[test]
    fn capture_initializers_keep_evaluated_code_before_later_updates() {
        let source = n::SourceRange { start: 0, end: 1 };
        let boolean = Term::Primitive(P::Bool);
        let signature = Term::Function {
            parameters: vec![],
            result: Box::new(boolean.clone()),
        };
        let good = DeclarationId {
            package: 0,
            local: 10,
        };
        let bad = DeclarationId {
            package: 0,
            local: 11,
        };
        let producer = DeclarationId {
            package: 0,
            local: 12,
        };
        let code = |id| n::Expr {
            source,
            ty: signature.clone(),
            kind: K::Function(id),
        };
        let truth = n::Expr {
            source,
            ty: boolean.clone(),
            kind: K::Literal(n::Literal::Bool(true)),
        };
        let function = |id, body: n::Expr| n::Function {
            interface: nir::program::FunctionDeclaration {
                source: nir::program::SourceRange { start: 0, end: 0 },
                declaration: id,
                name: format!("f{}", id.local),
                phase: n::FunctionPhase::Runtime,
                inline: false,
                pure: false,
                is_unsafe: false,
                type_parameters: vec![],
                parameters: vec![],
                env_parameters: vec![],
                defaults: vec![],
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
                signature: Term::Function {
                    parameters: vec![],
                    result: Box::new(body.ty.clone()),
                },
            },
            body,
            runtime_deliveries: Default::default(),
        };
        let producer_function = function(producer, code(good));
        let produced = n::Expr {
            source,
            ty: signature.clone(),
            kind: K::Call {
                callee: Box::new(n::Expr {
                    source,
                    ty: producer_function.signature.clone(),
                    kind: K::Function(producer),
                }),
                arguments: vec![],
                env_arguments: vec![],
                parameter_bindings: vec![],
            },
        };
        let mut package = n::Package::default();
        package.functions = vec![
            function(good, truth.clone()),
            function(
                bad,
                n::Expr {
                    source,
                    ty: boolean.clone(),
                    kind: K::Call {
                        callee: Box::new(code(bad)),
                        arguments: vec![],
                        env_arguments: vec![],
                        parameter_bindings: vec![],
                    },
                },
            ),
            producer_function,
        ]
        .into();
        let alias = n::LocalId { owner: 4, index: 0 };
        let spare = n::LocalId { owner: 4, index: 1 };
        let local = n::Expr {
            source,
            ty: signature.clone(),
            kind: K::Local(alias),
        };
        for finite in [false, true] {
            for first in [
                None,
                Some(Box::new(local.clone())),
                Some(Box::new(produced.clone())),
            ] {
                let closure = n::Expr {
                    source,
                    ty: Term::Closure {
                        environment: vec![signature.clone(), boolean.clone()],
                        signature: Box::new(signature.clone()),
                    },
                    kind: K::Closure {
                        parameters: vec![],
                        captures: vec![
                            n::Capture {
                                binding: alias,
                                ty: signature.clone(),
                                value: first,
                            },
                            n::Capture {
                                binding: spare,
                                ty: boolean.clone(),
                                value: Some(Box::new(n::Expr {
                                    source,
                                    ty: boolean.clone(),
                                    kind: K::Block {
                                        statements: vec![n::Expr {
                                            source,
                                            ty: Term::Primitive(P::Void),
                                            kind: K::Assign {
                                                place: n::Place {
                                                    root: alias,
                                                    fields: vec![],
                                                },
                                                value: Box::new(code(bad)),
                                            },
                                        }],
                                        result: Some(Box::new(truth.clone())),
                                    },
                                })),
                            },
                        ],
                        body: std::sync::Arc::new(n::Expr {
                            source,
                            ty: boolean.clone(),
                            kind: K::Call {
                                callee: Box::new(local.clone()),
                                arguments: vec![],
                                env_arguments: vec![],
                                parameter_bindings: vec![],
                            },
                        }),
                    },
                };
                let mut analysis = Analysis::new(&package, finite);
                analysis
                    .callables
                    .insert(code_root(alias), vec![BehaviorCode::plain(code(good))]);
                assert!(analysis.expression(&closure, &mut BTreeSet::from([alias]), false, 0));
                let captured = analysis.result_code.take().unwrap().remove(0);
                assert_eq!(
                    captured.captures[&code_root(alias)],
                    vec![CodeKey::Named(good, vec![])]
                );
                assert!(
                    analysis
                        .call_candidate(&captured, &BTreeMap::new(), &truth, 0)
                        .is_some()
                );
                if finite {
                    // An unused closure still evaluates its initializers;
                    // divergent initialization cannot inherit a finite body.
                    let mut divergent = closure.clone();
                    let K::Closure { captures, .. } = &mut divergent.kind else {
                        unreachable!()
                    };
                    captures[1].value = Some(Box::new(n::Expr {
                        source,
                        ty: boolean.clone(),
                        kind: K::Call {
                            callee: Box::new(code(bad)),
                            arguments: vec![],
                            env_arguments: vec![],
                            parameter_bindings: vec![],
                        },
                    }));
                    let mut rejected = Analysis::new(&package, true);
                    rejected
                        .callables
                        .insert(code_root(alias), vec![BehaviorCode::plain(code(good))]);
                    assert!(!rejected.expression(
                        &divergent,
                        &mut BTreeSet::from([alias]),
                        false,
                        0
                    ));
                    assert!(rejected.result_code.is_none());
                }
            }
        }
    }

    #[test]
    fn later_absent_variant_cannot_prune_earlier_pattern_computation() {
        let package = n::Package::default();
        let mut analysis = Analysis::new(&package, false);
        let variant = n::Pattern::Variant {
            declaration: DeclarationId {
                package: 0,
                local: 1,
            },
            index: 0,
            fields: vec![n::Pattern::Wild],
        };
        let fields = BTreeMap::from([(vec![1, VARIANT_FIELD, 0, 0], vec![])]);
        let structural = n::Pattern::Tuple(vec![n::Pattern::Wild, variant.clone()]);
        assert!(analysis.code_pattern_absent(None, &structural, &fields, &mut vec![], 0));
        let computed = n::Pattern::Tuple(vec![
            n::Pattern::Then {
                first: Box::new(n::Pattern::Wild),
                value: Box::new(n::Expr {
                    source: n::SourceRange { start: 0, end: 1 },
                    ty: Term::Primitive(P::Bool),
                    kind: K::Literal(n::Literal::Bool(false)),
                }),
                next: Box::new(n::Pattern::Wild),
            },
            variant,
        ]);
        assert!(!analysis.code_pattern_absent(None, &computed, &fields, &mut vec![], 0));
    }

    #[test]
    fn loop_bottom_cannot_be_exported_as_absent_capture_evidence() {
        let package = n::Package::default();
        let mut analysis = Analysis::new(&package, false);
        let binding = n::LocalId { owner: 9, index: 1 };
        let source = n::SourceRange { start: 0, end: 1 };
        let signature = Term::Function {
            parameters: vec![],
            result: Box::new(Term::Primitive(P::Bool)),
        };
        let closure = n::Expr {
            source,
            ty: Term::Closure {
                environment: vec![signature.clone()],
                signature: Box::new(signature.clone()),
            },
            kind: K::Closure {
                parameters: vec![],
                captures: vec![n::Capture {
                    binding,
                    ty: signature.clone(),
                    value: None,
                }],
                body: std::sync::Arc::new(n::Expr {
                    source,
                    ty: Term::Primitive(P::Bool),
                    kind: K::Call {
                        callee: Box::new(n::Expr {
                            source,
                            ty: signature,
                            kind: K::Local(binding),
                        }),
                        arguments: vec![],
                        env_arguments: vec![],
                        parameter_bindings: vec![],
                    },
                }),
            },
        };
        let facts = BTreeMap::from([(code_root(binding), LoopCode::Bottom)]);
        assert_eq!(
            analysis.loop_code_value_at(&closure, &[], &facts, 0),
            LoopCode::Bottom
        );
        assert!(analysis.closures.is_empty());
        assert_eq!(
            analysis.join_loop_codes(LoopCode::Bottom, LoopCode::Known(vec![])),
            LoopCode::Known(vec![])
        );
        assert_eq!(
            analysis.join_loop_codes(LoopCode::Unknown, LoopCode::Known(vec![])),
            LoopCode::Unknown
        );
        assert_ne!(
            LoopCode::Bottom.to_string(),
            LoopCode::Known(vec![]).to_string()
        );
        assert_eq!(
            LoopCode::Known(vec![]).to_string(),
            "(loop-code absent-variant)"
        );
    }

    #[test]
    fn absent_code_leaf_is_not_unknown_or_an_absent_outer_variant() {
        let package = n::Package::default();
        let mut analysis = Analysis::new(&package, false);
        let pattern = n::Pattern::Variant {
            declaration: DeclarationId {
                package: 0,
                local: 1,
            },
            index: 0,
            fields: vec![n::Pattern::Wild],
        };
        let direct = BTreeMap::from([(vec![VARIANT_FIELD, 0, 0], vec![])]);
        assert!(analysis.code_pattern_absent(None, &pattern, &direct, &mut vec![], 0));
        assert!(!analysis.code_pattern_absent(None, &pattern, &BTreeMap::new(), &mut vec![], 0));
        let nested = BTreeMap::from([(vec![VARIANT_FIELD, 0, 0, VARIANT_FIELD, 1, 0], vec![])]);
        assert!(!analysis.code_pattern_absent(None, &pattern, &nested, &mut vec![], 0));
        assert!(
            analysis
                .join_code_fields(direct.clone(), BTreeMap::new())
                .is_empty()
        );
        assert_eq!(
            analysis.join_code_fields(direct.clone(), direct.clone()),
            direct
        );
    }

    #[test]
    fn aggregate_loop_fixed_point_recovers_after_budget_exhaustion() {
        let package = n::Package::default();
        let binding = n::LocalId { owner: 3, index: 1 };
        let source = n::SourceRange { start: 0, end: 1 };
        let signature = Term::Function {
            parameters: vec![],
            result: Box::new(Term::Primitive(P::Bool)),
        };
        let code = |local| n::Expr {
            source,
            ty: signature.clone(),
            kind: K::Function(DeclarationId { package: 0, local }),
        };
        let place = CallablePlace {
            binding,
            fields: vec![0],
        };
        let body = n::Expr {
            source,
            ty: Term::Primitive(P::Void),
            kind: K::Assign {
                place: n::Place {
                    root: binding,
                    fields: vec![],
                },
                value: Box::new(n::Expr {
                    source,
                    ty: Term::Tuple(vec![signature.clone()]),
                    kind: K::Tuple(vec![code(2)]),
                }),
            },
        };
        let mut analysis = Analysis::new(&package, false);
        analysis
            .callables
            .insert(place.clone(), vec![BehaviorCode::plain(code(1))]);
        let before = analysis.callables.clone();
        let mut reached_success = false;
        for budget in 0..512 {
            analysis.callables = before.clone();
            analysis.fuel = budget;
            if analysis.loop_code_closure(&body) {
                reached_success = true;
                break;
            }
            assert_eq!(
                analysis.callables, before,
                "partial publication at budget {budget}"
            );
        }
        assert!(reached_success);
        analysis.callables = before.clone();
        analysis.fuel = 10_000;
        assert!(analysis.loop_code_closure(&body));
        let candidates = &analysis.callables[&place];
        assert_eq!(candidates.len(), 2);
        for expected in [1, 2] {
            assert!(
                candidates
                    .iter()
                    .any(|code| matches!(code.kind,K::Function(id) if id.local==expected))
            );
        }
        let fixed = analysis.callables.clone();
        assert!(analysis.loop_code_closure(&body));
        assert_eq!(analysis.callables, fixed);
    }

    #[test]
    fn snapshot_identity_budget_and_dump_include_captured_keys() {
        let binding = n::LocalId { owner: 8, index: 1 };
        let signature = Term::Function {
            parameters: vec![],
            result: Box::new(Term::Primitive(P::Void)),
        };
        let source = n::SourceRange { start: 0, end: 0 };
        let definition = n::Expr {
            source,
            ty: Term::Closure {
                environment: vec![signature.clone()],
                signature: Box::new(signature.clone()),
            },
            kind: K::Closure {
                parameters: vec![],
                captures: vec![n::Capture {
                    binding,
                    ty: signature,
                    value: None,
                }],
                body: std::sync::Arc::new(n::Expr {
                    source,
                    ty: Term::Primitive(P::Void),
                    kind: K::Unit,
                }),
            },
        };
        let mut first = BehaviorCode::plain(definition);
        first
            .captures
            .insert(code_root(binding), vec![CodeKey::Closure(1)]);
        let mut second = first.clone();
        second
            .captures
            .insert(code_root(binding), vec![CodeKey::Closure(2)]);
        assert_ne!(first, second);
        assert!(!first.charge(&mut 1));
        assert!(first.charge(&mut 1000));
        let dump = first.to_string();
        assert!(dump.starts_with("(behavior-code (definition "), "{dump}");
        assert!(dump.contains("(candidates (closure-key 1))"), "{dump}");
        assert_eq!(
            dump.chars().filter(|c| *c == '(').count(),
            dump.chars().filter(|c| *c == ')').count()
        );
        let mut projected = first.clone();
        let keys = projected.captures.remove(&code_root(binding)).unwrap();
        projected.captures.insert(
            CallablePlace {
                binding,
                fields: vec![0, 1],
            },
            keys,
        );
        assert_ne!(first, projected);
        assert!(projected.to_string().contains("(fields 0 1)"));
        let mut budget = 1;
        assert!(!projected.charge(&mut budget));
        assert!(projected.charge(&mut 1000));
    }
}

type Key = (DeclarationId, Vec<Term>, Inputs);

const PER_FUNCTION_FUEL: usize = 100_000;

const MAX_PREPARATION_FUEL: usize = 128_000_000;

fn package_preparation_fuel(package: &n::Package) -> usize {
    PER_FUNCTION_FUEL
        .saturating_add(package.functions.len().saturating_mul(1024))
        .saturating_add(package.implementations.len().saturating_mul(4096))
        .saturating_add(package.structs.len().saturating_mul(512))
        .saturating_add(package.enums.len().saturating_mul(512))
        .saturating_add(package.traits.len().saturating_mul(1024))
        .saturating_add(package.newtypes.len().saturating_mul(256))
        .saturating_add(package.alias_contracts.len().saturating_mul(256))
        .saturating_add(package.normal_forms.len().saturating_mul(256))
        .saturating_add(package.statics.len().saturating_mul(256))
        .min(MAX_PREPARATION_FUEL)
}

impl<'a> Analysis<'a> {
    #[allow(clippy::too_many_arguments)]
    fn check_opaque_pure_call(
        &mut self,
        arguments: &[n::CallArgument],
        env_arguments: &[n::Expr],
        value: &n::Expr,
        private: &mut BTreeSet<n::LocalId>,
        returns: bool,
        depth: usize,
    ) -> bool {
        if self.type_is_volatile(&value.ty) {
            return false;
        }
        let mut arg_addresses = Vec::new();
        for arg in arguments {
            if !self.expression(&arg.value, private, returns, depth + 1) {
                return false;
            }
            let _ = self.take_code_fields();
            if let Some(addrs) = self.result_addresses.take() {
                arg_addresses.extend(addrs);
            }
        }
        for env_arg in env_arguments {
            if !self.expression(env_arg, private, returns, depth + 1) {
                return false;
            }
            let _ = self.take_code_fields();
            if let Some(addrs) = self.result_addresses.take() {
                arg_addresses.extend(addrs);
            }
        }
        self.result_addresses =
            if !arg_addresses.is_empty() && !self.trivial_internal_packet(&value.ty, 0) {
                Some(arg_addresses)
            } else {
                None
            };
        self.set_code_fields(BTreeMap::new());
        self.result_code = None;
        true
    }

    fn verify_p5_behavior(
        &mut self,
        function: &n::Function,
        visited: &mut BTreeSet<DeclarationId>,
        active: &mut BTreeSet<DeclarationId>,
    ) -> Result<(), String> {
        self.verify_p5_function(function, visited, active, 0)
    }

    fn verify_p5_function(
        &mut self,
        function: &n::Function,
        visited: &mut BTreeSet<DeclarationId>,
        active: &mut BTreeSet<DeclarationId>,
        depth: usize,
    ) -> Result<(), String> {
        if depth >= 128 {
            return Err("P5 verification recursion depth exceeded".into());
        }
        if function.phase != n::FunctionPhase::Runtime {
            return Err("P5 verification requires a runtime function".into());
        }
        if !function.preconditions.is_empty() || !function.postconditions.is_empty() {
            return Err("preconditions or postconditions may trap".into());
        }
        if signature_has_unclosed_effects(&function.signature) {
            return Err("unclosed algebraic effects are forbidden in P5".into());
        }
        if visited.contains(&function.declaration) {
            return Ok(());
        }
        if !active.insert(function.declaration) {
            return Err("recursive calls are not guaranteed to terminate".into());
        }
        let result = self.verify_p5_expr(&function.body, visited, active, depth);
        active.remove(&function.declaration);
        result?;
        visited.insert(function.declaration);
        Ok(())
    }

    fn verify_p5_expr(
        &mut self,
        expr: &n::Expr,
        visited: &mut BTreeSet<DeclarationId>,
        active: &mut BTreeSet<DeclarationId>,
        depth: usize,
    ) -> Result<(), String> {
        if depth >= 128 {
            return Err("P5 verification recursion depth exceeded".into());
        }
        let mut local_closures: BTreeMap<n::LocalId, &n::Expr> = BTreeMap::new();
        let mut closure_callees = Vec::new();
        let mut fn_callees: Vec<(DeclarationId, Vec<Term>)> = Vec::new();
        let mut trait_callees: Vec<&n::Expr> = Vec::new();
        let mut failure: Option<String> = None;
        let visit_res = nir::visit::expression_in_scope(expr, &mut self.fuel, |node, _| {
            if failure.is_some() {
                return Ok(());
            }
            if is_never(&node.ty) {
                failure = Some("diverging expression is forbidden in P5".into());
                return Ok(());
            }
            match &node.kind {
                K::Let { binding, value } => {
                    if let K::Closure { .. } = &unwrap_unsafe_scope(value).kind {
                        local_closures.insert(*binding, unwrap_unsafe_scope(value));
                    }
                }
                K::Assign { place, .. } => {
                    local_closures.remove(&place.root);
                }
                K::Loop { .. } => {
                    failure = Some("loops are forbidden in P5".into());
                }
                K::IntegerBinary { op, .. } if crate::behavior::integer_op_may_trap(*op) => {
                    failure = Some("trapping integer arithmetic is forbidden in P5".into());
                }
                K::IntegerNegate(_) => {
                    failure = Some("trapping integer negation is forbidden in P5".into());
                }
                K::CheckPredicate(_) | K::RequirePredicate(_) | K::EnsurePredicate(_) => {
                    failure = Some("runtime predicate check may trap in P5".into());
                }
                K::BitIndex(..)
                | K::BitWindow { .. }
                | K::BitUpdate { .. }
                | K::BitWritePointer { .. }
                | K::BitAssign { .. } => {
                    failure = Some("trapping bit operation is forbidden in P5".into());
                }
                K::EffectRequest { .. }
                | K::EffectComputation { .. }
                | K::EffectHandle { .. }
                | K::EffectResume(_)
                | K::EffectRun { .. } => {
                    failure = Some("algebraic effects are forbidden in P5".into());
                }
                K::DynCall(_) => {
                    failure =
                        Some("dynamic trait call lacks P5 termination/no-trap guarantee".into());
                }
                K::DynCast(cast) if !cast.by_pointer => {
                    failure = Some("dynamic cast by value may trap in P5".into());
                }
                K::Match { arms, .. } if arms.iter().any(|arm| arm.guard.is_some()) => {
                    failure = Some("guarded match may trap in P5".into());
                }
                K::Intrinsic { .. } => match nir::intrinsics::checked(node) {
                    Ok(checked) if !checked.operation().is_runtime_only() => {}
                    _ => {
                        failure =
                            Some("non-total or runtime-only intrinsic is forbidden in P5".into());
                    }
                },
                K::Call { callee, .. } => match &unwrap_unsafe_scope(callee).kind {
                    K::Function(id) => fn_callees.push((*id, Vec::new())),
                    K::FunctionInstance {
                        declaration,
                        arguments,
                    } => fn_callees.push((*declaration, arguments.clone())),
                    K::Closure { body, .. } => closure_callees.push(body.as_ref()),
                    K::TraitMethod { .. } => trait_callees.push(unwrap_unsafe_scope(callee)),
                    K::Local(binding) => {
                        if let Some(target) = local_closures.get(binding)
                            && let K::Closure { body, .. } = &target.kind
                        {
                            closure_callees.push(body.as_ref());
                        } else {
                            failure = Some(
                                "indirect or dynamic call lacks P5 termination/no-trap proof"
                                    .into(),
                            );
                        }
                    }
                    _ => {
                        failure = Some(
                            "indirect or dynamic call lacks P5 termination/no-trap proof".into(),
                        );
                    }
                },
                _ => {}
            }
            Ok(())
        });
        visit_res.map_err(|e| format!("P5 verification budget exhausted: {e:?}"))?;
        if let Some(msg) = failure {
            return Err(msg);
        }
        for body in closure_callees {
            self.verify_p5_expr(body, visited, active, depth + 1)?;
        }
        for trait_callee in trait_callees {
            let method = self
                .method_callees
                .select_behavior_in_source(
                    self.package,
                    Some(::materialization::DeclarationSource::Prepared(
                        &self.declaration_catalog,
                    )),
                    trait_callee,
                    &mut self.fuel,
                )
                .map_err(|_| "trait method call lacks P5 termination/no-trap proof".to_string())?;
            let K::FunctionInstance {
                declaration,
                arguments,
            } = method.kind
            else {
                return Err("trait method call lacks P5 termination/no-trap proof".into());
            };
            fn_callees.push((declaration, arguments));
        }
        for (id, args) in fn_callees {
            if let Some((callee_fn, _)) = self.package.runtime_body(id, &args) {
                self.verify_p5_function(callee_fn, visited, active, depth + 1)?;
            } else if declared_purity_tier(self.package, id)? != Some(PurityTier::P5) {
                return Err("calls external function lacking P5 guarantee".into());
            }
        }
        Ok(())
    }

    fn verify_tier_footprint(
        &mut self,
        function: &n::Function,
        tier: PurityTier,
        visited: &mut BTreeSet<DeclarationId>,
    ) -> Result<(), String> {
        self.verify_tier_function(function, tier, visited, 0)
    }

    fn verify_tier_function(
        &mut self,
        function: &n::Function,
        tier: PurityTier,
        visited: &mut BTreeSet<DeclarationId>,
        depth: usize,
    ) -> Result<(), String> {
        if depth >= 128 {
            return Err("purity verification recursion depth exceeded".into());
        }
        if function.phase != n::FunctionPhase::Runtime {
            return Err("purity tier requires a runtime function".into());
        }
        if signature_has_unclosed_effects(&function.signature) {
            return Err("unclosed algebraic effects are forbidden".into());
        }
        if !visited.insert(function.declaration) {
            return Ok(());
        }
        self.verify_tier_expr(&function.body, tier, visited, depth)
    }

    fn verify_tier_expr(
        &mut self,
        expr: &n::Expr,
        tier: PurityTier,
        visited: &mut BTreeSet<DeclarationId>,
        depth: usize,
    ) -> Result<(), String> {
        use nir::intrinsics::Operation as Op;
        if depth >= 128 {
            return Err("purity verification recursion depth exceeded".into());
        }
        let mut local_declared = BTreeSet::new();
        let mut address_taken = BTreeSet::new();
        let mut pointer_steps: Vec<(bool, n::LocalId, &n::Expr)> = Vec::new();
        let mut local_closures: BTreeMap<n::LocalId, &n::Expr> = BTreeMap::new();
        let mut closure_callees = Vec::new();
        let mut fn_callees: Vec<(DeclarationId, Vec<Term>, &Term)> = Vec::new();
        let mut trait_callees: Vec<&n::Expr> = Vec::new();
        let mut failure: Option<String> = None;

        // First collect local bindings, address-taken locals, and pointer updates.
        let pre_res = nir::visit::expression_in_scope(expr, &mut self.fuel, |node, _| {
            match &node.kind {
                K::Let { binding, value } => {
                    local_declared.insert(*binding);
                    pointer_steps.push((true, *binding, value));
                    if let K::Closure { .. } = &unwrap_unsafe_scope(value).kind {
                        local_closures.insert(*binding, unwrap_unsafe_scope(value));
                    }
                }
                K::Assign { place, value } => {
                    if place.fields.is_empty() {
                        pointer_steps.push((false, place.root, value));
                    }
                    local_closures.remove(&place.root);
                }
                K::AddressOf(target) => {
                    if let Some(root) = local_place_root(target) {
                        address_taken.insert(root);
                    }
                }
                _ => {}
            }
            Ok(())
        });
        pre_res.map_err(|e| format!("purity verification budget exhausted: {e:?}"))?;

        let mut private_ptrs = BTreeSet::new();
        for (is_let, binding, value) in pointer_steps {
            if is_let {
                if !address_taken.contains(&binding)
                    && is_private_local_pointer(value, &private_ptrs, &local_declared)
                {
                    private_ptrs.insert(binding);
                }
            } else if !is_private_local_pointer(value, &private_ptrs, &local_declared) {
                private_ptrs.remove(&binding);
            }
        }

        let mut volatile_checks: Vec<(Option<n::Place>, Option<(&n::Expr, &Term)>, Option<&Term>)> =
            Vec::new();
        let visit_res = nir::visit::expression_in_scope(expr, &mut self.fuel, |node, _| {
            if failure.is_some() {
                return Ok(());
            }
            match &node.kind {
                K::ReadPointer(pointer) => {
                    volatile_checks.push((None, Some((pointer, &node.ty)), None));
                }
                K::WritePointer { pointer, value } | K::BitWritePointer { pointer, value, .. } => {
                    volatile_checks.push((None, Some((pointer, &value.ty)), None));
                    if tier >= PurityTier::P2
                        && !is_private_local_pointer(pointer, &private_ptrs, &local_declared)
                    {
                        failure = Some("external pointer write is forbidden in P2/P3".into());
                    }
                }
                K::Assign { place, .. } | K::BitAssign { place, .. } => {
                    volatile_checks.push((Some(place.clone()), None, None));
                }
                K::PointerField { pointer, .. } | K::PointerAnonymousField { pointer, .. } => {
                    volatile_checks.push((None, Some((pointer, &node.ty)), None));
                }
                K::StaticAddress(_) => {
                    volatile_checks.push((None, None, Some(&node.ty)));
                    if tier >= PurityTier::P3 {
                        failure = Some("mutable static storage access is forbidden in P3".into());
                    }
                }
                K::DynCall(_) | K::DynCast(_) => {
                    failure = Some("dynamic trait dispatch is forbidden".into());
                }
                K::Intrinsic { .. } => match nir::intrinsics::checked(node) {
                    Ok(checked) => {
                        let op = checked.operation();
                        if op.is_platform() || op.is_x86_syscall() {
                            failure = Some("platform syscall intrinsic is forbidden".into());
                        } else if tier >= PurityTier::P2
                            && (matches!(
                                op,
                                Op::MemRawWrite
                                    | Op::MemPtrWrite
                                    | Op::MemVolatileRead
                                    | Op::MemVolatileWrite
                                    | Op::MemWriteUnaligned
                                    | Op::MemCopy
                                    | Op::MemCopyNonOverlapping
                                    | Op::MemSetBytes
                            ) || op.is_x86_simd_store())
                        {
                            failure = Some("memory write intrinsic is forbidden in P2/P3".into());
                        }
                    }
                    Err(_) => {
                        failure = Some("unchecked intrinsic is forbidden".into());
                    }
                },
                K::Call { callee, .. } => match &unwrap_unsafe_scope(callee).kind {
                    K::Function(id) => fn_callees.push((*id, Vec::new(), &callee.ty)),
                    K::FunctionInstance {
                        declaration,
                        arguments,
                    } => fn_callees.push((*declaration, arguments.clone(), &callee.ty)),
                    K::Closure { body, .. } => closure_callees.push(body.as_ref()),
                    K::TraitMethod { .. } => trait_callees.push(unwrap_unsafe_scope(callee)),
                    K::Local(binding) => {
                        if let Some(target) = local_closures.get(binding)
                            && let K::Closure { body, .. } = &target.kind
                        {
                            closure_callees.push(body.as_ref());
                        } else if !is_pure_indirect_callee(&callee.ty) {
                            failure =
                                Some("indirect call to non-pure function is forbidden".into());
                        }
                    }
                    _ => {
                        if !is_pure_indirect_callee(&callee.ty) {
                            failure =
                                Some("indirect call to non-pure function is forbidden".into());
                        }
                    }
                },
                _ => {}
            }
            Ok(())
        });
        visit_res.map_err(|e| format!("purity verification budget exhausted: {e:?}"))?;
        if let Some(msg) = failure {
            return Err(msg);
        }
        for (place, ptr_access, ty) in volatile_checks {
            if let Some(place) = place
                && self.place_is_volatile(&place)
            {
                return Err("volatile storage access is forbidden".into());
            }
            if let Some((ptr, pointee_ty)) = ptr_access
                && self.pointer_access_is_volatile(ptr, pointee_ty)
            {
                return Err("volatile pointer access is forbidden".into());
            }
            if let Some(ty) = ty
                && self.type_is_volatile(ty)
            {
                return Err("volatile storage access is forbidden".into());
            }
        }
        for body in closure_callees {
            self.verify_tier_expr(body, tier, visited, depth + 1)?;
        }
        for trait_callee in trait_callees {
            if let Ok(method) = self.method_callees.select_behavior_in_source(
                self.package,
                Some(::materialization::DeclarationSource::Prepared(
                    &self.declaration_catalog,
                )),
                trait_callee,
                &mut self.fuel,
            ) && let K::FunctionInstance {
                declaration,
                arguments,
            } = method.kind
            {
                if let Some((callee_fn, _)) = self.package.runtime_body(declaration, &arguments) {
                    self.verify_tier_function(callee_fn, tier, visited, depth + 1)?;
                } else if !trait_callee.ty.is_pure_callable()
                    && declared_purity_tier(self.package, declaration)?.is_none_or(|t| t < tier)
                {
                    return Err("calls trait method below required purity tier".into());
                }
            } else if !is_pure_indirect_callee(&trait_callee.ty) {
                let promised = matches!(
                    trait_callee.kind,
                    K::TraitMethod { interface, member, .. }
                        if self.package.traits.iter()
                            .find(|t| t.declaration == interface)
                            .and_then(|t| t.methods.iter().find(|m| m.declaration == member))
                            .is_some_and(|m| m.pure && !m.signature.is_comptime_callable())
                );
                if !promised {
                    return Err("trait method call below required purity tier".into());
                }
            }
        }
        for (id, args, callee_ty) in fn_callees {
            if let Some((callee_fn, _)) = self.package.runtime_body(id, &args) {
                self.verify_tier_function(callee_fn, tier, visited, depth + 1)?;
            } else if !callee_ty.is_pure_callable()
                && declared_purity_tier(self.package, id)?.is_none_or(|t| t < tier)
            {
                return Err("calls external function below required purity tier".into());
            }
        }
        Ok(())
    }
}

pub fn validate_runtime_promises(package: &n::Package, protocols: &Protocols) -> Result<(), Error> {
    validate_runtime_promises_incremental(
        package,
        protocols,
        &crate::flow::VerifiedUpstream::default(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PurityTier {
    P0,
    P1,
    P2,
    P3,
    P4,
    P5,
}

impl PurityTier {
    fn from_symbol(symbol: &str) -> Option<Self> {
        match symbol {
            "p0" => Some(Self::P0),
            "p1" => Some(Self::P1),
            "p2" => Some(Self::P2),
            "p3" => Some(Self::P3),
            "p4" => Some(Self::P4),
            "p5" => Some(Self::P5),
            _ => None,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::P0 => "p0",
            Self::P1 => "p1",
            Self::P2 => "p2",
            Self::P3 => "p3",
            Self::P4 => "p4",
            Self::P5 => "p5",
        }
    }
}

impl std::fmt::Display for PurityTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "(purity-tier {})", self.as_str())
    }
}

fn declared_purity_tier(
    package: &n::Package,
    declaration: DeclarationId,
) -> Result<Option<PurityTier>, String> {
    let attrs = package
        .definition_attributes
        .lookup(declaration)
        .map_err(|_| "pending definition attributes prevent purity verification".to_string())?;
    let Some(Term::NominalValue { fields, .. }) = attrs else {
        return Ok(None);
    };
    for entry in fields.iter().rev() {
        if let Some((Some("__flurry_purity"), _, value)) = nir::objects::entry_parts(entry) {
            let Term::Symbol(symbol) = value else {
                return Err("__flurry_purity attribute value must be a Symbol".into());
            };
            let tier = PurityTier::from_symbol(symbol.as_ref()).ok_or_else(|| {
                format!("unsupported __flurry_purity tier `{symbol}`; expected p0..p5")
            })?;
            return Ok(Some(tier));
        }
    }
    Ok(None)
}

fn is_pure_closure_type(ty: &Term) -> bool {
    ty.is_pure_callable()
        || matches!(ty, Term::Closure { signature, .. } if signature.is_pure_callable())
}

fn is_pure_indirect_callee(ty: &Term) -> bool {
    ty.is_pure_callable()
        && matches!(
            ty.callable_signature(),
            Term::Function { result, .. }
                if !matches!(result.as_ref(), Term::Computation { effects, .. } if !effects.is_empty())
        )
}

fn body_contains_pure_closure(body: &n::Expr, mut fuel: usize) -> Result<bool, String> {
    let mut found = false;
    nir::visit::expression(body, &mut fuel, |node, _| {
        if matches!(node.kind, K::Closure { .. }) && is_pure_closure_type(&node.ty) {
            found = true;
        }
        Ok(())
    })
    .map_err(|e| format!("purity closure scan budget exhausted: {e:?}"))?;
    Ok(found)
}

fn collect_pure_closures<'a>(
    expr: &'a n::Expr,
    fuel: &mut usize,
    out: &mut Vec<&'a n::Expr>,
) -> Result<(), String> {
    nir::visit::expression(expr, fuel, |node, _| {
        if matches!(node.kind, K::Closure { .. }) && is_pure_closure_type(&node.ty) {
            out.push(node);
        }
        Ok(())
    })
    .map_err(|e| format!("purity closure scan budget exhausted: {e:?}"))
}

fn unwrap_unsafe_scope(mut expr: &n::Expr) -> &n::Expr {
    while let K::UnsafeScope(inner) | K::AssertReachability { value: inner, .. } = &expr.kind {
        expr = inner;
    }
    expr
}

fn local_place_root(mut expr: &n::Expr) -> Option<n::LocalId> {
    let mut remaining = 64usize;
    while remaining > 0 {
        remaining -= 1;
        match &expr.kind {
            K::UnsafeScope(inner)
            | K::Field { value: inner, .. }
            | K::AnonymousField { value: inner, .. }
            | K::NewtypeConvert(inner) => expr = inner,
            K::Local(binding) => return Some(*binding),
            _ => return None,
        }
    }
    None
}

fn callee_place(mut expr: &n::Expr) -> Option<CallablePlace> {
    let mut fields = Vec::new();
    let mut remaining = 64usize;
    while remaining > 0 {
        remaining -= 1;
        match &expr.kind {
            K::UnsafeScope(inner)
            | K::AssertReachability { value: inner, .. }
            | K::NewtypeConvert(inner) => expr = inner,
            K::Field { value, index, .. } | K::AnonymousField { value, index, .. } => {
                fields.push(*index);
                expr = value;
            }
            K::Local(binding) => {
                fields.reverse();
                return Some(CallablePlace {
                    binding: *binding,
                    fields,
                });
            }
            _ => return None,
        }
    }
    None
}

fn is_local_place_expr(expr: &n::Expr, local_declared: &BTreeSet<n::LocalId>) -> bool {
    local_place_root(expr).is_some_and(|binding| local_declared.contains(&binding))
}

fn is_private_local_pointer(
    mut expr: &n::Expr,
    private_ptrs: &BTreeSet<n::LocalId>,
    local_declared: &BTreeSet<n::LocalId>,
) -> bool {
    let mut remaining = 64usize;
    while remaining > 0 {
        remaining -= 1;
        match &expr.kind {
            K::UnsafeScope(inner)
            | K::PointerField { pointer: inner, .. }
            | K::PointerAnonymousField { pointer: inner, .. }
            | K::NewtypeConvert(inner) => expr = inner,
            K::AddressOf(target) => return is_local_place_expr(target, local_declared),
            K::Local(binding) => return private_ptrs.contains(binding),
            _ => return false,
        }
    }
    false
}

fn signature_has_unclosed_effects(signature: &Term) -> bool {
    matches!(
        signature.callable_signature(),
        Term::Function { result, .. }
            if matches!(result.as_ref(), Term::Computation { effects, .. } if !effects.is_empty())
    )
}

fn verify_pure_closures_in_expr(
    analysis: &mut Analysis<'_>,
    package: &n::Package,
    expr: &n::Expr,
    owner_label: &str,
    scan_fuel: usize,
    fallback_source: n::SourceRange,
) -> Result<(), Error> {
    let mut closures = Vec::new();
    let mut fuel = scan_fuel.max(PER_FUNCTION_FUEL);
    collect_pure_closures(expr, &mut fuel, &mut closures)
        .map_err(|msg| error(fallback_source, msg))?;
    for closure_expr in closures {
        analysis.fuel = PER_FUNCTION_FUEL;
        let closure_source = closure_expr
            .source
            .original(&package.expansion_sources)
            .unwrap_or(closure_expr.source);
        let mut snapshot = BehaviorCode::plain(closure_expr.clone());
        if let K::Closure { captures, .. } = &closure_expr.kind {
            for capture in captures {
                if let Some(init) = &capture.value
                    && matches!(
                        unwrap_unsafe_scope(init).kind,
                        K::Function(_) | K::FunctionInstance { .. }
                    )
                    && let Some(key) =
                        analysis.code_key(&BehaviorCode::plain(unwrap_unsafe_scope(init).clone()))
                {
                    snapshot
                        .captures
                        .insert(code_root(capture.binding), vec![key]);
                }
            }
        }
        if analysis.closure(&snapshot, &BTreeMap::new(), 0).is_none() {
            return Err(Error {
                source: closure_source,
                message: format!(
                    "pure closure in `{owner_label}` lacks P4 evidence for its calls, storage or resource behavior"
                ),
            });
        }
    }
    Ok(())
}

/// Incremental version of [`validate_runtime_promises`] that skips re-checking
/// bodies of functions already in `verified.functions` while keeping all
/// declarations and signatures visible to downstream callers.
pub fn validate_runtime_promises_incremental(
    package: &n::Package,
    protocols: &Protocols,
    verified: &crate::flow::VerifiedUpstream,
) -> Result<(), Error> {
    validate_runtime_promises_incremental_with_optional_catalog(package, protocols, verified, None)
}

/// Like [`validate_runtime_promises_incremental`], reusing an already-prepared
/// [`BorrowedCatalog`](type_resolution::dispatch::BorrowedCatalog) so declaration
/// theory and the implementation index are not rebuilt per pass.
pub fn validate_runtime_promises_incremental_with_catalog<'a>(
    package: &'a n::Package,
    protocols: &Protocols,
    verified: &crate::flow::VerifiedUpstream,
    catalog: &'a ::type_resolution::dispatch::BorrowedCatalog<'a>,
) -> Result<(), Error> {
    validate_runtime_promises_incremental_with_optional_catalog(
        package,
        protocols,
        verified,
        Some(catalog),
    )
}

fn validate_runtime_promises_incremental_with_optional_catalog<'a>(
    package: &'a n::Package,
    protocols: &Protocols,
    verified: &crate::flow::VerifiedUpstream,
    shared_catalog: Option<&'a ::type_resolution::dispatch::BorrowedCatalog<'a>>,
) -> Result<(), Error> {
    let prep_fuel = package_preparation_fuel(package);
    let mut targets = Vec::new();
    for function in &package.functions {
        if function.phase != n::FunctionPhase::Runtime
            || verified.functions.contains(&function.declaration)
        {
            continue;
        }
        let source = function
            .body
            .source
            .original(&package.expansion_sources)
            .unwrap_or(function.body.source);
        let declared_tier = declared_purity_tier(package, function.declaration)
            .map_err(|msg| error(source, msg))?;
        let has_pure_closures = body_contains_pure_closure(&function.body, prep_fuel)
            .map_err(|msg| error(source, msg))?;
        if function.pure || declared_tier.is_some() || has_pure_closures {
            targets.push((function, declared_tier, has_pure_closures, source));
        }
    }
    let mut static_targets = Vec::new();
    for static_item in &package.statics {
        if verified.packages.contains(&static_item.declaration.package) {
            continue;
        }
        let Some(init) = &static_item.initializer else {
            continue;
        };
        let source = init
            .source
            .original(&package.expansion_sources)
            .unwrap_or(init.source);
        if body_contains_pure_closure(init, prep_fuel).map_err(|msg| error(source, msg))? {
            static_targets.push((static_item, init, source));
        }
    }
    let Some(first_source) = targets
        .first()
        .map(|(_, _, _, source)| *source)
        .or_else(|| static_targets.first().map(|(_, _, source)| *source))
    else {
        return Ok(());
    };
    let mut analysis = Analysis::with_fuel_and_catalog(package, false, prep_fuel, shared_catalog);
    analysis.protocols = protocols.clone();
    let Some(parameter_sorts) = analysis.parameter_sorts.clone() else {
        return Err(error(
            first_source,
            "invalid declaration parameter sorts in purity analysis",
        ));
    };
    let mut catalog_budget = crate::ptc::Budget {
        steps: prep_fuel,
        ..Default::default()
    };
    let _ = analysis.declaration_catalog.prepare(&mut catalog_budget);
    let mut theory_steps = prep_fuel;
    let _ = analysis
        .declaration_catalog
        .package_context(&mut theory_steps);
    if protocols.drop.is_some() {
        // Prepare and cache the immutable resource world under package-scaled fuel
        // before assigning an independent budget to each runtime pure function.
        analysis.fuel = prep_fuel;
        let _ = analysis.resource_world_parts();
    }
    let mut index_fuel = prep_fuel;
    analysis.declarations.warm_indexes(&mut index_fuel);
    for (static_item, init, source) in static_targets {
        verify_pure_closures_in_expr(
            &mut analysis,
            package,
            init,
            &static_item.name,
            prep_fuel,
            source,
        )?;
    }
    let mut visited_p5 = BTreeSet::new();
    let mut active_p5 = BTreeSet::new();
    let mut visited_tiers: BTreeMap<PurityTier, BTreeSet<DeclarationId>> = BTreeMap::new();
    for (function, declared_tier, has_pure_closures, source) in targets {
        if has_pure_closures {
            verify_pure_closures_in_expr(
                &mut analysis,
                package,
                &function.body,
                &function.name,
                prep_fuel,
                source,
            )?;
        }
        let requires_p4 = function.pure || declared_tier.is_some_and(|tier| tier >= PurityTier::P4);
        if requires_p4 {
            analysis.fuel = PER_FUNCTION_FUEL;
            let types = function
                .type_parameters
                .iter()
                .map(|declaration| Term::Rigid {
                    declaration: *declaration,
                    sort: parameter_sorts
                        .get(declaration)
                        .copied()
                        .unwrap_or(Sort::Type),
                })
                .collect::<Vec<_>>();
            let cases = type_domains::cases(function, &types, &mut analysis.fuel);
            let valid = if let Some(cases) = cases {
                cases.iter().all(|types| {
                    analysis.fuel = PER_FUNCTION_FUEL;
                    analysis.function(function.declaration, types, 0)
                })
            } else {
                analysis.fuel = PER_FUNCTION_FUEL;
                analysis.function(function.declaration, &types, 0)
            };
            if !valid {
                let message = match declared_tier {
                    Some(tier) if tier >= PurityTier::P4 && !function.pure => format!(
                        "function `{}` violates `^attrs.purity.{}` (lacks P4 evidence for its calls, storage or resource behavior)",
                        function.name,
                        tier.as_str()
                    ),
                    _ => format!(
                        "runtime pure function `{}` lacks P4 evidence for its calls, storage or resource behavior",
                        function.name
                    ),
                };
                return Err(Error { source, message });
            }
        }
        if declared_tier == Some(PurityTier::P5) {
            analysis.fuel = PER_FUNCTION_FUEL;
            if let Err(reason) =
                analysis.verify_p5_behavior(function, &mut visited_p5, &mut active_p5)
            {
                return Err(Error {
                    source,
                    message: format!(
                        "function `{}` violates `^attrs.purity.p5` ({reason})",
                        function.name
                    ),
                });
            }
        } else if let Some(tier @ (PurityTier::P1 | PurityTier::P2 | PurityTier::P3)) =
            declared_tier
        {
            let visited = visited_tiers.entry(tier).or_default();
            analysis.fuel = PER_FUNCTION_FUEL;
            if let Err(reason) = analysis.verify_tier_footprint(function, tier, visited) {
                return Err(Error {
                    source,
                    message: format!(
                        "function `{}` violates `^attrs.purity.{}` ({reason})",
                        function.name,
                        tier.as_str()
                    ),
                });
            }
        }
    }
    Ok(())
}

type ResourceWorld = std::sync::Arc<(
    crate::ptc::Context,
    std::sync::Arc<crate::implementation::Index>,
)>;

#[derive(Clone)]
enum CatalogRef<'a> {
    Borrowed(&'a ::type_resolution::dispatch::BorrowedCatalog<'a>),
    Owned(std::rc::Rc<::type_resolution::dispatch::BorrowedCatalog<'a>>),
}

impl<'a> std::ops::Deref for CatalogRef<'a> {
    type Target = ::type_resolution::dispatch::BorrowedCatalog<'a>;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(catalog) => catalog,
            Self::Owned(catalog) => catalog,
        }
    }
}

struct Analysis<'a> {
    package: &'a n::Package,
    method_callees: crate::memory::MethodCallees,
    protocols: Protocols,
    // Only immutable declarations are shared; each query supplies its own assumptions.
    resource_world: Option<ResourceWorld>,
    declaration_catalog: CatalogRef<'a>,
    functions: std::rc::Rc<BTreeMap<DeclarationId, &'a n::Function>>,
    tuple_heads: std::rc::Rc<BTreeMap<DeclarationId, &'a nir::normal_forms::Head>>,
    declarations: std::rc::Rc<crate::declarations::Metadata<'a>>,
    parameter_sorts: Option<std::sync::Arc<BTreeMap<DeclarationId, Sort>>>,
    staged_parameters: std::rc::Rc<BTreeSet<n::LocalId>>,
    finite: bool,
    finite_loop_breaks: BTreeSet<n::LocalId>,
    resource_scope: bool,
    callables: BTreeMap<CallablePlace, Codes>,
    // Frame-local aliases to owned places. Assignments widen target sets; bindings
    // crossing loop backedges are closed to a fixed point before acceptance.
    // Storage liveness and Copy delivery remain resource-verifier obligations.
    private_addresses: BTreeMap<n::LocalId, Vec<n::Expr>>,
    closures: Codes,
    result_code: Option<Codes>,
    result_addresses: Option<Vec<n::Expr>>,
    result_fields: BTreeMap<Vec<usize>, Codes>,
    // Lookup/memo tables containing `Term` (`Term: Eq + Hash`, not `Ord`).
    active: HashSet<Key>,
    proven: HashMap<Key, bool>,
    assumption_free_copy_types: HashSet<Term>,
    fuel: usize,
}

impl<'a> Analysis<'a> {
    #[cfg(test)]
    fn new(package: &'a n::Package, finite: bool) -> Self {
        Self::with_fuel(package, finite, PER_FUNCTION_FUEL)
    }

    fn with_fuel(package: &'a n::Package, finite: bool, fuel: usize) -> Self {
        Self::with_fuel_and_catalog(package, finite, fuel, None)
    }

    fn with_fuel_and_catalog(
        package: &'a n::Package,
        finite: bool,
        mut fuel: usize,
        shared_catalog: Option<&'a ::type_resolution::dispatch::BorrowedCatalog<'a>>,
    ) -> Self {
        let declarations = std::rc::Rc::new(crate::declarations::Metadata::new(Some(package)));
        let parameter_sorts = declarations.sorts(&mut fuel).ok().cloned();
        let mut staged_parameters = BTreeSet::new();
        for function in &package.functions {
            let Term::Function { parameters, .. } = function.signature.callable_signature() else {
                continue;
            };
            for (binding, parameter) in function.parameters.iter().zip(parameters) {
                if fuel == 0 {
                    break;
                }
                fuel -= 1;
                if parameter.sort != Sort::Runtime {
                    staged_parameters.insert(*binding);
                }
            }
        }
        let declaration_catalog = match shared_catalog {
            Some(catalog) => CatalogRef::Borrowed(catalog),
            None => CatalogRef::Owned(std::rc::Rc::new(
                ::type_resolution::dispatch::BorrowedCatalog::new(package),
            )),
        };
        Self {
            finite_loop_breaks: BTreeSet::new(),
            parameter_sorts,
            declarations,
            staged_parameters: std::rc::Rc::new(staged_parameters),
            package,
            method_callees: Default::default(),
            protocols: Protocols::default(),
            resource_world: None,
            declaration_catalog,
            functions: std::rc::Rc::new(
                package
                    .functions
                    .iter()
                    .map(|f| (f.declaration, f))
                    .collect(),
            ),
            tuple_heads: std::rc::Rc::new(
                package
                    .normal_forms
                    .iter()
                    .filter(|head| head.role == nir::normal_forms::Role::Tuple)
                    .map(|head| (head.declaration, head))
                    .collect(),
            ),
            finite,
            resource_scope: false,
            callables: BTreeMap::new(),
            private_addresses: BTreeMap::new(),
            closures: vec![],
            result_code: None,
            result_addresses: None,
            result_fields: BTreeMap::new(),
            active: HashSet::new(),
            proven: HashMap::new(),
            assumption_free_copy_types: HashSet::new(),
            fuel,
        }
    }

    pub(super) fn for_subcheck(&self, finite: bool, fuel: usize) -> Self {
        Self {
            finite_loop_breaks: BTreeSet::new(),
            parameter_sorts: self.parameter_sorts.clone(),
            declarations: self.declarations.clone(),
            staged_parameters: self.staged_parameters.clone(),
            package: self.package,
            method_callees: Default::default(),
            protocols: self.protocols.clone(),
            resource_world: self.resource_world.clone(),
            declaration_catalog: self.declaration_catalog.clone(),
            functions: self.functions.clone(),
            tuple_heads: self.tuple_heads.clone(),
            finite,
            resource_scope: false,
            callables: BTreeMap::new(),
            private_addresses: BTreeMap::new(),
            closures: vec![],
            result_code: None,
            result_addresses: None,
            result_fields: BTreeMap::new(),
            active: HashSet::new(),
            proven: HashMap::new(),
            assumption_free_copy_types: HashSet::new(),
            fuel,
        }
    }

    fn text_provenance(&self) -> crate::memory::TextProvenance {
        if self.finite {
            crate::memory::TextProvenance::Unchecked
        } else {
            crate::memory::TextProvenance::VerifiedByRegionAnalysis
        }
    }

    // Definition-side inputs need not have concrete values yet. A computation
    // closed over declared staged parameters retains their availability. This
    // is dependency evidence only: expression/call analysis below must still
    // prove finite behavior, and phase validation owns stage correctness.
    fn has_staged_input_evidence(&mut self, value: &n::Expr) -> bool {
        let Ok(inputs) = nir::free_bindings::collect(value, &mut self.fuel) else {
            return false;
        };
        if !inputs.is_subset(&self.staged_parameters) {
            return false;
        }
        if !inputs.is_empty() {
            return true;
        }
        let mut has_rigid = false;
        let visited = nir::visit::expression(value, &mut self.fuel, |node, fuel| {
            if let K::TypeValue(ty) = &node.kind {
                let mut rigids = BTreeSet::new();
                nir::type_computations::rigid_declarations_bounded(ty, fuel, &mut rigids).map_err(
                    |_| nir::visit::Error::Budget("purity rigid type inspection budget exhausted"),
                )?;
                if !rigids.is_empty() {
                    has_rigid = true;
                }
            }
            Ok(())
        });
        visited.is_ok() && has_rigid
    }

    fn default_expression(&mut self, value: &n::Expr) -> bool {
        if self.protocols.drop.is_none() {
            return self.expression(value, &mut BTreeSet::new(), false, 0);
        }
        // Observation alone can certify calls delivering owned results with
        // richer memory representations than the synthetic boundary handles.
        // Keep this proof independent: a failed attempt must not leak callable
        // or resource assumptions into the temporary-owning path below.
        let Some(remaining) = self.fuel.checked_sub(self.staged_parameters.len()) else {
            self.fuel = 0;
            return false;
        };
        self.fuel = remaining;
        let mut observation = self.for_subcheck(self.finite, self.fuel);
        let observed = observation.expression(value, &mut BTreeSet::new(), false, 0);
        self.fuel = observation.fuel;
        if observed {
            return true;
        }
        let Ok(free) = nir::free_bindings::collect(value, &mut self.fuel) else {
            return false;
        };
        let mut types = BTreeMap::new();
        if nir::visit::expression(value, &mut self.fuel, |node, fuel| {
            crate::memory::bound_type(&node.ty, fuel)?;
            match &node.kind {
                K::Assign { place, .. }
                | K::BitAssign { place, .. }
                | K::BitUpdate { place, .. }
                    if free.contains(&place.root) =>
                {
                    return Err("default cannot mutate an external binding".into());
                }
                _ => {}
            }
            if let K::Local(binding) = &node.kind {
                if free.contains(binding) {
                    if types.get(binding).is_some_and(|ty| *ty != &node.ty) {
                        return Err("default binding type mismatch".into());
                    }
                    types.insert(*binding, &node.ty);
                }
            }
            Ok(())
        })
        .is_err()
        {
            return false;
        }
        // A synthetic resource boundary may own fresh argument temporaries,
        // but must not acquire a caller's affine owner. Preserve the existing
        // observation-only path for non-Copy external runtime bindings; staged
        // parameters carry compile-time inputs and need no runtime Copy witness.
        let runtime_input_types: Vec<&Term> = types
            .iter()
            .filter(|(binding, _)| !self.staged_parameters.contains(binding))
            .map(|(_, ty)| *ty)
            .collect();
        if types.len() != free.len()
            || !self.default_inputs_are_copy(runtime_input_types.into_iter())
        {
            return self.expression(value, &mut BTreeSet::new(), false, 0);
        }
        let declaration = DeclarationId {
            package: u64::MAX,
            local: u32::MAX,
        };
        if self.functions.contains_key(&declaration) {
            return false;
        }
        let mut fuel = self.fuel as u64;
        let bounded = nir::copy_budget::charge_expression(value, &mut fuel).is_ok();
        self.fuel = fuel as usize;
        if !bounded {
            return false;
        }
        let function = n::Function {
            interface: nir::program::FunctionDeclaration {
                source: value.source,
                declaration,
                name: "default-observation".into(),
                phase: n::FunctionPhase::Runtime,
                inline: false,
                pure: false,
                is_unsafe: false,
                type_parameters: vec![],
                parameters: types.keys().copied().collect(),
                env_parameters: vec![],
                defaults: vec![],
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
                signature: Term::Function {
                    parameters: types
                        .iter()
                        .map(|(binding, ty)| nir::Parameter {
                            sort: if self.staged_parameters.contains(binding) {
                                if matches!(ty, Term::Primitive(P::Type)) {
                                    Sort::Type
                                } else {
                                    Sort::ComptimeValue
                                }
                            } else {
                                Sort::Runtime
                            },
                            ty: (*ty).clone(),
                        })
                        .collect(),
                    result: Box::new(value.ty.clone()),
                },
            },
            body: value.clone(),
            runtime_deliveries: Default::default(),
        };
        let previous_scope = std::mem::replace(&mut self.resource_scope, true);
        let valid = self.expression(value, &mut free.clone(), false, 0);
        self.resource_scope = previous_scope;
        valid && self.transfer_cleanup_is_pure(&function, &BTreeMap::new())
    }

    fn resource_world_parts(&mut self) -> Option<ResourceWorld> {
        self.fuel = self.fuel.checked_sub(1)?;
        if let Some(world) = &self.resource_world {
            return Some(world.clone());
        }
        let context = self
            .declaration_catalog
            .package_context(&mut self.fuel)
            .ok()?;
        // Use the completed-package construction contract shared by dispatch.
        // Each failed insertion consumes this same allowance; no fresh budget
        // or partially prepared world becomes visible to later observations.
        let mut budget = crate::ptc::Budget {
            steps: self.fuel,
            ..Default::default()
        };
        let index = self.declaration_catalog.index(&mut budget);
        self.fuel = budget.steps;
        let index = index.ok()?;
        let world = std::sync::Arc::new((context, index));
        self.resource_world = Some(world.clone());
        Some(world)
    }

    fn default_inputs_are_copy<'t>(&mut self, types: impl Iterator<Item = &'t Term>) -> bool {
        let types: Vec<_> = types.filter(|ty| !self.copy_type(ty)).collect();
        if types.is_empty() {
            return true;
        }
        let (Some(copy), Some(drop)) = (self.protocols.copy, self.protocols.drop) else {
            return false;
        };
        let Some(world_parts) = self.resource_world_parts() else {
            return false;
        };
        let (context, index) = world_parts.as_ref();
        let world = crate::capabilities::World {
            index,
            context,
            traits: &self.package.traits,
            implementations: &self.package.implementations,
            assumptions: &[],
        };
        types.into_iter().all(|ty| {
            crate::copy::acquire(
                self.package,
                &world,
                copy,
                drop,
                ty,
                crate::ptc::Budget {
                    steps: self.fuel,
                    ..Default::default()
                },
                &mut self.fuel,
            )
            .is_ok()
        })
    }

    fn copy_type_in_heads(
        tuple_heads: &BTreeMap<DeclarationId, &nir::normal_forms::Head>,
        ty: &Term,
    ) -> bool {
        // Pure comptime-only primitive domains (`Type`, `Integer`, `Float`,
        // `Symbol`) have no runtime cleanup identity or Drop responsibility in
        // either P3 or P4.
        fn inspect(
            ty: &Term,
            heads: &BTreeMap<DeclarationId, &nir::normal_forms::Head>,
            depth: usize,
        ) -> bool {
            if depth >= 128 {
                return false;
            }
            match ty {
                Term::Primitive(P::Type | P::Integer | P::Float | P::Symbol) => true,
                Term::Tuple(fields) => fields.iter().all(|ty| inspect(ty, heads, depth + 1)),
                Term::Record(fields) => fields.iter().all(|(_, ty)| inspect(ty, heads, depth + 1)),
                Term::NormalForm { head, .. } => heads
                    .get(head)
                    .and_then(|metadata| metadata.tuple_elements(ty))
                    .is_some_and(|fields| fields.iter().all(|ty| inspect(ty, heads, depth + 1))),
                _ => copy_scalar(ty),
            }
        }
        inspect(ty, tuple_heads, 0)
    }

    fn copy_type(&self, ty: &Term) -> bool {
        Self::copy_type_in_heads(&self.tuple_heads, ty)
    }

    fn type_is_volatile(&mut self, ty: &Term) -> bool {
        self.package.volatile_storage.type_is_volatile_in_nir(
            &self.package.structs,
            &self.package.newtypes,
            ty,
            &mut self.fuel,
        )
    }

    fn place_is_volatile(&mut self, place: &n::Place) -> bool {
        place.fields.iter().any(|(owner, index)| {
            matches!(
                owner,
                n::FieldOwner::Nominal(declaration)
                    if self
                        .package
                        .volatile_storage
                        .is_field_volatile(*declaration, *index)
            )
        })
    }

    fn pointer_access_is_volatile(&mut self, pointer: &n::Expr, pointee_ty: &Term) -> bool {
        if self.type_is_volatile(pointee_ty) {
            return true;
        }
        let mut cursor = pointer;
        let mut remaining = 64usize;
        while remaining > 0 {
            remaining -= 1;
            match &cursor.kind {
                K::PointerField {
                    pointer: inner,
                    declaration,
                    index,
                } => {
                    if self
                        .package
                        .volatile_storage
                        .is_field_volatile(*declaration, *index)
                    {
                        return true;
                    }
                    cursor = inner;
                }
                K::PointerAnonymousField { pointer: inner, .. } => {
                    cursor = inner;
                }
                _ => break,
            }
        }
        false
    }

    fn expression(
        &mut self,
        value: &n::Expr,
        private: &mut BTreeSet<n::LocalId>,
        returns: bool,
        depth: usize,
    ) -> bool {
        stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || {
            self.expression_inner(value, private, returns, depth)
        })
    }

    fn expression_inner(
        &mut self,
        value: &n::Expr,
        private: &mut BTreeSet<n::LocalId>,
        returns: bool,
        depth: usize,
    ) -> bool {
        self.result_code = None;
        self.result_addresses = None;
        self.result_fields.clear();
        let valid = self.check_expression(value, private, returns, depth);
        if !valid {
            self.result_fields.clear();
        }
        let addresses = self.result_addresses.take();
        self.result_addresses = if valid
            && !self.finite
            && matches!(
                crate::memory::pointer_representation(
                    Some(self.package),
                    &value.ty,
                    &mut self.fuel,
                ),
                Ok(Some(_))
            ) {
            match &value.kind {
                K::Local(_) | K::AddressOf(_) | K::ConstAddress { .. } => {
                    self.private_targets(value, private, depth + 1)
                }
                K::If { .. }
                | K::Match { .. }
                | K::Block { .. }
                | K::CallPreparation { .. }
                | K::PointerField { .. }
                | K::PointerAnonymousField { .. }
                | K::ReadPointer(_)
                | K::NewtypeConvert(_) => addresses,
                _ => None,
            }
        } else {
            None
        };
        let returned = self.result_code.take();
        self.result_code = if valid {
            match &value.kind {
                K::Function(_) | K::FunctionInstance { .. } => {
                    Some(vec![BehaviorCode::plain(value.clone())])
                }
                K::Closure { .. } => returned,
                K::Local(binding) => self
                    .callables
                    .get(&code_root(*binding))
                    .and_then(|codes| copy_codes(codes, &mut self.fuel)),
                K::Call { .. }
                | K::If { .. }
                | K::Match { .. }
                | K::Block { .. }
                | K::CallPreparation { .. }
                | K::Field { .. }
                | K::AnonymousField { .. }
                | K::NewtypeConvert(_)
                | K::ReadPointer(_) => returned,
                _ => None,
            }
        } else {
            None
        };
        if !matches!(
            value.kind,
            K::Local(_)
                | K::Record { .. }
                | K::Variant { .. }
                | K::OptionalPresent(_)
                | K::OptionalAbsent
                | K::ErrorConvert { .. }
                | K::Tuple(_)
                | K::Array(_)
                | K::AnonymousRecord { .. }
                | K::Object { .. }
                | K::Call { .. }
                | K::If { .. }
                | K::Match { .. }
                | K::Block { .. }
                | K::CallPreparation { .. }
                | K::Field { .. }
                | K::AnonymousField { .. }
                | K::NewtypeConvert(_)
                | K::ReadPointer(_)
        ) {
            self.result_fields.clear();
        }
        valid
    }

    fn install_code_keys(
        &mut self,
        place: &CallablePlace,
        ty: &Term,
        keys: &[CodeKey],
        source: n::SourceRange,
    ) -> bool {
        let Ok(ty) =
            crate::memory::owned_path_type(Some(self.package), ty, &place.fields, &mut self.fuel)
        else {
            return false;
        };
        let Some(codes) = keys
            .iter()
            .map(|key| self.code_value(key, &ty, source))
            .collect::<Option<Vec<_>>>()
        else {
            return false;
        };
        self.callables.insert(place.clone(), codes);
        true
    }

    fn take_code_fields(&mut self) -> BTreeMap<Vec<usize>, Codes> {
        let mut fields = std::mem::take(&mut self.result_fields);
        if let Some(codes) = self.result_code.take() {
            fields.insert(vec![], codes);
        }
        fields
    }

    fn set_code_fields(&mut self, mut fields: BTreeMap<Vec<usize>, Codes>) {
        self.result_code = fields.remove(&vec![]);
        self.result_fields = fields;
    }

    fn join_code_fields(
        &mut self,
        left: BTreeMap<Vec<usize>, Codes>,
        mut right: BTreeMap<Vec<usize>, Codes>,
    ) -> BTreeMap<Vec<usize>, Codes> {
        left.into_iter()
            .filter_map(|(path, codes)| {
                self.fuel = self.fuel.saturating_sub(path.len().saturating_add(1));
                self.join_codes(Some(codes), right.remove(&path))
                    .map(|codes| (path, codes))
            })
            .collect()
    }

    fn aggregate_code_fields(
        &mut self,
        fields: &[n::Expr],
        private: &mut BTreeSet<n::LocalId>,
        returns: bool,
        depth: usize,
    ) -> bool {
        let mut result = BTreeMap::new();
        for (index, field) in fields.iter().enumerate() {
            if !self.expression(field, private, returns, depth + 1) {
                return false;
            }
            for (mut path, codes) in self.take_code_fields() {
                let Some(fuel) = self.fuel.checked_sub(path.len().saturating_add(1)) else {
                    self.fuel = 0;
                    return false;
                };
                self.fuel = fuel;
                path.insert(0, index);
                result.insert(path, codes);
            }
        }
        self.set_code_fields(result);
        true
    }

    fn bind_code_pattern(
        &mut self,
        subject: Option<&Term>,
        pattern: &n::Pattern,
        fields: &BTreeMap<Vec<usize>, Codes>,
        addresses: Option<&[n::Expr]>,
        path: &mut Vec<usize>,
        private: &mut BTreeSet<n::LocalId>,
        depth: usize,
    ) -> bool {
        if depth >= 128 || self.fuel == 0 {
            return false;
        }
        self.fuel -= 1;
        match pattern {
            n::Pattern::Binding { binding, inner } | n::Pattern::Observe { binding, inner } => {
                let observation = matches!(pattern, n::Pattern::Observe { .. });
                // Observation subjects are fresh candidate-local aliases, not
                // exports. Analyze all extractor computations in their scope.
                if observation && private.contains(binding) {
                    return false;
                }
                private.insert(*binding);
                if path.is_empty() {
                    if let Some(addresses) = addresses {
                        let Some(targets) = self.copy_private_targets(addresses) else {
                            return false;
                        };
                        self.private_addresses.insert(*binding, targets);
                    } else {
                        self.private_addresses.remove(binding);
                    }
                }
                for (field, codes) in fields {
                    let Some(fuel) = self.fuel.checked_sub(field.len().saturating_add(1)) else {
                        self.fuel = 0;
                        return false;
                    };
                    self.fuel = fuel;
                    if !field.starts_with(path) {
                        continue;
                    }
                    let Some(codes) = copy_codes(codes, &mut self.fuel) else {
                        return false;
                    };
                    self.callables.insert(
                        CallablePlace {
                            binding: *binding,
                            fields: field[path.len()..].to_vec(),
                        },
                        codes,
                    );
                }
                let valid = self.bind_code_pattern(
                    subject,
                    inner,
                    fields,
                    addresses,
                    path,
                    private,
                    depth + 1,
                );
                if observation {
                    private.remove(binding);
                    self.private_addresses.remove(binding);
                    self.callables.retain(|place, _| place.binding != *binding);
                }
                valid
            }
            n::Pattern::Tuple(patterns)
            | n::Pattern::TypeTuple(patterns)
            | n::Pattern::NormalForm {
                arguments: patterns,
                ..
            }
            | n::Pattern::NominalType {
                fields: patterns, ..
            }
            | n::Pattern::Record {
                fields: patterns, ..
            }
            | n::Pattern::AnonymousRecord {
                fields: patterns, ..
            } => {
                for (index, pattern) in patterns.iter().enumerate() {
                    path.push(index);
                    let valid = self.bind_code_pattern(
                        subject,
                        pattern,
                        fields,
                        addresses,
                        path,
                        private,
                        depth + 1,
                    );
                    path.pop();
                    if !valid {
                        return false;
                    }
                }
                true
            }
            n::Pattern::OptionalPresent(inner) | n::Pattern::ErrorResult { inner, .. } => {
                let Some(subject) = subject else { return false };
                let Ok(ty) = crate::memory::owned_path_type(
                    Some(self.package),
                    subject,
                    path,
                    &mut self.fuel,
                ) else {
                    return false;
                };
                let Ok((tag, _, _)) = crate::memory::owned_variant_pattern(
                    Some(self.package),
                    pattern,
                    &ty,
                    &mut self.fuel,
                ) else {
                    return false;
                };
                path.extend([VARIANT_FIELD, tag, 0]);
                let valid = self.bind_code_pattern(
                    Some(subject),
                    inner,
                    fields,
                    addresses,
                    path,
                    private,
                    depth + 1,
                );
                path.truncate(path.len() - 3);
                valid
            }
            n::Pattern::Variant {
                index,
                fields: patterns,
                ..
            } => {
                path.extend([VARIANT_FIELD, *index]);
                for (field, pattern) in patterns.iter().enumerate() {
                    path.push(field);
                    let valid = self.bind_code_pattern(
                        subject,
                        pattern,
                        fields,
                        addresses,
                        path,
                        private,
                        depth + 1,
                    );
                    path.pop();
                    if !valid {
                        return false;
                    }
                }
                path.truncate(path.len() - 2);
                true
            }
            n::Pattern::Remap { pattern, bindings } => {
                if !self.bind_code_pattern(
                    subject,
                    pattern,
                    fields,
                    addresses,
                    path,
                    private,
                    depth + 1,
                ) {
                    return false;
                }
                let mut renamed = vec![];
                for (from, to) in bindings {
                    private.remove(from);
                    private.insert(*to);
                    for (place, codes) in &self.callables {
                        let Some(fuel) =
                            self.fuel.checked_sub(place.fields.len().saturating_add(1))
                        else {
                            self.fuel = 0;
                            return false;
                        };
                        self.fuel = fuel;
                        if place.binding != *from {
                            continue;
                        }
                        let Some(codes) = copy_codes(codes, &mut self.fuel) else {
                            return false;
                        };
                        renamed.push((
                            CallablePlace {
                                binding: *to,
                                fields: place.fields.clone(),
                            },
                            codes,
                        ));
                    }
                }
                let mut renamed_addresses = Vec::new();
                for (from, to) in bindings {
                    if let Some(targets) = self.private_addresses.remove(from) {
                        renamed_addresses.push((*to, targets));
                    }
                }
                self.private_addresses.extend(renamed_addresses);
                self.callables
                    .retain(|place, _| !bindings.iter().any(|(from, _)| *from == place.binding));
                self.callables.extend(renamed);
                true
            }
            n::Pattern::Or(patterns) => {
                let visible = self
                    .callables
                    .keys()
                    .map(|place| place.binding)
                    .collect::<BTreeSet<_>>();
                let visible_addresses = self
                    .private_addresses
                    .keys()
                    .copied()
                    .collect::<BTreeSet<_>>();
                let mut joined_addresses: Option<BTreeMap<n::LocalId, Vec<n::Expr>>> = None;
                let mut joined: Option<BTreeMap<CallablePlace, Codes>> = None;
                for pattern in patterns {
                    if self.code_pattern_absent(subject, pattern, fields, path, depth + 1) {
                        continue;
                    }
                    // Failed alternatives may have already changed private
                    // locals. Carry those widened facts into later alternatives.
                    if !self.bind_code_pattern(
                        subject,
                        pattern,
                        fields,
                        addresses,
                        path,
                        private,
                        depth + 1,
                    ) {
                        return false;
                    }
                    let mut keys = vec![];
                    for place in self.callables.keys() {
                        let Some(fuel) = self.fuel.checked_sub(place.fields.len() + 1) else {
                            self.fuel = 0;
                            return false;
                        };
                        self.fuel = fuel;
                        if !visible.contains(&place.binding) {
                            keys.push(place.clone());
                        }
                    }
                    let address_keys = self
                        .private_addresses
                        .keys()
                        .filter(|key| !visible_addresses.contains(key))
                        .copied()
                        .collect::<Vec<_>>();
                    let mut address_branch = BTreeMap::new();
                    for key in address_keys {
                        if let Some(targets) = self.private_addresses.remove(&key) {
                            address_branch.insert(key, targets);
                        }
                    }
                    joined_addresses = Some(match joined_addresses {
                        None => address_branch,
                        Some(previous) => {
                            let mut result = BTreeMap::new();
                            for (binding, targets) in previous {
                                if let Some(incoming) = address_branch.remove(&binding) {
                                    let Some(targets) =
                                        self.join_private_targets(targets, incoming)
                                    else {
                                        return false;
                                    };
                                    result.insert(binding, targets);
                                }
                            }
                            result
                        }
                    });
                    let mut branch = keys
                        .into_iter()
                        .filter_map(|key| self.callables.remove(&key).map(|value| (key, value)))
                        .collect::<BTreeMap<_, _>>();
                    joined = Some(match joined {
                        None => branch,
                        Some(previous) => previous
                            .into_iter()
                            .filter_map(|(place, codes)| {
                                self.join_codes(Some(codes), branch.remove(&place))
                                    .map(|codes| (place, codes))
                            })
                            .collect(),
                    });
                }
                self.private_addresses
                    .extend(joined_addresses.unwrap_or_default());
                self.callables.extend(joined.unwrap_or_default());
                self.fuel > 0
            }
            n::Pattern::Then { first, value, next } => {
                if !self.bind_code_pattern(
                    subject,
                    first,
                    fields,
                    addresses,
                    path,
                    private,
                    depth + 1,
                ) || (self.finite && !self.resource_scope && !self.copy_type(&value.ty))
                    || !self.expression(value, private, false, depth + 1)
                {
                    return false;
                }
                let computed = self.take_code_fields();
                let computed_addresses = self.result_addresses.take();
                self.bind_code_pattern(
                    Some(&value.ty),
                    next,
                    &computed,
                    computed_addresses.as_deref(),
                    &mut vec![],
                    private,
                    depth + 1,
                )
            }
            n::Pattern::Guard { pattern, condition } => {
                self.bind_code_pattern(
                    subject,
                    pattern,
                    fields,
                    addresses,
                    path,
                    private,
                    depth + 1,
                ) && self.copy_type(&condition.ty)
                    && self.expression(condition, private, false, depth + 1)
            }
            _ => true,
        }
    }

    fn code_pattern_absent(
        &mut self,
        subject: Option<&Term>,
        pattern: &n::Pattern,
        fields: &BTreeMap<Vec<usize>, Codes>,
        path: &mut Vec<usize>,
        depth: usize,
    ) -> bool {
        if depth >= 128 || self.fuel == 0 {
            self.fuel = 0;
            return false;
        }
        self.fuel -= 1;
        // A later failing subpattern cannot erase computations already executed
        // by an earlier field. Prune only observation-free structural patterns.
        fn structural(pattern: &n::Pattern, fuel: &mut usize, depth: usize) -> bool {
            if depth >= 128 || *fuel == 0 {
                *fuel = 0;
                return false;
            }
            *fuel -= 1;
            match pattern {
                n::Pattern::Then { .. } | n::Pattern::Guard { .. } | n::Pattern::Observe { .. } => {
                    false
                }
                n::Pattern::OptionalPresent(inner)
                | n::Pattern::ErrorResult { inner, .. }
                | n::Pattern::Binding { inner, .. }
                | n::Pattern::Remap { pattern: inner, .. } => structural(inner, fuel, depth + 1),
                n::Pattern::Tuple(fields)
                | n::Pattern::TypeTuple(fields)
                | n::Pattern::Or(fields)
                | n::Pattern::NormalForm {
                    arguments: fields, ..
                }
                | n::Pattern::NominalType { fields, .. }
                | n::Pattern::Record { fields, .. }
                | n::Pattern::AnonymousRecord { fields, .. }
                | n::Pattern::Variant { fields, .. } => fields
                    .iter()
                    .all(|field| structural(field, fuel, depth + 1)),
                _ => true,
            }
        }
        if !structural(pattern, &mut self.fuel, depth) {
            return false;
        }
        match pattern {
            n::Pattern::Binding { inner, .. }
            | n::Pattern::Guard { pattern: inner, .. }
            | n::Pattern::Remap { pattern: inner, .. } => {
                self.code_pattern_absent(subject, inner, fields, path, depth + 1)
            }
            n::Pattern::Variant { .. }
            | n::Pattern::OptionalPresent(_)
            | n::Pattern::ErrorResult { .. } => {
                let (tag, patterns) = match pattern {
                    n::Pattern::Variant { index, fields, .. } => (*index, fields.as_slice()),
                    n::Pattern::OptionalPresent(inner) | n::Pattern::ErrorResult { inner, .. } => {
                        let Some(subject) = subject else { return false };
                        let Ok(ty) = crate::memory::owned_path_type(
                            Some(self.package),
                            subject,
                            path,
                            &mut self.fuel,
                        ) else {
                            return false;
                        };
                        let Ok((tag, _, _)) = crate::memory::owned_variant_pattern(
                            Some(self.package),
                            pattern,
                            &ty,
                            &mut self.fuel,
                        ) else {
                            return false;
                        };
                        (tag, std::slice::from_ref(inner.as_ref()))
                    }
                    _ => unreachable!(),
                };
                let index = &tag;
                path.extend([VARIANT_FIELD, *index]);
                let absent = fields.iter().any(|(field, codes)| {
                    self.fuel = self.fuel.saturating_sub(field.len().saturating_add(1));
                    // A missing nested variant does not make its outer variant
                    // absent. Require a mandatory code leaf of this payload.
                    codes.is_empty()
                        && field.starts_with(path)
                        && !field[path.len()..].contains(&VARIANT_FIELD)
                });
                if absent {
                    path.truncate(path.len() - 2);
                    return true;
                }
                for (index, pattern) in patterns.iter().enumerate() {
                    path.push(index);
                    let absent =
                        self.code_pattern_absent(subject, pattern, fields, path, depth + 1);
                    path.pop();
                    if absent {
                        path.truncate(path.len() - 2);
                        return true;
                    }
                }
                path.truncate(path.len() - 2);
                false
            }
            n::Pattern::Tuple(patterns)
            | n::Pattern::NominalType {
                fields: patterns, ..
            }
            | n::Pattern::Record {
                fields: patterns, ..
            }
            | n::Pattern::AnonymousRecord {
                fields: patterns, ..
            } => {
                for (index, pattern) in patterns.iter().enumerate() {
                    path.push(index);
                    let absent =
                        self.code_pattern_absent(subject, pattern, fields, path, depth + 1);
                    path.pop();
                    if absent {
                        return true;
                    }
                }
                false
            }
            n::Pattern::Or(patterns) => {
                !patterns.is_empty()
                    && patterns.iter().all(|pattern| {
                        self.code_pattern_absent(subject, pattern, fields, path, depth + 1)
                    })
            }
            _ => false,
        }
    }

    #[inline(never)]
    fn error_conversion_behavior(
        &mut self,
        value: &n::Expr,
        private: &mut BTreeSet<n::LocalId>,
        returns: bool,
        depth: usize,
    ) -> bool {
        let K::ErrorConvert {
            conversion,
            value: inner,
        } = &value.kind
        else {
            unreachable!()
        };
        if nir::error_results::validate_conversion_with_layouts(
            *conversion,
            &inner.ty,
            &value.ty,
            &mut self.fuel,
            &mut |a, b| a == b,
            &|ty| {
                self.package
                    .normal_forms
                    .iter()
                    .find_map(|m| m.tuple_elements(ty))
            },
        )
        .is_err()
        {
            return false;
        }
        if !self.expression(inner, private, returns, depth + 1) {
            return false;
        }
        let source = self.take_code_fields();
        let Ok(layout) =
            crate::memory::code_result_bottom(Some(self.package), &value.ty, &mut self.fuel)
        else {
            return false;
        };
        let mut fields = layout
            .into_keys()
            .map(|path| (path, vec![]))
            .collect::<BTreeMap<_, _>>();
        if matches!(
            conversion,
            nir::error_results::Conversion::Embed | nir::error_results::Conversion::Product
        ) {
            let Ok(mapping) =
                crate::memory::error_tag_mapping(value, Some(self.package), &mut self.fuel)
            else {
                return false;
            };
            let Ok(source_layout) =
                crate::memory::code_result_bottom(Some(self.package), &inner.ty, &mut self.fuel)
            else {
                return false;
            };
            // Active leaves with unknown identity must stay unknown. Only
            // newly introduced, unreachable labels retain bottom evidence.
            for mut path in source_layout.into_keys() {
                if crate::memory::remap_error_path(&mut path, &mapping, &mut self.fuel).is_err() {
                    return false;
                }
                fields.remove(&path);
            }
            for (mut path, codes) in source {
                if crate::memory::remap_error_path(&mut path, &mapping, &mut self.fuel).is_err() {
                    return false;
                }
                fields.insert(path, codes);
            }
        } else {
            let Ok((_, Some(tag))) = crate::memory::owned_constructor(value, &mut self.fuel) else {
                return false;
            };
            fields.retain(|path, _| !path.starts_with(&[VARIANT_FIELD, tag]));
            for (path, codes) in source {
                let Some(fuel) = self.fuel.checked_sub(path.len() + 3) else {
                    return false;
                };
                self.fuel = fuel;
                let mut nested = vec![VARIANT_FIELD, tag, 0];
                nested.extend(path);
                fields.insert(nested, codes);
            }
        }
        self.set_code_fields(fields);
        true
    }

    fn check_expression(
        &mut self,
        value: &n::Expr,
        private: &mut BTreeSet<n::LocalId>,
        returns: bool,
        depth: usize,
    ) -> bool {
        if depth >= 128 || self.fuel == 0 {
            return false;
        }
        self.fuel -= 1;
        match &value.kind {
            K::Closure { captures, .. } => {
                if !self.supported_captures(captures) {
                    return false;
                }
                let Some(snapshot) =
                    self.initialize_captures(value, captures, private, returns, depth)
                else {
                    return false;
                };
                self.result_code = Some(vec![snapshot]);
                true
            }
            K::Block { statements, result } | K::CallPreparation { statements, result } => {
                let saved = private.clone();
                let visible_code = self
                    .callables
                    .keys()
                    .map(|place| place.binding)
                    .collect::<BTreeSet<_>>();
                let valid = statements.iter().all(|s| {
                    // A delivered owner may be a block result, never an
                    // implicitly discarded statement in finite defaults.
                    (!self.finite
                        || self.resource_scope
                        || self.copy_type(&s.ty)
                        || is_never(&s.ty))
                        && self.expression(s, private, returns, depth + 1)
                }) && result
                    .as_ref()
                    .is_none_or(|r| self.expression(r, private, returns, depth + 1));
                if result.is_none() {
                    self.result_code = None;
                    self.result_fields.clear();
                }
                *private = saved;
                self.private_addresses
                    .retain(|binding, _| private.contains(binding));
                self.callables
                    .retain(|binding, _| visible_code.contains(&binding.binding));
                valid
            }
            K::Let { binding, value } => {
                if (self.finite && !self.resource_scope && !self.copy_type(&value.ty))
                    || !self.expression(value, private, returns, depth + 1)
                {
                    return false;
                }
                if !self.finite {
                    if let Some(places) = self.result_addresses.take() {
                        self.private_addresses.insert(*binding, places);
                    }
                }
                for (fields, code) in self.take_code_fields() {
                    self.callables.insert(
                        CallablePlace {
                            binding: *binding,
                            fields,
                        },
                        code,
                    );
                }
                private.insert(*binding);
                true
            }
            K::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
            } => {
                if (self.finite && !self.resource_scope && !self.copy_type(&value.ty))
                    || !self.expression(value, private, returns, depth + 1)
                {
                    return false;
                }
                let fields = self.take_code_fields();
                let addresses = self.result_addresses.take();
                let outer_private = private.clone();
                let valid = self.bind_code_pattern(
                    Some(&value.ty),
                    pattern,
                    &fields,
                    addresses.as_deref(),
                    &mut vec![],
                    private,
                    depth + 1,
                ) && guard.as_ref().is_none_or(|guard| {
                    self.copy_type(&guard.ty) && self.expression(guard, private, returns, depth + 1)
                });
                valid
                    && otherwise.as_ref().is_none_or(|otherwise| {
                        is_never(&otherwise.ty)
                            && self.check_pattern_failure(
                                otherwise,
                                &outer_private,
                                returns,
                                depth + 1,
                            )
                    })
            }
            K::Local(binding) => {
                if self.type_is_volatile(&value.ty) {
                    return false;
                }
                let mut fields = BTreeMap::new();
                for (place, codes) in &self.callables {
                    if place.binding != *binding || place.fields.is_empty() {
                        continue;
                    }
                    let Some(fuel) = self.fuel.checked_sub(place.fields.len() + 1) else {
                        self.fuel = 0;
                        return false;
                    };
                    self.fuel = fuel;
                    let Some(codes) = copy_codes(codes, &mut self.fuel) else {
                        return false;
                    };
                    fields.insert(place.fields.clone(), codes);
                }
                self.result_fields = fields;
                !self.finite
                    || self.resource_scope
                    || self.staged_parameters.contains(binding)
                    || self.copy_type(&value.ty)
            }
            // A default's observation interval is this one finite evaluation.
            // Every transitive call is inspected below; pointer writes, external
            // events, unknown calls and observable cleanup remain inadmissible.
            // Resource validation separately establishes each load's live,
            // initialized target. Never promote this evidence to runtime P4 or
            // cache a computed value across calls/storage versions.
            K::ReadPointer(pointer) if !self.finite => {
                if self.pointer_access_is_volatile(pointer, &value.ty)
                    || !self.expression(pointer, private, returns, depth + 1)
                {
                    return false;
                }
                let Some(places) = self.result_addresses.take() else {
                    return false;
                };
                let mut joined = None;
                let mut targets = Some(Vec::new());
                for place in places {
                    if !self.expression(&place, private, returns, depth + 1) {
                        return false;
                    }
                    // A private pointer slot can contain an external address.
                    // Retain pointee evidence only when every possible slot
                    // contributes established private targets; unknown is sticky.
                    targets = match (targets, self.result_addresses.take()) {
                        (Some(previous), Some(incoming)) => {
                            self.join_private_targets(previous, incoming)
                        }
                        _ => None,
                    };
                    let fields = self.take_code_fields();
                    joined = Some(match joined {
                        None => fields,
                        Some(previous) => self.join_code_fields(previous, fields),
                    });
                }
                self.set_code_fields(joined.unwrap_or_default());
                self.result_addresses = targets;
                true
            }
            K::AddressOf(place) if !self.finite => {
                self.private_owned_place(place, private)
                    && self.expression(place, private, returns, depth + 1)
            }
            K::ConstAddress { value, .. } => {
                nir::free_bindings::collect(value, &mut self.fuel)
                    .ok()
                    .is_some_and(|free| free.is_empty())
                    && self.expression(value, private, returns, depth + 1)
            }
            // Flurry `static` globals are mutable shared runtime storage (`docs/resource-management/bindings.md`).
            // Immutable globals use `const` (`K::ConstAddress`), which is handled above.
            K::StaticAddress(_) => false,
            K::WritePointer {
                pointer,
                value: replacement,
            } if !self.finite => {
                if self.pointer_access_is_volatile(pointer, &replacement.ty)
                    || !self.expression(pointer, private, returns, depth + 1)
                {
                    return false;
                }
                let Some(places) = self.result_addresses.take() else {
                    return false;
                };
                if !places
                    .iter()
                    .all(|place| self.private_owned_place(place, private))
                {
                    return false;
                }
                // Data-only replacement cannot change callable identity or
                // pointer reachability. Resource analysis checks Copy legality,
                // cleanup responsibility and initialized storage separately.
                matches!(
                    crate::memory::data_representation(
                        Some(self.package),
                        &replacement.ty,
                        &mut self.fuel,
                    ),
                    Ok(true)
                ) && places
                    .iter()
                    .all(|place| self.expression(place, private, returns, depth + 1))
                    && self.expression(replacement, private, returns, depth + 1)
            }
            K::ReadPointer(pointer) if self.finite => {
                if self.pointer_access_is_volatile(pointer, &value.ty) {
                    return false;
                }
                // In a checked resource scope the transfer report establishes
                // Copy representation and target availability for nominal loads.
                if !(self.copy_type(&value.ty) || self.resource_scope)
                    || !matches!(&pointer.ty, Term::Pointer(inner) if **inner == value.ty)
                {
                    return false;
                }
                let mut cursor = pointer.as_ref();
                let mut place_depth = 0usize;
                while let K::PointerField { pointer: inner, .. }
                | K::PointerAnonymousField { pointer: inner, .. } = &cursor.kind
                {
                    if !matches!(&inner.ty, Term::Pointer(_)) || place_depth >= 128 {
                        return false;
                    }
                    cursor = inner;
                    place_depth += 1;
                }
                if let K::AddressOf(place) = &cursor.kind {
                    self.expression(place, private, returns, depth + 1)
                } else {
                    self.expression(pointer, private, returns, depth + 1)
                }
            }
            K::PointerField { pointer, .. } | K::PointerAnonymousField { pointer, .. } => {
                if !matches!(value.ty, Term::Pointer(_))
                    || !matches!(pointer.ty, Term::Pointer(_))
                    || !self.expression(pointer, private, returns, depth + 1)
                {
                    return false;
                }
                let addresses = self.result_addresses.take();
                self.result_addresses =
                    addresses.and_then(|places| self.project_private_targets(value, places));
                true
            }
            // Formation is compile-time work and can only produce an intrinsic
            // scalar float. Its generic annotation is not an owned runtime
            // value requiring a user Copy witness. Domain admission and actual
            // conversion remain mandatory before executable IIR publication.
            K::Literal(n::Literal::PendingInteger { spelling, .. }) => {
                let mut budget = comptime_runtime::Budget {
                    steps: self.fuel,
                    max_limbs: self.fuel,
                };
                let valid = comptime_runtime::Integer::parse_literal(spelling, &mut budget).is_ok();
                self.fuel = budget.steps;
                valid
            }
            K::Literal(n::Literal::PendingFloat { spelling, negative }) => {
                let mut budget = comptime_runtime::Budget {
                    steps: self.fuel,
                    max_limbs: self.fuel,
                };
                let valid =
                    nir::float_formation::FloatFormation::parse(spelling, *negative, &mut budget)
                        .is_ok();
                self.fuel = budget.steps;
                valid
            }
            // Forming a static text view is infallible and does not acquire an
            // external owner. This is construction evidence, not Str Copy evidence.
            K::Literal(n::Literal::String(_)) => value.ty == p(P::Str),
            K::ComptimeValue(_)
            | K::StagedValue(_)
            | K::TypeValue(_)
            | K::Literal(_)
            | K::Unit
            | K::AssociatedValue { .. } => self.copy_type(&value.ty),
            K::Assign {
                place,
                value: assigned,
            } => {
                if !private.contains(&place.root)
                    || self.place_is_volatile(place)
                    || self.type_is_volatile(&assigned.ty)
                    || (self.finite && !self.resource_scope && !self.copy_type(&assigned.ty))
                    || !self.expression(assigned, private, returns, depth + 1)
                {
                    return false;
                }
                if place.fields.is_empty() {
                    let incoming = self.result_addresses.take();
                    if let (Some(previous), Some(incoming)) =
                        (self.private_addresses.remove(&place.root), incoming)
                    {
                        let Some(joined) = self.join_private_targets(previous, incoming) else {
                            return false;
                        };
                        self.private_addresses.insert(place.root, joined);
                    }
                    // Missing evidence is sticky across later alternatives.
                }
                // Widen rather than choosing the last syntactically visited
                // branch. Unknown is sticky, including across loop backedges.
                let path = place
                    .fields
                    .iter()
                    .map(|(_, index)| *index)
                    .collect::<Vec<_>>();
                let mut replacement = self.take_code_fields();
                let affected = self
                    .callables
                    .keys()
                    .filter(|key| key.binding == place.root && key.fields.starts_with(&path))
                    .cloned()
                    .collect::<Vec<_>>();
                for key in affected {
                    let previous = self.callables.remove(&key);
                    let incoming = replacement.remove(&key.fields[path.len()..]);
                    if let Some(codes) = self.join_codes(previous, incoming) {
                        self.callables.insert(key, codes);
                    }
                }
                true
            }
            K::BitAssign {
                place,
                storage_type,
                value,
                ..
            } => {
                private.contains(&place.root)
                    && !self.place_is_volatile(place)
                    && !self.type_is_volatile(storage_type)
                    && self.copy_type(storage_type)
                    && self.expression(value, private, returns, depth + 1)
            }
            K::BitUpdate {
                place,
                storage_type,
                selections,
                value,
            } => {
                // Positions are computations too. Inspect every nested window
                // in preparation order before the payload. Bounds and storage
                // validity remain obligations of the program verification pass.
                private.contains(&place.root)
                    && !self.place_is_volatile(place)
                    && !self.type_is_volatile(storage_type)
                    && self.copy_type(storage_type)
                    && selections
                        .iter()
                        .flat_map(n::BitSelection::expressions)
                        .all(|input| self.expression(input, private, returns, depth + 1))
                    && self.expression(value, private, returns, depth + 1)
            }
            K::BitWindow {
                value: inner,
                start,
                end,
            } => {
                (self.copy_type(&value.ty) || is_never(&value.ty))
                    && self.expression(inner, private, returns, depth + 1)
                    && self.expression(start, private, returns, depth + 1)
                    && self.expression(end, private, returns, depth + 1)
            }
            K::BitIndex(inner, index) => {
                (self.copy_type(&value.ty) || is_never(&value.ty))
                    && self.expression(inner, private, returns, depth + 1)
                    && self.expression(index, private, returns, depth + 1)
            }
            K::Loop { identity, body } => {
                if self.finite {
                    // A Never body cannot fall through to the next iteration.
                    // Exclude explicit backedges too; all remaining operations
                    // still undergo finite analysis, including nested loops.
                    if !is_never(&body.ty)
                        || control::loop_may_continue(body, *identity, &mut self.fuel) != Ok(false)
                    {
                        return false;
                    }
                    let inserted = self.finite_loop_breaks.insert(*identity);
                    let valid = self.expression(body, private, returns, depth + 1);
                    if inserted {
                        self.finite_loop_breaks.remove(identity);
                    }
                    return valid;
                }
                if !self.loop_code_closure(body) {
                    return false;
                }
                self.loop_private_addresses(body, private, returns, depth + 1)
            }
            K::Break(identity) => !self.finite || self.finite_loop_breaks.contains(identity),
            K::Continue(_) => !self.finite,
            K::Return(value) => {
                returns
                    && value
                        .as_ref()
                        .is_none_or(|value| self.expression(value, private, returns, depth + 1))
            }
            K::If {
                condition,
                then_branch,
                else_branch,
            } => {
                if !self.copy_type(&condition.ty)
                    || !self.expression(condition, private, returns, depth + 1)
                    || !self.expression(then_branch, &mut private.clone(), returns, depth + 1)
                {
                    return false;
                }
                let left = self.take_code_fields();
                let left_addresses = self.result_addresses.take();
                let Some(branch) = else_branch else {
                    return true;
                };
                if !self.expression(branch, &mut private.clone(), returns, depth + 1) {
                    return false;
                }
                let right = self.take_code_fields();
                self.result_addresses =
                    left_addresses
                        .zip(self.result_addresses.take())
                        .map(|(mut left, right)| {
                            left.extend(right);
                            left
                        });
                let joined = self.join_code_fields(left, right);
                self.set_code_fields(joined);
                true
            }
            K::Match { value, arms } => {
                if (self.finite && !self.resource_scope && !self.copy_type(&value.ty))
                    || !self.expression(value, private, returns, depth + 1)
                {
                    return false;
                }
                let scrutinee = self.take_code_fields();
                let scrutinee_addresses = self.result_addresses.take();
                let visible = self
                    .callables
                    .keys()
                    .map(|place| place.binding)
                    .collect::<BTreeSet<_>>();
                let mut codes = None;
                let mut addresses = Some(Vec::new());
                for arm in arms {
                    let absent = self.code_pattern_absent(
                        Some(&value.ty),
                        &arm.pattern,
                        &scrutinee,
                        &mut vec![],
                        depth + 1,
                    );
                    if self.fuel == 0 {
                        return false;
                    }
                    if absent {
                        continue;
                    }
                    let mut arm_private = private.clone();
                    if !self.bind_code_pattern(
                        Some(&value.ty),
                        &arm.pattern,
                        &scrutinee,
                        scrutinee_addresses.as_deref(),
                        &mut vec![],
                        &mut arm_private,
                        depth + 1,
                    ) || !arm.guard.as_ref().is_none_or(|guard| {
                        self.copy_type(&guard.ty)
                            && self.expression(guard, &mut arm_private, returns, depth + 1)
                    }) || !self.expression(&arm.body, &mut arm_private, returns, depth + 1)
                    {
                        return false;
                    }
                    let result = self.take_code_fields();
                    addresses = addresses.zip(self.result_addresses.take()).map(
                        |(mut previous, incoming)| {
                            previous.extend(incoming);
                            previous
                        },
                    );
                    codes = Some(match codes {
                        None => result,
                        Some(previous) => self.join_code_fields(previous, result),
                    });
                    self.callables
                        .retain(|place, _| visible.contains(&place.binding));
                    self.private_addresses
                        .retain(|binding, _| private.contains(binding));
                }
                self.result_addresses = addresses.filter(|places| !places.is_empty());
                self.set_code_fields(codes.unwrap_or_default());
                true
            }
            K::Call {
                callee,
                arguments,
                env_arguments,
                ..
            } => {
                // Finite factories may deliver fresh owned values. Their
                // consumers still need explicit transfer/cleanup permission.
                let callee_place = if matches!(callee.kind, K::TraitMethod { .. }) {
                    None
                } else {
                    callee_place(callee)
                };
                let candidates = if matches!(callee.kind, K::TraitMethod { .. }) {
                    vec![BehaviorCode::plain(callee.as_ref().clone())]
                } else {
                    if !self.expression(callee, private, returns, depth + 1) {
                        return false;
                    }
                    let Some(candidates) = self.result_code.take() else {
                        if !self.finite && is_pure_indirect_callee(&callee.ty) {
                            return self.check_opaque_pure_call(
                                arguments,
                                env_arguments,
                                value,
                                private,
                                returns,
                                depth,
                            );
                        }
                        return false;
                    };
                    candidates
                };
                if candidates.is_empty() {
                    return false;
                }
                let mut inputs = BTreeMap::new();
                // Snapshot identities at each argument's preparation point.
                for arg in arguments {
                    let mut staged_arg = false;
                    if self.finite {
                        let Term::Function { parameters, .. } = callee.ty.callable_signature()
                        else {
                            return false;
                        };
                        let Some(parameter) = parameters.get(arg.parameter) else {
                            return false;
                        };
                        if parameter.sort != Sort::Runtime {
                            staged_arg = self.has_staged_input_evidence(&arg.value);
                            // A declaration's staged parameter has a value at
                            // invocation even when this definition-side proof
                            // does not know it. Inspect every callee branch;
                            // phase validation still owns actual availability.
                            if !staged_arg
                                && iir::staging::canonical_input_with_layouts(
                                    iir::staging::Layouts::from(self.package),
                                    &arg.value,
                                    &mut self.fuel,
                                )
                                .is_err()
                            {
                                return false;
                            }
                        }
                    }
                    if (self.finite
                        && !self.resource_scope
                        && !staged_arg
                        && !self.copy_type(&arg.value.ty))
                        || !self.expression(&arg.value, private, returns, depth + 1)
                    {
                        return false;
                    }
                    for (fields, codes) in self.take_code_fields() {
                        let Some(keys) = codes
                            .iter()
                            .map(|code| self.code_key(code))
                            .collect::<Option<Vec<_>>>()
                        else {
                            return false;
                        };
                        inputs.insert(
                            CallableInput {
                                parameter: arg.parameter,
                                fields,
                            },
                            keys,
                        );
                    }
                }
                if !env_arguments.is_empty() {
                    let Term::Function { parameters, .. } = callee.ty.callable_signature() else {
                        return false;
                    };
                    for (offset, env_arg) in env_arguments.iter().enumerate() {
                        if (self.finite && !self.resource_scope && !self.copy_type(&env_arg.ty))
                            || !self.expression(env_arg, private, returns, depth + 1)
                        {
                            return false;
                        }
                        for (fields, codes) in self.take_code_fields() {
                            let Some(keys) = codes
                                .iter()
                                .map(|code| self.code_key(code))
                                .collect::<Option<Vec<_>>>()
                            else {
                                return false;
                            };
                            inputs.insert(
                                CallableInput {
                                    parameter: parameters.len() + offset,
                                    fields,
                                },
                                keys,
                            );
                        }
                    }
                }
                let mut returned = None;
                let mut updated_candidates = Vec::with_capacity(candidates.len());
                for candidate in &candidates {
                    let Some(updated) = self.call_candidate(candidate, &inputs, value, depth + 1)
                    else {
                        return false;
                    };
                    updated_candidates.push(updated);
                    let result = self.take_code_fields();
                    returned = Some(match returned {
                        None => result,
                        Some(previous) => self.join_code_fields(previous, result),
                    });
                }
                if let Some(place) = callee_place
                    && updated_candidates != candidates
                {
                    self.callables.insert(place, updated_candidates);
                }
                self.set_code_fields(returned.unwrap_or_default());
                true
            }
            K::Field {
                value: inner,
                index,
                ..
            }
            | K::AnonymousField {
                value: inner,
                index,
                ..
            } => {
                if self.type_is_volatile(&value.ty)
                    || matches!(
                        &value.kind,
                        K::Field { declaration, index: field_idx, .. }
                            if self.package.volatile_storage.is_field_volatile(*declaration, *field_idx)
                    )
                {
                    return false;
                }
                if self.finite && !self.resource_scope {
                    if !self.copy_type(&value.ty) {
                        return false;
                    }
                    // Observing a Copy field need not copy an affine owner.
                    // Retain the existing direct-place observation allowance;
                    // no code identity is inferred from that owner's type.
                    if !self.copy_type(&inner.ty) {
                        return self.stable_place_read(value);
                    }
                }
                if !self.expression(inner, private, returns, depth + 1) {
                    return false;
                }
                let selected = self
                    .take_code_fields()
                    .into_iter()
                    .filter_map(|(path, codes)| {
                        (path.first() == Some(index)).then(|| (path[1..].to_vec(), codes))
                    })
                    .collect();
                self.set_code_fields(selected);
                true
            }
            // Constructing the delivered nominal value does not retire it.
            // Finite field calls are safe here when prior fields carry no
            // cleanup responsibility. Owned fields still need totality or
            // partial-construction cleanup evidence, not just stable calls.
            K::Record { fields, .. } | K::Object { fields, .. }
                if !self.finite
                    || self.resource_scope
                    || fields.iter().all(|field| self.copy_type(&field.ty)) =>
            {
                self.aggregate_code_fields(fields, private, returns, depth)
            }
            K::Variant { .. } | K::OptionalPresent(_) | K::OptionalAbsent => {
                let Ok((fields, Some(index))) =
                    crate::memory::owned_constructor(value, &mut self.fuel)
                else {
                    return false;
                };
                if self.finite
                    && !self.resource_scope
                    && !fields.iter().all(|field| self.copy_type(&field.ty))
                {
                    return false;
                }
                if !self.aggregate_code_fields(fields, private, returns, depth) {
                    return false;
                }
                let selected = self.take_code_fields();
                let Ok(layout) = crate::memory::code_result_bottom(
                    Some(self.package),
                    &value.ty,
                    &mut self.fuel,
                ) else {
                    return false;
                };
                let mut result = layout
                    .into_keys()
                    .filter(|path| !path.starts_with(&[VARIANT_FIELD, index]))
                    .map(|path| (path, vec![]))
                    .collect::<BTreeMap<_, _>>();
                for (path, codes) in selected {
                    let mut field = vec![VARIANT_FIELD, index];
                    field.extend(path);
                    result.insert(field, codes);
                }
                self.set_code_fields(result);
                true
            }
            K::Intrinsic { inputs, .. } => {
                nir::intrinsics::checked(value).is_ok_and(|binding| binding.operation().is_pure())
                    && inputs
                        .iter()
                        .all(|input| self.expression(input, private, returns, depth + 1))
            }
            K::UnsafeScope(inner) | K::AssertReachability { value: inner, .. } => {
                self.expression(inner, private, returns, depth + 1)
            }
            K::Discard(inner) => {
                (!self.finite
                    || self.resource_scope
                    || self.copy_type(&inner.ty)
                    || is_never(&inner.ty))
                    && self.expression(inner, private, returns, depth + 1)
            }
            K::ErrorConvert { .. } => {
                self.error_conversion_behavior(value, private, returns, depth)
            }
            K::NewtypeConvert(inner) => {
                let Ok(Some(conversion)) = nir::newtypes::conversion(
                    &self.package.newtypes,
                    &inner.ty,
                    &value.ty,
                    &[],
                    &mut self.fuel,
                ) else {
                    return false;
                };
                // A direct conversion transfers its payload. It neither copies
                // the nominal owner nor runs cleanup on the transferred value.
                if !self.expression(inner, private, returns, depth + 1) {
                    return false;
                }
                let mut fields = BTreeMap::new();
                for (mut path, codes) in self.take_code_fields() {
                    let Some(fuel) = self.fuel.checked_sub(path.len().saturating_add(1)) else {
                        return false;
                    };
                    self.fuel = fuel;
                    match conversion.direction() {
                        nir::newtypes::Direction::Wrap => path.insert(0, 0),
                        nir::newtypes::Direction::Unwrap => {
                            if path.first() != Some(&0) {
                                return false;
                            }
                            path.remove(0);
                        }
                    }
                    fields.insert(path, codes);
                }
                self.set_code_fields(fields);
                true
            }
            K::TypeKind { operand, .. }
            | K::TypeQualified { operand, .. }
            | K::TypeNotSized { operand } => {
                matches!(operand.kind, K::TypeValue(_)) && self.copy_type(&value.ty)
            }
            K::TypeLayout {
                query: nir::TypeLayoutQuery::FieldOffset,
                operand,
            } => {
                matches!(
                    &operand.kind,
                    K::Tuple(items) if items.len() == 2
                        && matches!(items[0].kind, K::TypeValue(_))
                        && self.expression(&items[1], private, returns, depth + 1)
                ) && self.copy_type(&value.ty)
            }
            K::TypeLayout { operand, .. } => {
                matches!(operand.kind, K::TypeValue(_)) && self.copy_type(&value.ty)
            }
            K::TypeHasField { subject, field }
            | K::TypeFieldType { subject, field }
            | K::StructFieldType { subject, field } => {
                matches!(subject.kind, K::TypeValue(_))
                    && self.expression(field, private, returns, depth + 1)
                    && self.copy_type(&value.ty)
            }
            K::FieldPtr { pointer, field } => {
                self.expression(pointer, private, returns, depth + 1)
                    && self.expression(field, private, returns, depth + 1)
            }
            K::EnumVariantIndex(pointer) => {
                self.expression(pointer, private, returns, depth + 1) && self.copy_type(&value.ty)
            }
            K::EnumVariantFieldPtr {
                pointer,
                variant,
                field,
            }
            | K::VariantFieldType {
                subject: pointer,
                variant,
                field,
            }
            | K::ComptimeFieldEntry {
                value: pointer,
                field: variant,
                ty: field,
            } => {
                self.expression(pointer, private, returns, depth + 1)
                    && self.expression(variant, private, returns, depth + 1)
                    && self.expression(field, private, returns, depth + 1)
            }
            K::ConstructStruct { fields } => self.expression(fields, private, returns, depth + 1),
            K::ConstructEnum { variant, fields } => {
                self.expression(variant, private, returns, depth + 1)
                    && self.expression(fields, private, returns, depth + 1)
            }
            K::TupleAppend { tuple, element } => {
                self.expression(tuple, private, returns, depth + 1)
                    && self.expression(element, private, returns, depth + 1)
            }
            K::NamedField { value: inner, .. } => {
                self.expression(inner, private, returns, depth + 1) && self.copy_type(&value.ty)
            }
            K::TextQuery { subject, query } => {
                // This primitive consumes an immutable text observation and
                // returns scalar data; it does not copy arbitrary input owners.
                query.validate(&subject.ty, &value.ty)
                    && self.expression(subject, private, returns, depth + 1)
            }
            K::TryIntegerConvert(inner) => {
                nir::program::try_integer_convert_valid(&inner.ty, &value.ty)
                    && self.copy_type(&inner.ty)
                    && self.expression(inner, private, returns, depth + 1)
            }
            K::PrimitiveConvert(inner) => {
                nir::program::primitive_convert_valid(&inner.ty, &value.ty, self.package.target)
                    && (is_never(&value.ty) || self.copy_type(&value.ty))
                    && (is_never(&inner.ty) || self.copy_type(&inner.ty))
                    && self.expression(inner, private, returns, depth + 1)
            }
            K::Not(inner)
            | K::FloatNegate(inner)
            | K::BitConvert(inner)
            | K::Snapshot(inner)
            | K::TakeBits(inner)
            | K::IntegerRepresentation(inner)
            | K::ComptimeIntegerConvert(inner)
            | K::ComptimeFloatConvert(inner)
            | K::SymbolName(inner)
            | K::EnumName(inner)
            | K::BitSlice { value: inner, .. } => {
                self.copy_type(&value.ty)
                    && self.copy_type(&inner.ty)
                    && self.expression(inner, private, returns, depth + 1)
            }
            K::And(a, b)
            | K::Or(a, b)
            | K::ScalarLess(a, b)
            | K::ScalarLessEqual(a, b)
            | K::ScalarGreater(a, b)
            | K::ScalarGreaterEqual(a, b)
            | K::ScalarEqual(a, b)
            | K::TypeEqual(a, b)
            | K::BitEqual(a, b)
            | K::BitConcat(a, b)
            | K::FloatBinary {
                left: a, right: b, ..
            } => {
                // A diverging operand leaves no scalar result to duplicate or
                // retire. Its evaluation still needs the full behavior check:
                // an early return cannot hide an external write or impure call.
                (is_never(&value.ty) || self.copy_type(&value.ty))
                    && self.expression(a, private, returns, depth + 1)
                    && self.expression(b, private, returns, depth + 1)
            }
            K::IntegerBinary { left, right, .. } => {
                (n::machine_integer_type_in(value, self.package.target).is_some()
                    || (matches!(value.ty, Term::Primitive(P::Usize | P::Isize))
                        && (left.ty == value.ty || is_never(&left.ty))
                        && (right.ty == value.ty || is_never(&right.ty)))
                    || (!self.finite && left.ty == p(P::Integer) && right.ty == p(P::Integer)))
                    && self.expression(left, private, returns, depth + 1)
                    && self.expression(right, private, returns, depth + 1)
            }
            K::IntegerNegate(inner) => {
                (n::machine_integer_type_in(value, self.package.target).is_some()
                    || (value.ty == p(P::Isize) && inner.ty == value.ty)
                    || (!self.finite && inner.ty == p(P::Integer)))
                    && self.expression(inner, private, returns, depth + 1)
            }
            K::Tuple(fields) | K::Array(fields) | K::AnonymousRecord { fields } => {
                (!self.finite || self.resource_scope || self.copy_type(&value.ty))
                    && self.aggregate_code_fields(fields, private, returns, depth)
            }
            // Keep the existing constructor, pattern and code-value checks.
            // In particular, no fallback invokes a closure or invents Copy for
            // nominal values with potentially observable cleanup.
            _ => stable_default(value),
        }
    }

    /// Value transfer is not a state effect. Require the existing affine pass
    /// to account for every path before admitting non-Copy values: leftovers,
    /// replacement, failed preparation and partial construction may run Drop.
    fn resource_callable_evidence(
        &mut self,
        mut codes: Vec<BehaviorCode>,
        depth: usize,
    ) -> Option<crate::moves::CallableEvidence> {
        use crate::{PlaceId, moves::CallableEvidence, ownership::Place};
        if depth >= 128 || codes.is_empty() || self.fuel == 0 {
            return None;
        }
        self.fuel -= 1;
        let closure = codes
            .iter()
            .position(|code| matches!(code.kind, K::Closure { .. }));
        let code = codes.remove(closure.unwrap_or(0));
        if !code.charge(&mut self.fuel) {
            return None;
        }
        let mut captures = BTreeMap::new();
        for (place, keys) in &code.captures {
            // Empty evidence at a variant payload denotes an absent leaf,
            // not an unknown callable. There is no code candidate to export;
            // resource analysis still checks the actual variant and ownership.
            if keys.is_empty() && place.fields.contains(&VARIANT_FIELD) {
                continue;
            }
            let K::Closure {
                captures: bindings, ..
            } = &code.kind
            else {
                return None;
            };
            let binding = bindings
                .iter()
                .find(|binding| binding.binding == place.binding)?;
            let ty = crate::memory::owned_path_type(
                Some(self.package),
                &binding.ty,
                &place.fields,
                &mut self.fuel,
            )
            .ok()?;
            let mut values = Vec::new();
            for key in keys {
                values.push(self.code_value(key, &ty, code.source)?);
            }
            let evidence = self.resource_callable_evidence(values, depth + 1)?;
            captures.insert(
                Place {
                    root: PlaceId {
                        owner: u64::from(place.binding.owner),
                        local: place.binding.index,
                    },
                    fields: place.fields.clone(),
                },
                evidence,
            );
        }
        let mut evidence = CallableEvidence {
            definition: code.definition,
            captures,
            alternatives: vec![],
            choices: vec![],
            enum_captures: Default::default(),
        };
        for other in codes {
            if closure.is_some() {
                evidence
                    .choices
                    .push(self.resource_callable_evidence(vec![other], depth + 1)?);
            } else {
                if !other.charge(&mut self.fuel) {
                    return None;
                }
                evidence.alternatives.push(other.definition);
            }
        }
        Some(evidence)
    }

    fn transfer_cleanup_is_pure(&mut self, function: &n::Function, inputs: &Inputs) -> bool {
        use crate::moves::{self, Delivery};
        let mut callable_parameters = Vec::new();
        for slot in inputs.keys() {
            let Some(parameter) = function.parameters.get(slot.parameter) else {
                return false;
            };
            let Some(definitions) = self
                .callables
                .get(&CallablePlace {
                    binding: *parameter,
                    fields: slot.fields.clone(),
                })
                .and_then(|codes| copy_codes(codes, &mut self.fuel))
            else {
                return false;
            };
            // Preserve the same absent-payload convention at input roots.
            if definitions.is_empty() && slot.fields.contains(&VARIANT_FIELD) {
                continue;
            }
            let Some(evidence) = self.resource_callable_evidence(definitions, 0) else {
                return false;
            };
            callable_parameters.push(moves::CallableParameter {
                parameter: slot.parameter,
                fields: slot.fields.clone(),
                definition: evidence.definition,
                alternatives: evidence.alternatives,
                choices: evidence.choices,
                captures: evidence.captures,
                enum_captures: evidence.enum_captures,
            });
        }
        // Both P3 and P4 check bodies under valid runtime pointer inputs.
        // P4 still enforces its prohibition on external memory reads/writes in
        // `expression()` while `moves::analyze` enforces ownership and rejects
        // escaping local addresses or impure cleanup. This report only proves
        // purity/cleanup; it is never published as an unconditional contract.
        let mut borrowed_parameters = Vec::new();
        let mut borrowed_fields = Vec::new();
        let text_provenance = self.text_provenance();
        let Term::Function { parameters, .. } = function.signature.callable_signature() else {
            return false;
        };
        for (slot, ty) in parameters
            .iter()
            .map(|parameter| &parameter.ty)
            .chain(function.env_parameters.iter().map(|env| &env.ty))
            .enumerate()
        {
            match crate::memory::pointer_representation(Some(self.package), ty, &mut self.fuel) {
                Ok(Some((_, subject))) => borrowed_parameters.push((slot, subject)),
                Ok(None) => {}
                Err(_) => return false,
            }
            let layout = crate::memory::pointer_input_layout_for(
                Some(self.package),
                ty,
                text_provenance,
                &mut self.fuel,
            );
            match layout {
                Ok(layout) => {
                    for leaf in layout {
                        if !leaf.input_fields.is_empty() {
                            borrowed_fields.push(moves::BorrowedField {
                                parameter: slot,
                                fields: leaf.input_fields,
                                pointee: leaf.pointee,
                            });
                        }
                    }
                }
                Err(reason) => {
                    if self.finite || reason.contains("budget") {
                        return false;
                    }
                }
            }
        }
        let empty_assumptions = function.capabilities.is_empty();
        let mut copy_types = if empty_assumptions {
            self.assumption_free_copy_types.clone()
        } else {
            HashSet::new()
        };
        if self.protocols.drop.is_none() {
            let tuple_heads = &self.tuple_heads;
            let report = moves::analyze_with_declarations(
                self.declarations.clone(),
                function,
                |ty| {
                    Ok(if Self::copy_type_in_heads(tuple_heads, ty) {
                        Delivery::Copy
                    } else {
                        Delivery::Move
                    })
                },
                self.fuel,
                None,
                &borrowed_parameters,
                &callable_parameters,
                &[],
                vec![],
                &borrowed_fields,
                text_provenance,
                Some(::materialization::DeclarationSource::Prepared(
                    &*self.declaration_catalog,
                )),
                Some(&mut self.method_callees),
            );
            let Ok(report) = report else {
                return false;
            };
            self.fuel = self.fuel.saturating_sub(report.entry_steps_used);
            return self.cleanup_report_is_pure(&report, &copy_types, None, 0);
        }
        let Some(world_parts) = self.resource_world_parts() else {
            return false;
        };
        let (context, index) = world_parts.as_ref();
        // World construction is already charged; do not restore its old allowance.
        let mut fuel = self.fuel;
        let budget = crate::ptc::Budget {
            steps: fuel,
            ..Default::default()
        };
        let world = crate::capabilities::World {
            index,
            context,
            traits: &self.package.traits,
            implementations: &self.package.implementations,
            assumptions: &function.capabilities,
        };
        let package = self.package;
        let tuple_heads = &self.tuple_heads;
        let protocols = &self.protocols;
        let report = moves::analyze_with_declarations(
            self.declarations.clone(),
            function,
            |ty| {
                if Self::copy_type_in_heads(tuple_heads, ty) || copy_types.contains(ty) {
                    return Ok(Delivery::Copy);
                }
                let (Some(copy), Some(drop)) = (protocols.copy, protocols.drop) else {
                    return Ok(Delivery::Move);
                };
                use crate::copy::{self, Classification};
                match copy::classify(&world, copy, ty, budget)? {
                    Classification::Intrinsic => {
                        copy_types.insert(ty.clone());
                        Ok(Delivery::Copy)
                    }
                    Classification::Affine => Ok(Delivery::Move),
                    Classification::Pending(reason) => Err(reason),
                    _ => {
                        copy::acquire(package, &world, copy, drop, ty, budget, &mut fuel)?;
                        copy_types.insert(ty.clone());
                        Ok(Delivery::Copy)
                    }
                }
            },
            self.fuel,
            None,
            &borrowed_parameters,
            &callable_parameters,
            &[],
            vec![],
            &borrowed_fields,
            text_provenance,
            Some(::materialization::DeclarationSource::Prepared(
                &*self.declaration_catalog,
            )),
            Some(&mut self.method_callees),
        );
        self.fuel = fuel;
        let Ok(report) = report else {
            return false;
        };
        if empty_assumptions {
            for ty in &copy_types {
                if !self.assumption_free_copy_types.contains(ty) {
                    let mut closed_fuel = self.fuel.max(1024);
                    if nir::type_computations::has_rigid_parameters_bounded(ty, &mut closed_fuel)
                        == Ok(false)
                    {
                        self.assumption_free_copy_types.insert(ty.clone());
                    }
                }
            }
        }
        self.fuel = self.fuel.saturating_sub(report.entry_steps_used);
        self.cleanup_report_is_pure(&report, &copy_types, Some(&world), 0)
    }

    fn check_pattern_failure(
        &mut self,
        otherwise: &n::Expr,
        private: &BTreeSet<n::LocalId>,
        returns: bool,
        depth: usize,
    ) -> bool {
        let mut failure_code = BTreeMap::new();
        for (place, codes) in &self.callables {
            if !private.contains(&place.binding) {
                continue;
            }
            let Some(fuel) = self.fuel.checked_sub(place.fields.len() + 1) else {
                return false;
            };
            self.fuel = fuel;
            let Some(codes) = copy_codes(codes, &mut self.fuel) else {
                return false;
            };
            failure_code.insert(place.clone(), codes);
        }
        if !self.charge_private_addresses() {
            return false;
        }
        let failure_addresses = self
            .private_addresses
            .iter()
            .filter(|(binding, _)| private.contains(binding))
            .map(|(binding, targets)| (*binding, targets.clone()))
            .collect();
        let success_code = std::mem::replace(&mut self.callables, failure_code);
        let success_addresses = std::mem::replace(&mut self.private_addresses, failure_addresses);
        let valid = self.expression(otherwise, &mut private.clone(), returns, depth + 1);
        self.callables = success_code;
        self.private_addresses = success_addresses;
        valid
    }

    fn copy_private_targets(&mut self, targets: &[n::Expr]) -> Option<Vec<n::Expr>> {
        for target in targets {
            nir::visit::expression(target, &mut self.fuel, |node, fuel| {
                crate::memory::bound_type(&node.ty, fuel)
            })
            .ok()?;
        }
        Some(targets.to_vec())
    }

    fn join_private_targets(
        &mut self,
        mut previous: Vec<n::Expr>,
        incoming: Vec<n::Expr>,
    ) -> Option<Vec<n::Expr>> {
        for target in incoming {
            let mut present = false;
            for old in &previous {
                for value in [old, &target] {
                    nir::visit::expression(value, &mut self.fuel, |node, fuel| {
                        crate::memory::bound_type(&node.ty, fuel)
                    })
                    .ok()?;
                }
                if old == &target {
                    present = true;
                    break;
                }
            }
            if !present {
                previous.push(target);
            }
        }
        Some(previous)
    }

    fn charge_private_addresses(&mut self) -> bool {
        for targets in self.private_addresses.values() {
            for target in targets {
                if nir::visit::expression(target, &mut self.fuel, |node, fuel| {
                    crate::memory::bound_type(&node.ty, fuel)
                })
                .is_err()
                {
                    return false;
                }
            }
        }
        true
    }

    fn loop_private_addresses(
        &mut self,
        body: &n::Expr,
        private: &BTreeSet<n::LocalId>,
        returns: bool,
        depth: usize,
    ) -> bool {
        loop {
            if !self.charge_private_addresses() || self.fuel == 0 {
                return false;
            }
            self.fuel -= 1;
            let previous = self.private_addresses.clone();
            if !self.expression(body, &mut private.clone(), returns, depth + 1)
                || !self.charge_private_addresses()
            {
                return false;
            }
            // Assignments only add targets or lose evidence. A further pass
            // checks earlier reads against all origins supplied by backedges.
            if previous == self.private_addresses {
                return true;
            }
        }
    }

    // Extract only possible storage places. The caller checks address-computation
    // effects separately; saved aliases never replay conditions or statements.
    fn private_targets(
        &mut self,
        pointer: &n::Expr,
        private: &BTreeSet<n::LocalId>,
        depth: usize,
    ) -> Option<Vec<n::Expr>> {
        if depth >= 128 || self.fuel == 0 {
            return None;
        }
        self.fuel -= 1;
        let (_, subject) =
            crate::memory::pointer_representation(Some(self.package), &pointer.ty, &mut self.fuel)
                .ok()??;
        match &pointer.kind {
            K::Local(binding) if private.contains(binding) => {
                let places = self.private_addresses.get(binding)?;
                for place in places {
                    if place.ty != subject {
                        return None;
                    }
                    nir::visit::expression(place, &mut self.fuel, |node, fuel| {
                        crate::memory::bound_type(&node.ty, fuel)
                    })
                    .ok()?;
                }
                Some(places.clone())
            }
            K::AddressOf(place) => {
                if !self.private_owned_place(place, private) || place.ty != subject {
                    return None;
                }
                nir::visit::expression(place, &mut self.fuel, |node, fuel| {
                    crate::memory::bound_type(&node.ty, fuel)
                })
                .ok()?;
                Some(vec![(**place).clone()])
            }
            K::ConstAddress { value, .. } => {
                if value.ty != subject {
                    return None;
                }
                nir::visit::expression(value, &mut self.fuel, |node, fuel| {
                    crate::memory::bound_type(&node.ty, fuel)
                })
                .ok()?;
                Some(vec![(**value).clone()])
            }
            _ => None,
        }
    }

    fn project_private_targets(
        &mut self,
        pointer: &n::Expr,
        places: Vec<n::Expr>,
    ) -> Option<Vec<n::Expr>> {
        let Term::Pointer(subject) = &pointer.ty else {
            return None;
        };
        places
            .into_iter()
            .map(|place| {
                crate::memory::bound_type(subject, &mut self.fuel).ok()?;
                let kind = match &pointer.kind {
                    K::PointerField {
                        declaration, index, ..
                    } => K::Field {
                        value: Box::new(place),
                        declaration: *declaration,
                        index: *index,
                    },
                    K::PointerAnonymousField { name, index, .. } => {
                        self.fuel = self.fuel.checked_sub(name.len())?;
                        K::AnonymousField {
                            value: Box::new(place),
                            name: name.clone(),
                            index: *index,
                        }
                    }
                    _ => return None,
                };
                Some(n::Expr {
                    ty: (**subject).clone(),
                    source: pointer.source,
                    kind,
                })
            })
            .collect()
    }

    fn private_owned_place(&mut self, mut value: &n::Expr, private: &BTreeSet<n::LocalId>) -> bool {
        loop {
            if self.fuel == 0 {
                return false;
            }
            self.fuel -= 1;
            match &value.kind {
                K::Local(binding) => return private.contains(binding),
                K::Field { value: inner, .. } | K::AnonymousField { value: inner, .. } => {
                    value = inner
                }
                _ => return false,
            }
        }
    }

    fn stable_place_read(&mut self, mut value: &n::Expr) -> bool {
        loop {
            if self.fuel == 0 {
                return false;
            }
            self.fuel -= 1;
            match &value.kind {
                K::Local(_) => return true,
                K::Field { value: inner, .. } | K::AnonymousField { value: inner, .. } => {
                    value = inner
                }
                _ => return false,
            }
        }
    }

    fn trivial_internal_packet(&mut self, ty: &Term, depth: usize) -> bool {
        if depth >= 128 || self.fuel == 0 {
            return false;
        }
        self.fuel -= 1;
        let Term::Nominal {
            declaration,
            arguments,
        } = ty
        else {
            return false;
        };
        if !arguments.is_empty() || !self.package.internal_return_packets.contains(declaration) {
            return false;
        }
        let Some(packet) = self
            .package
            .enums
            .iter()
            .find(|item| item.declaration == *declaration)
        else {
            return false;
        };
        if !packet.type_parameters.is_empty() {
            return false;
        }
        // Only retirement is certified. Ownership delivery still consults the
        // ordinary Copy protocol, and nontrivial payloads still require Drop.
        packet
            .variants
            .iter()
            .flat_map(|variant| &variant.fields)
            .all(|field| self.copy_type(field) || self.trivial_internal_packet(field, depth + 1))
    }

    fn cleanup_report_is_pure(
        &mut self,
        report: &crate::moves::Report,
        copy_types: &HashSet<Term>,
        world: Option<&crate::capabilities::World<'_>>,
        depth: usize,
    ) -> bool {
        use crate::moves::CleanupAction;
        if depth >= 128 || !report.deferred_calls.is_empty() {
            return false;
        }
        for site in &report.cleanup_sites {
            let mut actions: Vec<_> = site.actions.iter().collect();
            while let Some(action) = actions.pop() {
                if self.fuel == 0 {
                    return false;
                }
                self.fuel -= 1;
                // Scalars and acquired Copy representations have no user cleanup.
                // Other responsibilities need a separate Drop behavior contract.
                let ty = match action {
                    CleanupAction::Alternatives(cases) => {
                        if cases.len() > self.fuel {
                            return false;
                        }
                        self.fuel -= cases.len();
                        actions.extend(cases);
                        continue;
                    }
                    CleanupAction::Owned { ty, .. } => ty,
                    CleanupAction::Temporary { temporary, .. } => &temporary.ty,
                    CleanupAction::Prepared { value, .. } => &value.ty,
                    CleanupAction::Planned { .. } => return false,
                };
                if let Term::Nominal { declaration, .. } = ty {
                    let remaining = match action {
                        CleanupAction::Owned { remaining, .. }
                        | CleanupAction::Temporary { remaining, .. } => Some(remaining),
                        _ => None,
                    };
                    if self.package.internal_return_packets.contains(declaration)
                        && remaining
                            .is_some_and(|tree| tree.children.as_ref().is_some_and(Vec::is_empty))
                    {
                        // The payload has already moved out. Only the known
                        // compiler envelope remains; no T destructor is skipped.
                        continue;
                    }
                }
                if site.reason == crate::moves::CleanupReason::Replacement {
                    if let (CleanupAction::Owned { .. }, Term::Nominal { declaration, .. }) =
                        (action, ty)
                    {
                        if self.package.internal_return_packets.contains(declaration)
                            && self
                                .package
                                .internal_return_empty_replacements
                                .get(&(site.source.start, site.source.end))
                                == Some(declaration)
                        {
                            continue;
                        }
                    }
                }
                if !self.copy_type(ty)
                    && !copy_types.contains(ty)
                    && !self.trivial_internal_packet(ty, 0)
                {
                    let (Some(world), Some(protocol)) = (world, self.protocols.drop) else {
                        return false;
                    };
                    let budget = crate::ptc::Budget {
                        steps: self.fuel,
                        ..Default::default()
                    };
                    let Ok(cleanup) = crate::drop::acquire_cleanup(
                        self.package,
                        world,
                        protocol,
                        ty,
                        budget,
                        &mut self.fuel,
                    ) else {
                        return false;
                    };
                    // Every potentially invoked destructor needs body evidence;
                    // this does not weaken Copy's prohibition on duplicating
                    // custom Drop responsibility or the separate access checks.
                    let mut methods = Vec::new();
                    let mut collect =
                        |_: &Term, resolution: &crate::drop::Resolution, fuel: &mut usize| {
                            use crate::drop::Resolution;
                            match resolution {
                                Resolution::NoCustomDrop(_) => Ok(()),
                                Resolution::Selected(selected) => {
                                    for argument in &selected.method.arguments {
                                        crate::associated::charge_projection_copy(argument, fuel)?;
                                    }
                                    methods.push(selected.method.clone());
                                    Ok(())
                                }
                                _ => Err("cleanup selection is unresolved".into()),
                            }
                        };
                    let inspected = match action {
                        CleanupAction::Owned { remaining, .. } => cleanup
                            .visit_remaining_components(
                                remaining,
                                &[],
                                &mut self.fuel,
                                &mut collect,
                            ),
                        CleanupAction::Temporary {
                            remaining,
                            variants,
                            ..
                        } => cleanup.visit_remaining_components(
                            remaining,
                            variants,
                            &mut self.fuel,
                            &mut collect,
                        ),
                        _ => cleanup.visit_components(&mut self.fuel, &mut collect),
                    };
                    if inspected.is_err() {
                        return false;
                    }
                    if !methods
                        .iter()
                        .all(|method| self.function(method.body, &method.arguments, depth + 1))
                    {
                        return false;
                    }
                }
            }
        }
        report.handlers.iter().all(|handler| {
            self.cleanup_report_is_pure(&handler.invocation, copy_types, world, depth + 1)
        }) && report.defaults.iter().all(|default| {
            self.cleanup_report_is_pure(&default.evaluation, copy_types, world, depth + 1)
        }) && report
            .closures
            .iter()
            .filter(|closure| closure.invoked)
            .all(|closure| {
                self.cleanup_report_is_pure(&closure.invocation, copy_types, world, depth + 1)
            })
    }

    /// Flow-insensitive loop closure covers every program point (including
    /// early exits), not just the final state of one syntactic body traversal.
    fn loop_code_closure(&mut self, body: &n::Expr) -> bool {
        fn pattern_sources<'p>(
            package: &n::Package,
            pattern: &'p n::Pattern,
            value: &'p n::Expr,
            path: &mut Vec<usize>,
            out: &mut Vec<(n::LocalId, &'p n::Expr, Vec<usize>)>,
            fuel: &mut usize,
            depth: usize,
        ) -> Result<(), String> {
            if depth >= 128 {
                return Err("loop pattern depth exhausted".into());
            }
            *fuel = fuel
                .checked_sub(path.len().saturating_add(1))
                .ok_or("loop pattern budget exhausted")?;
            match pattern {
                n::Pattern::Binding { binding, inner } => {
                    out.push((*binding, value, path.clone()));
                    pattern_sources(package, inner, value, path, out, fuel, depth + 1)?;
                }
                n::Pattern::Tuple(fields)
                | n::Pattern::NominalType { fields, .. }
                | n::Pattern::Record { fields, .. }
                | n::Pattern::AnonymousRecord { fields, .. } => {
                    for (index, field) in fields.iter().enumerate() {
                        path.push(index);
                        pattern_sources(package, field, value, path, out, fuel, depth + 1)?;
                        path.pop();
                    }
                }
                n::Pattern::OptionalPresent(inner) | n::Pattern::ErrorResult { inner, .. } => {
                    let ty = crate::memory::owned_path_type(Some(package), &value.ty, path, fuel)?;
                    let (tag, _, _) =
                        crate::memory::owned_variant_pattern(Some(package), pattern, &ty, fuel)?;
                    path.extend([VARIANT_FIELD, tag, 0]);
                    let result = pattern_sources(package, inner, value, path, out, fuel, depth + 1);
                    path.truncate(path.len() - 3);
                    result?;
                }
                n::Pattern::Variant { index, fields, .. } => {
                    path.extend([VARIANT_FIELD, *index]);
                    for (index, field) in fields.iter().enumerate() {
                        path.push(index);
                        pattern_sources(package, field, value, path, out, fuel, depth + 1)?;
                        path.pop();
                    }
                    path.truncate(path.len() - 2);
                }
                n::Pattern::Or(patterns) => {
                    for pattern in patterns {
                        pattern_sources(package, pattern, value, path, out, fuel, depth + 1)?;
                    }
                }
                n::Pattern::Remap { pattern, bindings } => {
                    let start = out.len();
                    pattern_sources(package, pattern, value, path, out, fuel, depth + 1)?;
                    let end = out.len();
                    for index in start..end {
                        let (binding, value, path) = &out[index];
                        for (from, to) in bindings {
                            *fuel = fuel
                                .checked_sub(path.len().saturating_add(1))
                                .ok_or("loop remap budget exhausted")?;
                            if binding == from {
                                // Candidate computations use the pre-remap ID;
                                // the arm body uses the canonical one. Keep both
                                // equations, rather than renaming the producer.
                                if from != to {
                                    let entry = (*to, *value, path.clone());
                                    out.push(entry);
                                }
                                break;
                            }
                        }
                    }
                }
                n::Pattern::Then {
                    first,
                    value: computed,
                    next,
                } => {
                    pattern_sources(package, first, value, path, out, fuel, depth + 1)?;
                    pattern_sources(package, next, computed, &mut vec![], out, fuel, depth + 1)?;
                }
                n::Pattern::Guard { pattern, .. } => {
                    pattern_sources(package, pattern, value, path, out, fuel, depth + 1)?
                }
                _ => {}
            }
            Ok(())
        }
        let mut raw = Vec::new();
        if nir::visit::expression(body, &mut self.fuel, |node, fuel| {
            match &node.kind {
                K::Let { binding, value } => {
                    raw.push((code_root(*binding), value.as_ref(), vec![], true))
                }
                K::Assign { place, value } => raw.push((
                    CallablePlace {
                        binding: place.root,
                        fields: place.fields.iter().map(|(_, index)| *index).collect(),
                    },
                    value.as_ref(),
                    vec![],
                    false,
                )),
                K::LetPattern { pattern, value, .. } => {
                    let mut bindings = vec![];
                    pattern_sources(
                        self.package,
                        pattern,
                        value,
                        &mut vec![],
                        &mut bindings,
                        fuel,
                        0,
                    )?;
                    for (binding, producer, path) in bindings {
                        raw.push((code_root(binding), producer, path, true));
                    }
                }
                K::Match { value, arms } => {
                    for arm in arms {
                        let mut bindings = vec![];
                        pattern_sources(
                            self.package,
                            &arm.pattern,
                            value,
                            &mut vec![],
                            &mut bindings,
                            fuel,
                            0,
                        )?;
                        for (binding, producer, path) in bindings {
                            raw.push((code_root(binding), producer, path, true));
                        }
                    }
                }
                _ => {}
            }
            Ok(())
        })
        .is_err()
        {
            return false;
        }
        let mut equations = Vec::new();
        let mut locals = BTreeSet::new();
        for (target, value, prefix, local) in raw {
            let Ok(ty) = crate::memory::owned_path_type(
                Some(self.package),
                &value.ty,
                &prefix,
                &mut self.fuel,
            ) else {
                return false;
            };
            let Ok(leaves) =
                crate::memory::code_result_bottom(Some(self.package), &ty, &mut self.fuel)
            else {
                return false;
            };
            for path in leaves.into_keys() {
                let Some(fuel) = self.fuel.checked_sub(
                    target
                        .fields
                        .len()
                        .saturating_add(path.len())
                        .saturating_add(prefix.len())
                        .saturating_add(1),
                ) else {
                    self.fuel = 0;
                    return false;
                };
                self.fuel = fuel;
                let mut place = target.clone();
                place.fields.extend_from_slice(&path);
                if local {
                    locals.insert(place.clone());
                }
                let mut source = prefix.clone();
                source.extend(path);
                equations.push((place, value, source));
            }
        }
        let Some(mut facts): Option<BTreeMap<_, _>> = self
            .callables
            .iter()
            .map(|(id, codes)| {
                copy_codes(codes, &mut self.fuel).map(|codes| (id.clone(), LoopCode::Known(codes)))
            })
            .collect()
        else {
            return false;
        };
        for local in locals {
            facts.entry(local).or_insert(LoopCode::Bottom);
        }
        for (target, _, _) in &equations {
            facts.entry(target.clone()).or_insert(LoopCode::Unknown);
        }
        loop {
            if self.fuel < facts.len().saturating_add(1) {
                self.fuel = 0;
                return false;
            }
            self.fuel -= facts.len() + 1;
            let mut changed = false;
            for (target, value, path) in &equations {
                let incoming = self.loop_code_value_at(value, path, &facts, 0);
                let Some(previous) = facts
                    .get(target)
                    .and_then(|code| copy_loop_code(code, &mut self.fuel))
                else {
                    return false;
                };
                let Some(copied) = copy_loop_code(&previous, &mut self.fuel) else {
                    return false;
                };
                let next = self.join_loop_codes(copied, incoming);
                if next != previous {
                    facts.insert(target.clone(), next);
                    changed = true;
                }
                if self.fuel == 0 {
                    return false;
                }
            }
            if !changed {
                break;
            }
        }
        // Only entry bindings survive the loop's lexical scope. Local equations
        // were needed to close aliases; their execution still initializes them.
        let mut closed = BTreeMap::new();
        for binding in self.callables.keys() {
            let Some(fuel) = self
                .fuel
                .checked_sub(binding.fields.len().saturating_add(1))
            else {
                self.fuel = 0;
                return false;
            };
            self.fuel = fuel;
            if let Some(LoopCode::Known(incoming)) = facts.get(binding) {
                if incoming.is_empty() && !binding.fields.contains(&VARIANT_FIELD) {
                    continue;
                }
                let Some(incoming) = copy_codes(incoming, &mut self.fuel) else {
                    return false;
                };
                closed.insert(binding.clone(), incoming);
            }
        }
        self.callables = closed;
        true
    }

    fn join_loop_codes(&mut self, left: LoopCode, right: LoopCode) -> LoopCode {
        match (left, right) {
            (LoopCode::Unknown, _) | (_, LoopCode::Unknown) => LoopCode::Unknown,
            (LoopCode::Bottom, value) | (value, LoopCode::Bottom) => value,
            (LoopCode::Known(left), LoopCode::Known(right)) => self
                .join_codes(Some(left), Some(right))
                .map(LoopCode::Known)
                .unwrap_or(LoopCode::Unknown),
        }
    }

    fn loop_code_value_at(
        &mut self,
        value: &n::Expr,
        path: &[usize],
        facts: &BTreeMap<CallablePlace, LoopCode>,
        depth: usize,
    ) -> LoopCode {
        self.try_loop_code_value_at(value, path, facts, depth)
            .unwrap_or(LoopCode::Unknown)
    }

    fn try_loop_code_value_at(
        &mut self,
        value: &n::Expr,
        path: &[usize],
        facts: &BTreeMap<CallablePlace, LoopCode>,
        depth: usize,
    ) -> Option<LoopCode> {
        if depth >= 128 {
            return None;
        }
        self.fuel = self.fuel.checked_sub(path.len().saturating_add(1))?;
        match &value.kind {
            K::Function(_) | K::FunctionInstance { .. } if path.is_empty() => {
                let mut fuel = self.fuel as u64;
                let bounded = nir::copy_budget::charge_expression(value, &mut fuel).is_ok();
                self.fuel = fuel as usize;
                bounded.then(|| LoopCode::Known(vec![BehaviorCode::plain(value.clone())]))
            }
            K::Closure { captures, .. } if path.is_empty() && self.supported_captures(captures) => {
                for capture in captures {
                    let binding = match capture.value.as_deref() {
                        None => capture.binding,
                        Some(n::Expr {
                            kind: K::Local(binding),
                            ..
                        }) => *binding,
                        _ => continue,
                    };
                    for (place, code) in facts {
                        self.fuel = self.fuel.checked_sub(1)?;
                        if place.binding == binding && matches!(code, LoopCode::Bottom) {
                            return Some(LoopCode::Bottom);
                        }
                    }
                }
                self.snapshot_code(value, Some(facts))
                    .map(|code| LoopCode::Known(vec![code]))
            }
            K::Local(binding) => copy_loop_code(
                facts.get(&CallablePlace {
                    binding: *binding,
                    fields: path.to_vec(),
                })?,
                &mut self.fuel,
            ),
            K::ErrorConvert {
                conversion,
                value: inner,
            } => {
                if matches!(
                    conversion,
                    nir::error_results::Conversion::Embed | nir::error_results::Conversion::Product
                ) {
                    let mapping =
                        crate::memory::error_tag_mapping(value, Some(self.package), &mut self.fuel)
                            .ok()?;
                    let mut original = path.to_vec();
                    if !mapping.inverse_path(&mut original, &mut self.fuel).ok()? {
                        return Some(LoopCode::Known(vec![]));
                    }
                    return Some(self.loop_code_value_at(inner, &original, facts, depth + 1));
                }
                let [marker, tag, field, tail @ ..] = path else {
                    return None;
                };
                if *marker != VARIANT_FIELD || *field != 0 {
                    return None;
                }
                let leaf = crate::memory::owned_path_type(
                    Some(self.package),
                    &value.ty,
                    path,
                    &mut self.fuel,
                )
                .ok()?;
                if !matches!(leaf, Term::Function { .. } | Term::Closure { .. }) {
                    return None;
                }
                {
                    let (_, selected) =
                        crate::memory::owned_constructor(value, &mut self.fuel).ok()?;
                    if selected != Some(*tag) {
                        return Some(LoopCode::Known(vec![]));
                    }
                    Some(self.loop_code_value_at(inner, tail, facts, depth + 1))
                }
            }
            K::NewtypeConvert(inner) => {
                let conversion = nir::newtypes::conversion(
                    &self.package.newtypes,
                    &inner.ty,
                    &value.ty,
                    &[],
                    &mut self.fuel,
                )
                .ok()??;
                match conversion.direction() {
                    nir::newtypes::Direction::Wrap => {
                        let (index, tail) = path.split_first()?;
                        if *index != 0 {
                            return None;
                        }
                        Some(self.loop_code_value_at(inner, tail, facts, depth + 1))
                    }
                    nir::newtypes::Direction::Unwrap => {
                        let mut nested = vec![0];
                        nested.extend_from_slice(path);
                        Some(self.loop_code_value_at(inner, &nested, facts, depth + 1))
                    }
                }
            }
            K::Record { fields, .. }
            | K::Object { fields, .. }
            | K::Tuple(fields)
            | K::Array(fields)
            | K::AnonymousRecord { fields } => {
                let (index, tail) = path.split_first()?;
                Some(self.loop_code_value_at(fields.get(*index)?, tail, facts, depth + 1))
            }
            K::Variant { .. } | K::OptionalPresent(_) | K::OptionalAbsent => {
                let (fields, index) =
                    crate::memory::owned_constructor(value, &mut self.fuel).ok()?;
                let index = index?;
                let [marker, variant, field, tail @ ..] = path else {
                    return None;
                };
                if *marker != VARIANT_FIELD {
                    return None;
                }
                let leaf = crate::memory::owned_path_type(
                    Some(self.package),
                    &value.ty,
                    path,
                    &mut self.fuel,
                )
                .ok()?;
                if !matches!(leaf, Term::Function { .. } | Term::Closure { .. }) {
                    return None;
                }
                if *variant != index {
                    return Some(LoopCode::Known(vec![]));
                }
                Some(self.loop_code_value_at(fields.get(*field)?, tail, facts, depth + 1))
            }
            K::Field { value, index, .. } | K::AnonymousField { value, index, .. } => {
                let mut nested = vec![*index];
                nested.extend_from_slice(path);
                Some(self.loop_code_value_at(value, &nested, facts, depth + 1))
            }
            K::If {
                then_branch,
                else_branch: Some(other),
                ..
            } => {
                let left = self.loop_code_value_at(then_branch, path, facts, depth + 1);
                let right = self.loop_code_value_at(other, path, facts, depth + 1);
                Some(self.join_loop_codes(left, right))
            }
            K::Match { arms, .. } => {
                let mut codes = LoopCode::Bottom;
                for arm in arms {
                    let incoming = self.loop_code_value_at(&arm.body, path, facts, depth + 1);
                    codes = self.join_loop_codes(codes, incoming);
                }
                Some(codes)
            }
            K::Call {
                callee,
                arguments,
                env_arguments,
                ..
            } => {
                if !env_arguments.is_empty() {
                    return None;
                }
                // Identity inference never authorizes execution: the later
                // behavior walk checks each factory and argument computation.
                let callees = match self.loop_code_value_at(callee, &[], facts, depth + 1) {
                    LoopCode::Bottom => return Some(LoopCode::Bottom),
                    LoopCode::Known(codes) if !codes.is_empty() => codes,
                    _ => return None,
                };
                let mut inputs = Inputs::new();
                for argument in arguments {
                    let leaves = crate::memory::code_result_bottom(
                        Some(self.package),
                        &argument.value.ty,
                        &mut self.fuel,
                    )
                    .ok()?;
                    for field in leaves.into_keys() {
                        match self.loop_code_value_at(&argument.value, &field, facts, depth + 1) {
                            LoopCode::Bottom => return Some(LoopCode::Bottom),
                            LoopCode::Unknown => {}
                            LoopCode::Known(codes) => {
                                if codes.is_empty() && !field.contains(&VARIANT_FIELD) {
                                    return None;
                                }
                                let keys = codes
                                    .iter()
                                    .map(|code| self.code_key(code))
                                    .collect::<Option<Vec<_>>>()?;
                                inputs.insert(
                                    CallableInput {
                                        parameter: argument.parameter,
                                        fields: field,
                                    },
                                    keys,
                                );
                            }
                        }
                    }
                }
                let mut outputs = LoopCode::Bottom;
                for callee in callees {
                    let source = match &callee.kind {
                        K::Function(id) => ReturnedCodeSource::Named(*id, &[]),
                        K::FunctionInstance {
                            declaration,
                            arguments,
                        } => ReturnedCodeSource::Named(*declaration, arguments),
                        K::Closure { .. } => ReturnedCodeSource::Closure(&callee),
                        _ => return None,
                    };
                    let returned = self
                        .returned_code_fields(source, &inputs, value)
                        .and_then(|mut fields| fields.remove(path))
                        .map(LoopCode::Known)
                        .unwrap_or(LoopCode::Unknown);
                    outputs = self.join_loop_codes(outputs, returned);
                }
                Some(outputs)
            }
            K::Block {
                result: Some(result),
                ..
            }
            | K::CallPreparation {
                result: Some(result),
                ..
            } => Some(self.loop_code_value_at(result, path, facts, depth + 1)),
            _ => None,
        }
    }

    fn join_codes(&mut self, left: Option<Codes>, right: Option<Codes>) -> Option<Codes> {
        let (Some(mut left), Some(right)) = (left, right) else {
            return None;
        };
        for code in right {
            if !code.charge(&mut self.fuel) {
                return None;
            }
            for old in &left {
                if !old.charge(&mut self.fuel) {
                    return None;
                }
            }
            let Some(remaining) = self.fuel.checked_sub(left.len().saturating_add(1)) else {
                self.fuel = 0;
                return None;
            };
            self.fuel = remaining;
            if !left.iter().any(|old| {
                old.captures == code.captures
                    && old.ty == code.ty
                    && (old.kind == code.kind
                        || match (&old.kind, &code.kind) {
                            (
                                K::Function(a),
                                K::FunctionInstance {
                                    declaration: b,
                                    arguments,
                                },
                            )
                            | (
                                K::FunctionInstance {
                                    declaration: b,
                                    arguments,
                                },
                                K::Function(a),
                            ) => a == b && arguments.is_empty(),
                            _ => false,
                        })
            }) {
                left.push(code);
            }
        }
        Some(left)
    }

    fn call_candidate(
        &mut self,
        callee: &BehaviorCode,
        inputs: &Inputs,
        result: &n::Expr,
        depth: usize,
    ) -> Option<BehaviorCode> {
        self.result_code = None;
        let (id, types) = match &callee.kind {
            K::Function(id) => (*id, vec![]),
            K::FunctionInstance {
                declaration,
                arguments,
            } => (*declaration, arguments.clone()),
            K::Closure { captures, .. } if self.supported_captures(captures) => {
                let updated = self.closure(callee, inputs, depth + 1);
                self.result_code = None;
                self.result_fields.clear();
                if let Some(updated) = updated {
                    let fields = self
                        .returned_code_fields(ReturnedCodeSource::Closure(callee), inputs, result)
                        .unwrap_or_default();
                    self.set_code_fields(fields);
                    return Some(updated);
                }
                return None;
            }
            K::TraitMethod {
                interface, member, ..
            } => {
                let promised = self
                    .package
                    .traits
                    .iter()
                    .find(|t| t.declaration == *interface)
                    .and_then(|t| t.methods.iter().find(|m| m.declaration == *member))
                    .is_some_and(|m| m.pure && !m.signature.is_comptime_callable());
                if promised && !self.finite {
                    return Some(callee.clone());
                }
                let Ok(method) = self.method_callees.select_behavior_in_source(
                    self.package,
                    Some(::materialization::DeclarationSource::Prepared(
                        &self.declaration_catalog,
                    )),
                    callee,
                    &mut self.fuel,
                ) else {
                    return None;
                };
                let K::FunctionInstance {
                    declaration,
                    arguments,
                } = method.kind
                else {
                    return None;
                };
                (declaration, arguments)
            }
            _ => return None,
        };
        let valid = self.function_with_inputs(id, &types, inputs, depth + 1);
        self.result_code = None;
        if valid {
            let fields = self
                .returned_code_fields(ReturnedCodeSource::Named(id, &types), inputs, result)
                .unwrap_or_default();
            self.set_code_fields(fields);
            Some(callee.clone())
        } else {
            None
        }
    }

    /// Recover identities, never a behavior certificate. Every invoking caller
    /// must separately check the factory and its argument computations.
    fn returned_code_fields(
        &mut self,
        source: ReturnedCodeSource<'_>,
        inputs: &Inputs,
        result: &n::Expr,
    ) -> Option<BTreeMap<Vec<usize>, Codes>> {
        use crate::memory::{self, CodeDefinition, CodeResult, PreparedCode};
        if memory::code_result_bottom(Some(self.package), &result.ty, &mut self.fuel)
            .ok()?
            .is_empty()
        {
            return Some(BTreeMap::new());
        }
        let mut definitions = BTreeMap::new();
        for (slot, codes) in inputs {
            let mut values = vec![];
            for key in codes {
                let code = self.code_value(key, &result.ty, result.source)?;
                values.push(self.export_code(&code, 0)?);
            }
            definitions.insert(slot.clone(), values);
        }
        let prepared = definitions
            .iter()
            .map(|(input, values)| {
                let values = values
                    .iter()
                    .map(|value| {
                        Some(match value {
                            PreparedCode::Named(key) => {
                                for ty in key.arguments.iter() {
                                    crate::associated::charge_projection_copy(ty, &mut self.fuel)
                                        .ok()?;
                                }
                                CodeDefinition::Named(key.clone())
                            }
                            PreparedCode::Closure {
                                definition,
                                captures,
                                prepared_captures,
                            } => CodeDefinition::Closure {
                                definition,
                                captures: captures.clone(),
                                prepared_captures: prepared_captures.clone(),
                            },
                        })
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some((input.clone(), values))
            })
            .collect::<Option<BTreeMap<_, _>>>()?;
        let text_provenance = self.text_provenance();
        let code_fields = match source {
            ReturnedCodeSource::Named(id, types) => {
                memory::infer_with_effect_inputs_full_context(
                    self.package,
                    id,
                    types,
                    &BTreeMap::new(),
                    &prepared,
                    &[],
                    None,
                    Some(&mut self.method_callees),
                    Some(self.declarations.as_ref()),
                    text_provenance,
                    None,
                    None,
                    &mut self.fuel,
                )
                .ok()?
                .code_fields
            }
            ReturnedCodeSource::Closure(code) => {
                let PreparedCode::Closure {
                    definition,
                    captures,
                    prepared_captures,
                } = self.export_code(code, 0)?
                else {
                    return None;
                };
                memory::infer_closure_with_prepared_captures_in_context(
                    self.package,
                    &definition,
                    &captures,
                    &prepared_captures,
                    &BTreeMap::new(),
                    &prepared,
                    Some(&mut self.method_callees),
                    Some(self.declarations.as_ref()),
                    text_provenance,
                    &mut self.fuel,
                )
                .ok()?
                .code_fields
            }
        };
        let mut fields = BTreeMap::new();
        for (path, candidates) in &code_fields {
            let CodeResult::Known(candidates) = candidates else {
                continue;
            };
            if candidates.is_empty() && !path.contains(&VARIANT_FIELD) {
                continue;
            }
            let ty = crate::memory::owned_path_type(
                Some(self.package),
                &result.ty,
                path,
                &mut self.fuel,
            )
            .ok()?;
            let codes = candidates
                .iter()
                .map(|code| self.import_code(code, &ty, result.source, 0))
                .collect::<Option<Vec<_>>>()?;
            fields.insert(path.clone(), codes);
        }
        Some(fields)
    }

    fn export_code(
        &mut self,
        code: &BehaviorCode,
        depth: usize,
    ) -> Option<crate::memory::PreparedCode> {
        use crate::memory::PreparedCode;
        if depth >= 128 || !code.charge(&mut self.fuel) {
            return None;
        }
        match &code.kind {
            K::Function(declaration) => Some(PreparedCode::Named(iir::InstanceKey {
                declaration: *declaration,
                arguments: vec![].into(),
            })),
            K::FunctionInstance {
                declaration,
                arguments,
            } => Some(PreparedCode::Named(iir::InstanceKey {
                declaration: *declaration,
                arguments: arguments.clone().into(),
            })),
            K::Closure { captures, .. } => {
                let mut prepared = BTreeMap::new();
                for (binding, keys) in &code.captures {
                    if keys.is_empty() && !binding.fields.contains(&VARIANT_FIELD) {
                        continue;
                    }
                    let capture = captures
                        .iter()
                        .find(|capture| capture.binding == binding.binding)?;
                    let ty = crate::memory::owned_path_type(
                        Some(self.package),
                        &capture.ty,
                        &binding.fields,
                        &mut self.fuel,
                    )
                    .ok()?;
                    let mut values = vec![];
                    for key in keys {
                        let value = self.code_value(key, &ty, code.source)?;
                        values.push(self.export_code(&value, depth + 1)?);
                    }
                    prepared.insert(binding.clone(), values);
                }
                Some(PreparedCode::Closure {
                    definition: std::sync::Arc::new(code.definition.clone()),
                    captures: Default::default(),
                    prepared_captures: std::sync::Arc::new(prepared),
                })
            }
            _ => None,
        }
    }

    fn import_code(
        &mut self,
        code: &crate::memory::PreparedCode,
        ty: &Term,
        source: n::SourceRange,
        depth: usize,
    ) -> Option<BehaviorCode> {
        use crate::memory::{CallableResult, PreparedCode};
        if depth >= 128 || self.fuel == 0 {
            return None;
        }
        self.fuel -= 1;
        match code {
            PreparedCode::Named(key) => {
                for ty in key.arguments.iter() {
                    crate::associated::charge_projection_copy(ty, &mut self.fuel).ok()?;
                }
                self.code_value(
                    &CodeKey::Named(key.declaration, key.arguments.to_vec()),
                    ty,
                    source,
                )
            }
            PreparedCode::Closure {
                definition,
                captures,
                prepared_captures,
            } => {
                let K::Closure {
                    captures: bindings, ..
                } = &definition.kind
                else {
                    return None;
                };
                if !self.supported_captures(bindings) {
                    return None;
                }
                let mut fuel = self.fuel as u64;
                let bounded = nir::copy_budget::charge_expression(definition, &mut fuel).is_ok();
                self.fuel = fuel as usize;
                if !bounded {
                    return None;
                }
                let mut value = BehaviorCode::plain(definition.as_ref().clone());
                for (place, candidates) in captures.iter() {
                    self.fuel = self.fuel.checked_sub(1)?;

                    let binding = bindings
                        .iter()
                        .find(|capture| capture.binding == place.binding)?;
                    let ty = crate::memory::owned_path_type(
                        Some(self.package),
                        &binding.ty,
                        &place.fields,
                        &mut self.fuel,
                    )
                    .ok()?;
                    let keys = match candidates {
                        CallableResult::Known(key) => std::slice::from_ref(key),
                        CallableResult::Candidates(keys) => keys.as_slice(),
                        _ => continue,
                    };
                    let mut captured = vec![];
                    for key in keys {
                        for ty in key.arguments.iter() {
                            crate::associated::charge_projection_copy(ty, &mut self.fuel).ok()?;
                        }
                        let key = CodeKey::Named(key.declaration, key.arguments.to_vec());
                        let named = self.code_value(&key, &ty, source)?;
                        captured.push(self.code_key(&named)?);
                    }
                    value.captures.insert(place.clone(), captured);
                }
                for (place, candidates) in prepared_captures.iter() {
                    self.fuel = self.fuel.checked_sub(1)?;
                    if value.captures.contains_key(place) {
                        return None;
                    }
                    let binding = bindings
                        .iter()
                        .find(|capture| capture.binding == place.binding)?;
                    let ty = crate::memory::owned_path_type(
                        Some(self.package),
                        &binding.ty,
                        &place.fields,
                        &mut self.fuel,
                    )
                    .ok()?;
                    let mut captured = vec![];
                    for candidate in candidates {
                        let code = self.import_code(candidate, &ty, source, depth + 1)?;
                        captured.push(self.code_key(&code)?);
                    }
                    value.captures.insert(place.clone(), captured);
                }
                Some(value)
            }
        }
    }

    fn supported_captures(&self, captures: &[n::Capture]) -> bool {
        // P4 can transfer affine inputs into an environment. Invocation and
        // retirement are checked by the same move/cleanup reports as ordinary
        // owned parameters; capture types alone do not grant Copy or purity.
        // Finite resource-checked bodies may also capture private owners:
        // their enclosing report checks capture delivery, invocation and even
        // uninvoked environment retirement. Other finite contexts retain the
        // Copy-only admission rule. Neither path grants Copy to the closure.
        !self.finite
            || self.resource_scope
            || captures.iter().all(|capture| self.copy_type(&capture.ty))
    }

    // Capture values are evaluated in source order. Freeze each code value
    // immediately: a later initializer can reassign its original source.
    // Construction checks initializers, while invocation checks the body.
    fn initialize_captures(
        &mut self,
        definition: &n::Expr,
        captures: &[n::Capture],
        private: &mut BTreeSet<n::LocalId>,
        returns: bool,
        depth: usize,
    ) -> Option<BehaviorCode> {
        let mut fuel = self.fuel as u64;
        let bounded = nir::copy_budget::charge_expression(definition, &mut fuel).is_ok();
        self.fuel = fuel as usize;
        if !bounded {
            return None;
        }
        let mut snapshot = BehaviorCode::plain(definition.clone());
        for capture in captures {
            let fields = if let Some(value) = capture.value.as_deref() {
                if !self.expression(value, private, returns, depth + 1) {
                    return None;
                }
                self.take_code_fields()
            } else {
                let mut fields = BTreeMap::new();
                for (place, codes) in &self.callables {
                    if place.binding == capture.binding {
                        self.fuel = self.fuel.checked_sub(place.fields.len() + 1)?;
                        fields.insert(place.fields.clone(), copy_codes(codes, &mut self.fuel)?);
                    }
                }
                fields
            };
            for (fields, codes) in fields {
                let keys = codes
                    .iter()
                    .map(|code| self.code_key(code))
                    .collect::<Option<Vec<_>>>()?;
                snapshot.captures.insert(
                    CallablePlace {
                        binding: capture.binding,
                        fields,
                    },
                    keys,
                );
            }
        }
        Some(snapshot)
    }

    fn snapshot_code(
        &mut self,
        definition: &n::Expr,
        facts: Option<&BTreeMap<CallablePlace, LoopCode>>,
    ) -> Option<BehaviorCode> {
        let mut fuel = self.fuel as u64;
        let bounded = nir::copy_budget::charge_expression(definition, &mut fuel).is_ok();
        self.fuel = fuel as usize;
        if !bounded {
            return None;
        }
        let mut snapshot = BehaviorCode::plain(definition.clone());
        let K::Closure { captures, .. } = &definition.kind else {
            return Some(snapshot);
        };
        for capture in captures {
            let source = match capture.value.as_deref() {
                None => Some(capture.binding),
                Some(n::Expr {
                    kind: K::Local(binding),
                    ..
                }) => Some(*binding),
                _ => None,
            };
            let Some(binding) = source else { continue };
            let mut selected = vec![];
            let mut collect = |place: &CallablePlace, codes: &Codes| -> Option<()> {
                if place.binding != binding {
                    return Some(());
                }
                self.fuel = self.fuel.checked_sub(place.fields.len() + 1)?;
                selected.push((place.fields.clone(), copy_codes(codes, &mut self.fuel)?));
                Some(())
            };
            match facts {
                Some(facts) => {
                    for (place, codes) in facts {
                        if let LoopCode::Known(codes) = codes {
                            collect(place, codes)?;
                        }
                    }
                }
                None => {
                    for (place, codes) in &self.callables {
                        collect(place, codes)?;
                    }
                }
            }
            for (fields, codes) in selected {
                let keys = codes
                    .iter()
                    .map(|code| self.code_key(code))
                    .collect::<Option<Vec<_>>>()?;
                snapshot.captures.insert(
                    CallablePlace {
                        binding: capture.binding,
                        fields,
                    },
                    keys,
                );
            }
        }
        Some(snapshot)
    }

    fn code_key(&mut self, code: &BehaviorCode) -> Option<CodeKey> {
        if !code.charge(&mut self.fuel) {
            return None;
        }
        match &code.kind {
            K::Function(id) => Some(CodeKey::Named(*id, vec![])),
            K::FunctionInstance {
                declaration,
                arguments,
            } => Some(CodeKey::Named(*declaration, arguments.clone())),
            K::Closure { captures, .. } if self.supported_captures(captures) => {
                let initial_fuel = self.fuel;
                let mut fuel = self.fuel as u64;
                let bounded = nir::copy_budget::charge_expression(code, &mut fuel).is_ok();
                self.fuel = fuel as usize;
                if !bounded {
                    return None;
                }
                let comparison_cost = initial_fuel.saturating_sub(self.fuel).max(1);
                for (index, definition) in self.closures.iter().enumerate() {
                    if !definition.charge(&mut self.fuel) {
                        return None;
                    }
                    if self.fuel < comparison_cost {
                        self.fuel = 0;
                        return None;
                    }
                    self.fuel -= comparison_cost;
                    if definition == code {
                        return Some(CodeKey::Closure(index));
                    }
                }
                let index = self.closures.len();
                self.closures.push(code.clone());
                Some(CodeKey::Closure(index))
            }
            _ => None,
        }
    }

    fn code_value(
        &mut self,
        key: &CodeKey,
        ty: &Term,
        source: n::SourceRange,
    ) -> Option<BehaviorCode> {
        if crate::associated::charge_projection_copy(ty, &mut self.fuel).is_err() {
            return None;
        }
        if let CodeKey::Named(_, arguments) = key {
            for ty in arguments {
                if crate::associated::charge_projection_copy(ty, &mut self.fuel).is_err() {
                    return None;
                }
            }
        }
        match key {
            CodeKey::Named(declaration, arguments) => Some(BehaviorCode::plain(n::Expr {
                source,
                ty: ty.clone(),
                kind: K::FunctionInstance {
                    declaration: *declaration,
                    arguments: arguments.clone(),
                },
            })),
            CodeKey::Closure(index) => {
                let code = self.closures.get(*index)?;
                code.charge(&mut self.fuel).then(|| code.clone())
            }
        }
    }

    fn closure(
        &mut self,
        definition: &BehaviorCode,
        inputs: &Inputs,
        depth: usize,
    ) -> Option<BehaviorCode> {
        if depth >= 128 || self.fuel == 0 {
            return None;
        }
        self.fuel -= 1;
        let K::Closure {
            parameters: bindings,
            captures,
            body,
        } = &definition.kind
        else {
            return None;
        };
        if definition.ty.is_comptime_callable() {
            return None;
        }
        let Term::Function { parameters, .. } = definition.ty.callable_signature() else {
            return None;
        };
        if !self.supported_captures(captures)
            || parameters.iter().any(|p| {
                p.sort != Sort::Runtime
                    || (self.finite && !self.resource_scope && !self.copy_type(&p.ty))
            })
        {
            return None;
        }
        let saved = std::mem::take(&mut self.callables);
        for (place, keys) in &definition.captures {
            let Some(capture) = captures
                .iter()
                .find(|capture| capture.binding == place.binding)
            else {
                self.callables = saved;
                return None;
            };
            if !self.install_code_keys(place, &capture.ty, keys, definition.source) {
                self.callables = saved;
                return None;
            }
        }
        for (slot, keys) in inputs {
            let (Some(binding), Some(parameter)) =
                (bindings.get(slot.parameter), parameters.get(slot.parameter))
            else {
                self.callables = saved;
                return None;
            };
            let place = CallablePlace {
                binding: *binding,
                fields: slot.fields.clone(),
            };
            if !self.install_code_keys(&place, &parameter.ty, keys, definition.source) {
                self.callables = saved;
                return None;
            }
        }
        // These are value environments: constructors create owned captures,
        // and formal closure arguments are delivered by value. The enclosing
        // move report must still validate delivery, aliases and every cleanup.
        // This permits updating captured scalar slots, not their pointees.
        let mut private = bindings
            .iter()
            .copied()
            .chain(captures.iter().map(|capture| capture.binding))
            .collect();
        let saved_addresses = std::mem::take(&mut self.private_addresses);
        let valid = self.expression(body, &mut private, true, depth + 1);
        self.private_addresses = saved_addresses;
        let post_body = std::mem::replace(&mut self.callables, saved);
        if !valid {
            return None;
        }
        let mut updated_captures = BTreeMap::new();
        for (place, codes) in post_body {
            if captures
                .iter()
                .any(|capture| capture.binding == place.binding)
                && let Some(keys) = codes
                    .iter()
                    .map(|code| self.code_key(code))
                    .collect::<Option<Vec<_>>>()
            {
                updated_captures.insert(place, keys);
            }
        }
        Some(BehaviorCode {
            definition: definition.definition.clone(),
            captures: updated_captures,
        })
    }

    fn function(&mut self, id: DeclarationId, types: &[Term], depth: usize) -> bool {
        self.function_with_inputs(id, types, &BTreeMap::new(), depth)
    }

    fn function_with_inputs(
        &mut self,
        id: DeclarationId,
        types: &[Term],
        inputs: &Inputs,
        depth: usize,
    ) -> bool {
        if depth >= 128 || self.fuel == 0 {
            return false;
        }
        self.fuel -= 1;
        for ty in types {
            if crate::associated::charge_projection_copy(ty, &mut self.fuel).is_err() {
                return false;
            }
        }
        for input in inputs.keys() {
            let Some(fuel) = self.fuel.checked_sub(input.fields.len().saturating_add(1)) else {
                self.fuel = 0;
                return false;
            };
            self.fuel = fuel;
        }
        for code in inputs.values().flatten() {
            let CodeKey::Named(_, arguments) = code else {
                continue;
            };
            if self.fuel == 0 {
                return false;
            }
            self.fuel -= 1;
            for argument in arguments {
                if crate::associated::charge_projection_copy(argument, &mut self.fuel).is_err() {
                    return false;
                }
            }
        }
        let key = (id, types.to_vec(), inputs.clone());
        // For P4, a backedge assumes only the same behavior obligation, not
        // termination. Every node in this cycle still has its body checked.
        // Failed roots abort validation, so provisional cycle facts never
        // escape into a successfully validated package.
        if self.active.contains(&key) {
            return !self.finite;
        }
        // A recursive P4 call can supply a different known callback (for
        // example a default closure). Check that distinct behavior obligation
        // rather than treating declaration identity alone as a failed cycle.
        // Only an exact key closes a coinductive backedge above. Type-growing
        // recursion and all P3 backedges remain conservative rejections; new
        // callback environments are still bounded by depth and shared fuel.
        if self.active.iter().any(|(active, active_types, _)| {
            *active == id && (self.finite || active_types != types)
        }) {
            return false;
        }
        if let Some(valid) = self.proven.get(&key) {
            return *valid;
        }
        let Some(function) = self.functions.get(&id).copied() else {
            return false;
        };
        if function.phase == n::FunctionPhase::Comptime {
            let valid = function.pure
                && !function.is_unsafe
                && function.type_parameters.len() == types.len();
            self.proven.insert(key, valid);
            return valid;
        }
        if function.phase != n::FunctionPhase::Runtime
            || function.type_parameters.len() != types.len()
        {
            return false;
        }
        // Complete declaration domains determine substitution, including a
        // value binder whose actual domain is Type. The shared function path
        // bounds metadata, contracts, defaults and body expansion together.
        let Ok(domains) = self
            .declarations
            .parameter_domains(&function.type_parameters, &mut self.fuel)
        else {
            return false;
        };
        let Ok(function) =
            function.instantiate_declaration_parameters(&domains, types, &mut self.fuel)
        else {
            return false;
        };
        // A proven check has no rejection behavior, but its predicate still
        // executes. Analyze a private, proof-replayed view; never grant the
        // checked condition as an unconditional fact or mutate source NIR.
        let mut has_checks = false;
        if !self.finite
            && iir::visit::expressions(&function, &mut self.fuel, |expr, _| {
                has_checks |= matches!(expr.kind, K::CheckPredicate(_));
                Ok(())
            })
            .is_err()
        {
            return false;
        }
        let function = if !self.finite && has_checks {
            let mut limits = crate::Limits::default();
            limits.arithmetic.steps = self.fuel;
            let simplified = crate::optimization::elide_function_checks_with_context(
                self.package,
                Some(self.declarations.clone()),
                Some(::materialization::DeclarationSource::Prepared(
                    &*self.declaration_catalog,
                )),
                &function,
                &mut limits,
            );
            self.fuel = limits.arithmetic.steps;
            simplified
                .ok()
                .flatten()
                .map(|(function, _)| function)
                .unwrap_or(function)
        } else {
            function
        };
        let Term::Function { parameters, result } = &function.signature else {
            return false;
        };
        // A runtime callable may retain staged formal inputs after its
        // instance is formed. Phase validation owns their availability; P3
        // checks the actual input computations and this residual body. The
        // formal sort alone is not evidence of divergence or instability.
        // Rejection after obtaining an owned result could execute its Drop.
        // Without a bound cleanup protocol retain the trivial-only rule;
        // otherwise the mandatory resource report below includes this result's
        // failure-path responsibility and checks its selected Drop behavior.
        if (self.finite
            && self.protocols.drop.is_none()
            && !self.copy_type(result)
            && function
                .postconditions
                .iter()
                .any(|predicate| !matches!(predicate.kind, K::Literal(n::Literal::Bool(true)))))
            || parameters.iter().any(|parameter| {
                parameter.sort == Sort::Runtime
                    && self.finite
                    && self.protocols.drop.is_none()
                    && !self.copy_type(&parameter.ty)
            })
            || function
                .env_parameters
                .iter()
                .any(|env| self.finite && self.protocols.drop.is_none() && !self.copy_type(&env.ty))
        {
            return false;
        }
        let saved_callables = std::mem::take(&mut self.callables);
        for (slot, keys) in inputs {
            let (binding, param_ty) = if slot.parameter < parameters.len() {
                match (
                    function.parameters.get(slot.parameter),
                    parameters.get(slot.parameter),
                ) {
                    (Some(binding), Some(parameter)) => (*binding, &parameter.ty),
                    _ => {
                        self.callables = saved_callables;
                        return false;
                    }
                }
            } else if let Some(env) = function
                .env_parameters
                .get(slot.parameter - parameters.len())
            {
                (env.binding, &env.ty)
            } else {
                self.callables = saved_callables;
                return false;
            };
            let place = CallablePlace {
                binding,
                fields: slot.fields.clone(),
            };
            if !self.install_code_keys(&place, param_ty, keys, function.body.source) {
                self.callables = saved_callables;
                return false;
            }
        }
        for codes in self.callables.values() {
            for code in codes {
                if !code.charge(&mut self.fuel) {
                    self.callables = saved_callables;
                    return false;
                }
            }
        }
        let entry_callables = self.callables.clone();
        let saved_addresses = std::mem::take(&mut self.private_addresses);
        self.active.insert(key.clone());
        let mut private = function.parameters.iter().copied().collect();
        let previous_scope = std::mem::replace(&mut self.resource_scope, false);
        let contracts = function
            .preconditions
            .iter()
            .chain(&function.postconditions)
            .all(|value| {
                self.copy_type(&value.ty) && self.expression(value, &mut private, false, depth + 1)
            });
        // This function body has a complete resource report. Default expressions
        // establish their own boundary; untracked captures gain no permission.
        let checked_resources = self.protocols.drop.is_some();
        self.resource_scope = checked_resources;
        let body = contracts && self.expression(&function.body, &mut private, true, depth + 1);
        self.resource_scope = previous_scope;
        let valid = body
            && ((self.finite && !checked_resources) || {
                self.callables = entry_callables;
                self.transfer_cleanup_is_pure(&function, inputs)
            });
        self.callables = saved_callables;
        self.private_addresses = saved_addresses;
        self.active.remove(&key);
        self.proven.insert(key, valid);
        valid
    }
}

#[cfg(test)]
mod private_address_loop_tests {
    use super::*;

    #[test]
    fn target_fixed_point_is_bounded_and_does_not_duplicate_candidates() {
        let package = n::Package::default();
        let a = n::LocalId { owner: 9, index: 0 };
        let b = n::LocalId { owner: 9, index: 1 };
        let p = n::LocalId { owner: 9, index: 2 };
        let source = n::SourceRange { start: 0, end: 1 };
        let place = |binding| n::Expr {
            source,
            ty: Term::Primitive(P::Bool),
            kind: K::Local(binding),
        };
        let body = n::Expr {
            source,
            ty: Term::Primitive(P::Void),
            kind: K::Assign {
                place: n::Place {
                    root: p,
                    fields: vec![],
                },
                value: Box::new(n::Expr {
                    source,
                    ty: Term::Pointer(Box::new(Term::Primitive(P::Bool))),
                    kind: K::AddressOf(Box::new(place(b))),
                }),
            },
        };
        let body = n::Expr {
            source,
            ty: Term::Primitive(P::Void),
            kind: K::Block {
                statements: vec![n::Expr {
                    source,
                    ty: Term::Primitive(P::Bool),
                    kind: K::ReadPointer(Box::new(n::Expr {
                        source,
                        ty: Term::Pointer(Box::new(Term::Primitive(P::Bool))),
                        kind: K::Local(p),
                    })),
                }],
                result: Some(Box::new(body)),
            },
        };
        let private = [a, b, p].into_iter().collect();
        let mut succeeded = false;
        for fuel in 0..256 {
            let mut analysis = Analysis::new(&package, false);
            analysis.fuel = fuel;
            analysis.private_addresses.insert(p, vec![place(a)]);
            if analysis.loop_private_addresses(&body, &private, true, 0) {
                assert_eq!(analysis.private_addresses[&p], vec![place(a), place(b)]);
                succeeded = true;
                break;
            }
            // Retry from the entry state with a fresh budget; no failed
            // attempt may leave a cached successful loop certificate.
            analysis.fuel = 1_000;
            analysis.private_addresses.insert(p, vec![place(a)]);
            assert!(analysis.loop_private_addresses(&body, &private, true, 0));
            assert_eq!(analysis.private_addresses[&p], vec![place(a), place(b)]);
        }
        assert!(succeeded);
    }
}

#[cfg(test)]
mod resource_world_tests {
    use super::*;

    fn package() -> n::Package {
        let mut package = n::Package::default();
        for local in 0..16 {
            package.functions.push(n::Function {
                interface: nir::program::FunctionDeclaration {
                    source: nir::program::SourceRange { start: 0, end: 0 },
                    phase: n::FunctionPhase::Runtime,
                    inline: false,
                    pure: true,
                    is_unsafe: false,
                    declaration: DeclarationId { package: 1, local },
                    name: format!("scalar_{local}"),
                    signature: Term::Function {
                        parameters: vec![],
                        result: Box::new(p(P::Bool)),
                    },
                    parameters: vec![],
                    env_parameters: vec![],
                    type_parameters: vec![],
                    requirements: vec![],
                    capabilities: vec![],
                    preconditions: vec![],
                    postconditions: vec![],
                    outcomes: None,
                    result_reachability: vec![],
                    result_binding: None,
                    result_type_binder: None,
                    result_guarantees: vec![],
                    entry_snapshots: vec![],
                    defaults: vec![],
                },
                body: n::Expr {
                    source: n::SourceRange { start: 0, end: 1 },
                    ty: p(P::Bool),
                    kind: K::Literal(n::Literal::Bool(true)),
                },
                runtime_deliveries: Default::default(),
            });
        }
        package
            .function_parameters
            .push(nir::function_parameters::Declaration {
                declaration: DeclarationId {
                    package: 1,
                    local: 200,
                },
                parameters: vec![DeclarationId {
                    package: 1,
                    local: 201,
                }],
                domains: vec![Term::Optional(Box::new(p(P::Bool)))],
            });
        package
    }

    #[test]
    fn cleanup_subanalysis_reuses_declarations_but_still_consumes_fuel() {
        let mut package = package();
        let parameter = DeclarationId {
            package: 1,
            local: 900,
        };
        package.functions[0].type_parameters = vec![parameter];
        package.alias_contracts = (1000..1256)
            .map(|local| nir::type_aliases::Contract {
                declaration: DeclarationId { package: 1, local },
                parameters: vec![],
                parameter_types: vec![],
                requirements: vec![],
                capabilities: vec![],
            })
            .collect();
        let callee = n::Expr {
            source: package.functions[0].body.source,
            ty: package.functions[0].signature.clone(),
            kind: K::FunctionInstance {
                declaration: package.functions[0].declaration,
                arguments: vec![p(P::Bool)],
            },
        };
        package.functions[1].body.kind = K::Call {
            callee: Box::new(callee),
            arguments: vec![],
            env_arguments: vec![],
            parameter_bindings: vec![],
        };
        let mut analysis = Analysis::new(&package, false);
        // The directory is already prepared by the enclosing analysis. A
        // new resource report must pay for this call, not rescan all aliases.
        analysis.fuel = 256;
        assert!(analysis.transfer_cleanup_is_pure(&package.functions[1], &BTreeMap::new()));
        assert!(analysis.fuel < 256);
        analysis.fuel = 0;
        assert!(!analysis.transfer_cleanup_is_pure(&package.functions[1], &BTreeMap::new()));
    }

    #[test]
    fn resource_world_reuse_is_local_and_failed_preparation_is_not_published() {
        let package = package();
        let mut analysis = Analysis::new(&package, false);
        analysis.fuel = 1;
        assert!(analysis.resource_world_parts().is_none());
        assert!(analysis.resource_world.is_none());
        analysis.fuel = 10_000;
        let first = analysis.resource_world_parts().unwrap();
        let remaining = analysis.fuel;
        assert!(remaining < 9_999);
        let second = analysis.resource_world_parts().unwrap();
        assert!(std::sync::Arc::ptr_eq(&first, &second));
        assert_eq!(analysis.fuel, remaining - 1);
        let mut separate = Analysis::new(&package, false);
        assert!(!std::sync::Arc::ptr_eq(
            &first,
            &separate.resource_world_parts().unwrap()
        ));
    }

    #[test]
    fn resource_world_charges_layout_payload_before_publishing() {
        let base = package();
        let mut baseline = Analysis::new(&base, true);
        baseline.fuel = 50_000;
        baseline.resource_world_parts().unwrap();
        let base_cost = 50_000 - baseline.fuel;
        let mut wide = package();
        wide.structs.push(n::Struct {
            declaration: DeclarationId {
                package: 1,
                local: 300,
            },
            name: "Wide".into(),
            type_parameters: vec![],
            parameter_types: vec![],
            fields: (0..256)
                .map(|i| (format!("field{i}"), p(P::Bool)))
                .collect(),
            requirements: vec![],
            capabilities: vec![],
            packed: nir::program::PackedMode::None,
        });
        let mut analysis = Analysis::new(&wide, true);
        analysis.fuel = base_cost + 64;
        assert!(
            analysis.resource_world_parts().is_none(),
            "layout copying must consume the caller's allowance"
        );
        assert!(analysis.resource_world.is_none());
        assert!(analysis.fuel < base_cost + 64);
        analysis.fuel = 50_000;
        let prepared = analysis.resource_world_parts().unwrap();
        let after = analysis.fuel;
        assert!(50_000 - after > base_cost + 64);
        assert!(std::sync::Arc::ptr_eq(
            &prepared,
            &analysis.resource_world_parts().unwrap()
        ));
        assert_eq!(analysis.fuel, after - 1);
    }

    fn implementation_package(count: u32, argument: bool) -> n::Package {
        let mut package = n::Package::default();
        for slot in 0..count {
            let id = |offset| DeclarationId {
                package: 1,
                local: slot * 10 + offset,
            };
            package.traits.push(n::Trait {
                declaration: id(1),
                self_parameter: id(2),
                name: format!("Choice{slot}"),
                comptime_only: false,
                type_parameters: vec![id(3)],
                parameter_types: vec![p(P::Bool)],
                associated: vec![],
                requirements: vec![],
                capabilities: vec![],
                parents: vec![],
                methods: vec![],
            });
            package.implementations.push(n::Implementation {
                declaration: id(4),
                phases: Default::default(),
                interface: Some(id(1)),
                interface_arguments: vec![Term::Bool(argument)],
                subject: p(P::Bool),
                type_parameters: vec![],
                parameter_types: vec![],
                requirements: vec![],
                capabilities: vec![],
                methods: vec![],
                associated: vec![],
                associated_initializers: vec![],
            });
        }
        package
    }

    #[test]
    fn resource_world_uses_one_insertion_budget_and_keeps_selection_world_local() {
        let many = implementation_package(16, true);
        let mut analysis = Analysis::new(&many, true);
        analysis.fuel = 50_000;
        analysis.resource_world_parts().unwrap();
        let cost = 50_000 - analysis.fuel;
        let mut failed = Analysis::new(&many, true);
        failed.fuel = cost - 1;
        assert!(failed.resource_world_parts().is_none());
        assert!(failed.resource_world.is_none());
        assert!(failed.fuel < cost - 1);
        failed.fuel = 50_000;
        let first = failed.resource_world_parts().unwrap();
        let different = implementation_package(16, false);
        let mut other = Analysis::new(&different, true);
        let second = other.resource_world_parts().unwrap();
        for (package, prepared, flag) in [(&many, &first, true), (&different, &second, false)] {
            let world = crate::capabilities::World {
                context: &prepared.0,
                index: &prepared.1,
                traits: &package.traits,
                implementations: &package.implementations,
                assumptions: &[],
            };
            for slot in [0, 7, 15] {
                let request = n::InterfaceInstance {
                    declaration: DeclarationId {
                        package: 1,
                        local: slot * 10 + 1,
                    },
                    arguments: vec![Term::Bool(flag)],
                };
                let selected = world
                    .resolve_instance_metered(
                        &request,
                        &p(P::Bool),
                        &mut crate::ptc::Budget::default(),
                    )
                    .unwrap();
                assert_eq!(
                    selected.types.selection,
                    crate::implementation::Selection::Selected(DeclarationId {
                        package: 1,
                        local: slot * 10 + 4
                    })
                );
                let opposite = n::InterfaceInstance {
                    arguments: vec![Term::Bool(!flag)],
                    ..request
                };
                let excluded = world
                    .resolve_instance_metered(
                        &opposite,
                        &p(P::Bool),
                        &mut crate::ptc::Budget::default(),
                    )
                    .unwrap();
                assert_eq!(
                    excluded.types.selection,
                    crate::implementation::Selection::NoApplicableCandidate
                );
            }
        }
    }

    #[test]
    fn scalar_cleanup_does_not_refund_resource_world_preparation() {
        let package = package();
        let mut analysis = Analysis::new(&package, false);
        // Scalars need no selected destructor, but this activates the same
        // protocol-world preparation path used for nontrivial cleanup.
        analysis.protocols.drop = Some(DeclarationId {
            package: 1,
            local: 100,
        });
        let before = analysis.fuel;
        assert!(analysis.transfer_cleanup_is_pure(&package.functions[0], &BTreeMap::new()));
        let cold_cost = before - analysis.fuel;
        let before = analysis.fuel;
        assert!(analysis.transfer_cleanup_is_pure(&package.functions[0], &BTreeMap::new()));
        let warm_cost = before - analysis.fuel;
        assert!(
            cold_cost > warm_cost,
            "preparation cost must remain charged"
        );
        assert!(warm_cost > 0);
    }

    #[test]
    fn runtime_promises_separate_package_world_preparation_and_per_function_budgets() {
        let mut package = implementation_package(320, true);
        let protocols = Protocols {
            copy: Some(DeclarationId {
                package: 1,
                local: 1,
            }),
            drop: Some(DeclarationId {
                package: 1,
                local: 11,
            }),
        };
        for index in 0..80u32 {
            package.functions.push(n::Function {
                interface: nir::program::FunctionDeclaration {
                    source: nir::program::SourceRange {
                        start: index,
                        end: index + 1,
                    },
                    phase: n::FunctionPhase::Runtime,
                    inline: false,
                    pure: true,
                    is_unsafe: false,
                    declaration: DeclarationId {
                        package: 2,
                        local: index + 1,
                    },
                    name: format!("pure_{index}"),
                    signature: Term::Function {
                        parameters: vec![],
                        result: Box::new(p(P::Bool)),
                    },
                    parameters: vec![],
                    env_parameters: vec![],
                    type_parameters: vec![],
                    requirements: vec![],
                    capabilities: vec![],
                    preconditions: vec![],
                    postconditions: vec![],
                    outcomes: None,
                    result_reachability: vec![],
                    result_binding: None,
                    result_type_binder: None,
                    result_guarantees: vec![],
                    entry_snapshots: vec![],
                    defaults: vec![],
                },
                body: n::Expr {
                    source: n::SourceRange {
                        start: index,
                        end: index + 1,
                    },
                    ty: p(P::Bool),
                    kind: K::Literal(n::Literal::Bool(true)),
                },
                runtime_deliveries: Default::default(),
            });
        }
        validate_runtime_promises(&package, &protocols).unwrap();

        let unknown = DeclarationId {
            package: 2,
            local: 9999,
        };
        package.functions.push(n::Function {
            interface: nir::program::FunctionDeclaration {
                source: nir::program::SourceRange {
                    start: 500,
                    end: 505,
                },
                phase: n::FunctionPhase::Runtime,
                inline: false,
                pure: true,
                is_unsafe: false,
                declaration: DeclarationId {
                    package: 2,
                    local: 500,
                },
                name: "invalid_tail".into(),
                signature: Term::Function {
                    parameters: vec![],
                    result: Box::new(p(P::Bool)),
                },
                parameters: vec![],
                env_parameters: vec![],
                type_parameters: vec![],
                requirements: vec![],
                capabilities: vec![],
                preconditions: vec![],
                postconditions: vec![],
                outcomes: None,
                result_reachability: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                entry_snapshots: vec![],
                defaults: vec![],
            },
            body: n::Expr {
                source: n::SourceRange {
                    start: 500,
                    end: 505,
                },
                ty: p(P::Bool),
                kind: K::Call {
                    callee: Box::new(n::Expr {
                        source: n::SourceRange {
                            start: 500,
                            end: 505,
                        },
                        ty: Term::Function {
                            parameters: vec![],
                            result: Box::new(p(P::Bool)),
                        },
                        kind: K::Function(unknown),
                    }),
                    arguments: vec![],
                    env_arguments: vec![],
                    parameter_bindings: vec![],
                },
            },
            runtime_deliveries: Default::default(),
        });
        let err = validate_runtime_promises(&package, &protocols).unwrap_err();
        assert!(err.message.contains("invalid_tail"), "{err}");
    }
}

#[cfg(test)]
mod pointer_projection_p4_tests {
    use super::*;

    fn i32_ty() -> Term {
        Term::Primitive(P::I32)
    }

    fn pair_decl() -> DeclarationId {
        DeclarationId {
            package: 1,
            local: 50,
        }
    }

    fn pair_ty() -> Term {
        Term::Nominal {
            declaration: pair_decl(),
            arguments: vec![],
        }
    }

    fn src(start: u32, end: u32) -> n::SourceRange {
        n::SourceRange { start, end }
    }

    fn base_package_with_pair() -> n::Package {
        let mut package = n::Package::default();
        package.structs.push(n::Struct {
            declaration: pair_decl(),
            name: "Pair".into(),
            type_parameters: vec![],
            parameter_types: vec![],
            requirements: vec![],
            capabilities: vec![],
            fields: vec![("first".into(), i32_ty()), ("second".into(), i32_ty())],
            packed: nir::program::PackedMode::None,
        });
        package
    }

    fn pure_fn(
        local: u32,
        name: &str,
        parameters: Vec<(n::LocalId, Term)>,
        result: Term,
        body: n::Expr,
    ) -> n::Function {
        let sig_params = parameters
            .iter()
            .map(|(_, ty)| nir::Parameter {
                sort: Sort::Runtime,
                ty: ty.clone(),
            })
            .collect();
        n::Function {
            interface: nir::program::FunctionDeclaration {
                source: body.source,
                phase: n::FunctionPhase::Runtime,
                inline: false,
                pure: true,
                is_unsafe: false,
                declaration: DeclarationId { package: 1, local },
                name: name.into(),
                signature: Term::Function {
                    parameters: sig_params,
                    result: Box::new(result),
                },
                parameters: parameters.into_iter().map(|(id, _)| id).collect(),
                env_parameters: vec![],
                type_parameters: vec![],
                requirements: vec![],
                capabilities: vec![],
                preconditions: vec![],
                postconditions: vec![],
                outcomes: None,
                result_reachability: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                entry_snapshots: vec![],
                defaults: vec![],
            },
            body,
            runtime_deliveries: Default::default(),
        }
    }

    #[test]
    fn p4_accepts_pure_pointer_field_projection() {
        let mut package = base_package_with_pair();
        let p_id = n::LocalId { owner: 1, index: 0 };
        let ptr_pair = Term::Pointer(Box::new(pair_ty()));
        let ptr_i32 = Term::Pointer(Box::new(i32_ty()));
        let field_proj = n::Expr {
            source: src(10, 17),
            ty: ptr_i32.clone(),
            kind: K::PointerField {
                pointer: Box::new(n::Expr {
                    source: src(10, 11),
                    ty: ptr_pair.clone(),
                    kind: K::Local(p_id),
                }),
                declaration: pair_decl(),
                index: 0,
            },
        };
        package.functions.push(pure_fn(
            1,
            "first",
            vec![(p_id, ptr_pair)],
            ptr_i32,
            field_proj,
        ));
        validate_runtime_promises(&package, &Protocols::default()).unwrap();
    }

    #[test]
    fn p4_rejects_external_pointer_field_read_and_write() {
        let p_id = n::LocalId { owner: 1, index: 0 };
        let ptr_pair = Term::Pointer(Box::new(pair_ty()));
        let ptr_i32 = Term::Pointer(Box::new(i32_ty()));
        let field_proj = n::Expr {
            source: src(10, 17),
            ty: ptr_i32.clone(),
            kind: K::PointerField {
                pointer: Box::new(n::Expr {
                    source: src(10, 11),
                    ty: ptr_pair.clone(),
                    kind: K::Local(p_id),
                }),
                declaration: pair_decl(),
                index: 0,
            },
        };

        let mut read_pkg = base_package_with_pair();
        read_pkg.functions.push(pure_fn(
            1,
            "read_first",
            vec![(p_id, ptr_pair.clone())],
            i32_ty(),
            n::Expr {
                source: src(10, 19),
                ty: i32_ty(),
                kind: K::ReadPointer(Box::new(field_proj.clone())),
            },
        ));
        let err = validate_runtime_promises(&read_pkg, &Protocols::default()).unwrap_err();
        assert!(err.message.contains("read_first"), "{err}");

        let mut write_pkg = base_package_with_pair();
        write_pkg.functions.push(pure_fn(
            2,
            "write_first",
            vec![(p_id, ptr_pair)],
            Term::Primitive(P::Void),
            n::Expr {
                source: src(20, 32),
                ty: Term::Primitive(P::Void),
                kind: K::WritePointer {
                    pointer: Box::new(field_proj),
                    value: Box::new(n::Expr {
                        source: src(30, 31),
                        ty: i32_ty(),
                        kind: K::Literal(n::Literal::SignedInteger(1)),
                    }),
                },
            },
        ));
        let err = validate_runtime_promises(&write_pkg, &Protocols::default()).unwrap_err();
        assert!(err.message.contains("write_first"), "{err}");
    }

    #[test]
    fn p4_rejects_escaping_projected_local_pointer() {
        let mut package = base_package_with_pair();
        let pair_id = n::LocalId { owner: 2, index: 0 };
        let ptr_pair = Term::Pointer(Box::new(pair_ty()));
        let ptr_i32 = Term::Pointer(Box::new(i32_ty()));
        let pair_literal = n::Expr {
            source: src(10, 20),
            ty: pair_ty(),
            kind: K::Record {
                declaration: pair_decl(),
                fields: vec![
                    n::Expr {
                        source: src(12, 13),
                        ty: i32_ty(),
                        kind: K::Literal(n::Literal::SignedInteger(7)),
                    },
                    n::Expr {
                        source: src(15, 17),
                        ty: i32_ty(),
                        kind: K::Literal(n::Literal::SignedInteger(42)),
                    },
                ],
            },
        };
        let escaping = n::Expr {
            source: src(21, 35),
            ty: ptr_i32.clone(),
            kind: K::PointerField {
                pointer: Box::new(n::Expr {
                    source: src(21, 29),
                    ty: ptr_pair,
                    kind: K::AddressOf(Box::new(n::Expr {
                        source: src(21, 25),
                        ty: pair_ty(),
                        kind: K::Local(pair_id),
                    })),
                }),
                declaration: pair_decl(),
                index: 0,
            },
        };
        let body = n::Expr {
            source: src(1, 36),
            ty: ptr_i32.clone(),
            kind: K::Block {
                statements: vec![n::Expr {
                    source: src(5, 20),
                    ty: Term::Primitive(P::Void),
                    kind: K::Let {
                        binding: pair_id,
                        value: Box::new(pair_literal),
                    },
                }],
                result: Some(Box::new(escaping)),
            },
        };
        package
            .functions
            .push(pure_fn(3, "escape_local", vec![], ptr_i32, body));
        let err = validate_runtime_promises(&package, &Protocols::default()).unwrap_err();
        assert!(err.message.contains("escape_local"), "{err}");
    }

    fn copy_drop_str_protocols(package: &mut n::Package) -> Protocols {
        let copy_decl = DeclarationId {
            package: 1,
            local: 100,
        };
        let drop_decl = DeclarationId {
            package: 1,
            local: 102,
        };
        let drop_self = DeclarationId {
            package: 1,
            local: 103,
        };
        let drop_method_decl = DeclarationId {
            package: 1,
            local: 105,
        };
        package.traits.push(n::Trait {
            declaration: copy_decl,
            self_parameter: DeclarationId {
                package: 1,
                local: 101,
            },
            name: "Copy".into(),
            comptime_only: false,
            type_parameters: vec![],
            parameter_types: vec![],
            associated: vec![],
            requirements: vec![],
            capabilities: vec![],
            parents: vec![],
            methods: vec![],
        });
        package.traits.push(n::Trait {
            declaration: drop_decl,
            self_parameter: drop_self,
            name: "Drop".into(),
            comptime_only: false,
            type_parameters: vec![],
            parameter_types: vec![],
            associated: vec![],
            requirements: vec![],
            capabilities: vec![],
            parents: vec![],
            methods: vec![n::MethodContract {
                source: src(0, 1),
                phase: n::TraitPhase::Runtime,
                is_quote: false,
                is_optional: false,
                pure: false,
                is_unsafe: false,
                is_spec: false,
                type_arguments: vec![],
                type_parameters: vec![],
                capabilities: vec![],
                program: Default::default(),
                parameter_bindings: vec![n::LocalId {
                    owner: 105,
                    index: 0,
                }],
                by_value_receiver: false,
                by_reference_receiver: true,
                declaration: drop_method_decl,
                name: "drop".into(),
                signature: Term::Function {
                    parameters: vec![nir::Parameter {
                        sort: Sort::Runtime,
                        ty: Term::Pointer(Box::new(Term::Rigid {
                            declaration: drop_self,
                            sort: Sort::Type,
                        })),
                    }],
                    result: Box::new(Term::Primitive(P::Void)),
                }
                .into(),
                requirements: vec![],
                default: None,
            }],
        });
        package.implementations.push(n::Implementation {
            declaration: DeclarationId {
                package: 1,
                local: 104,
            },
            phases: Default::default(),
            interface: Some(copy_decl),
            interface_arguments: vec![],
            subject: Term::Primitive(P::Str),
            type_parameters: vec![],
            parameter_types: vec![],
            requirements: vec![],
            capabilities: vec![],
            methods: vec![],
            associated: vec![],
            associated_initializers: vec![],
        });
        Protocols {
            copy: Some(copy_decl),
            drop: Some(drop_decl),
        }
    }

    #[test]
    fn p4_accepts_pure_function_calling_pure_str_helper() {
        let str_ty = Term::Primitive(P::Str);
        let bool_ty = Term::Primitive(P::Bool);
        let helper_decl = DeclarationId {
            package: 1,
            local: 10,
        };
        let helper_sig = Term::Function {
            parameters: vec![nir::Parameter {
                sort: Sort::Runtime,
                ty: str_ty.clone(),
            }],
            result: Box::new(bool_ty.clone()),
        };
        let s_helper = n::LocalId {
            owner: 10,
            index: 0,
        };
        let s_caller = n::LocalId {
            owner: 11,
            index: 0,
        };
        let mut package = n::Package::default();
        let protocols = copy_drop_str_protocols(&mut package);
        package.functions.push(pure_fn(
            10,
            "str_helper",
            vec![(s_helper, str_ty.clone())],
            bool_ty.clone(),
            n::Expr {
                source: src(1, 5),
                ty: bool_ty.clone(),
                kind: K::Literal(n::Literal::Bool(true)),
            },
        ));
        package.functions.push(pure_fn(
            11,
            "str_caller",
            vec![(s_caller, str_ty.clone())],
            bool_ty.clone(),
            n::Expr {
                source: src(10, 25),
                ty: bool_ty,
                kind: K::Call {
                    callee: Box::new(n::Expr {
                        source: src(10, 20),
                        ty: helper_sig,
                        kind: K::Function(helper_decl),
                    }),
                    arguments: vec![n::CallArgument {
                        passing: n::ArgumentPassing::Value,
                        parameter: 0,
                        value: n::Expr {
                            source: src(21, 22),
                            ty: str_ty,
                            kind: K::Local(s_caller),
                        },
                        is_default: false,
                    }],
                    parameter_bindings: vec![],
                    env_arguments: vec![],
                },
            },
        ));
        validate_runtime_promises(&package, &protocols).unwrap();
    }

    #[test]
    fn p4_still_rejects_impure_str_helper_and_escaping_local_str_pointer() {
        let str_ty = Term::Primitive(P::Str);
        let bool_ty = Term::Primitive(P::Bool);
        let ptr_bool = Term::Pointer(Box::new(bool_ty.clone()));
        let bad_decl = DeclarationId {
            package: 1,
            local: 20,
        };
        let bad_sig = Term::Function {
            parameters: vec![
                nir::Parameter {
                    sort: Sort::Runtime,
                    ty: str_ty.clone(),
                },
                nir::Parameter {
                    sort: Sort::Runtime,
                    ty: ptr_bool.clone(),
                },
            ],
            result: Box::new(bool_ty.clone()),
        };
        let s_bad = n::LocalId {
            owner: 20,
            index: 0,
        };
        let flag_bad = n::LocalId {
            owner: 20,
            index: 1,
        };
        let bad_write = n::Function {
            interface: nir::program::FunctionDeclaration {
                source: src(1, 20),
                phase: n::FunctionPhase::Runtime,
                inline: false,
                pure: false,
                is_unsafe: false,
                declaration: bad_decl,
                name: "bad_write".into(),
                signature: bad_sig.clone(),
                parameters: vec![s_bad, flag_bad],
                env_parameters: vec![],
                type_parameters: vec![],
                requirements: vec![],
                capabilities: vec![],
                preconditions: vec![],
                postconditions: vec![],
                outcomes: None,
                result_reachability: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                entry_snapshots: vec![],
                defaults: vec![],
            },
            body: n::Expr {
                source: src(1, 20),
                ty: bool_ty.clone(),
                kind: K::Block {
                    statements: vec![n::Expr {
                        source: src(2, 14),
                        ty: Term::Primitive(P::Void),
                        kind: K::WritePointer {
                            pointer: Box::new(n::Expr {
                                source: src(2, 8),
                                ty: ptr_bool.clone(),
                                kind: K::Local(flag_bad),
                            }),
                            value: Box::new(n::Expr {
                                source: src(11, 15),
                                ty: bool_ty.clone(),
                                kind: K::Literal(n::Literal::Bool(true)),
                            }),
                        },
                    }],
                    result: Some(Box::new(n::Expr {
                        source: src(16, 20),
                        ty: bool_ty.clone(),
                        kind: K::Literal(n::Literal::Bool(true)),
                    })),
                },
            },
            runtime_deliveries: Default::default(),
        };
        let s_caller = n::LocalId {
            owner: 21,
            index: 0,
        };
        let flag_caller = n::LocalId {
            owner: 21,
            index: 1,
        };
        let mut impure_pkg = n::Package::default();
        let impure_protocols = copy_drop_str_protocols(&mut impure_pkg);
        impure_pkg.functions.push(bad_write);
        impure_pkg.functions.push(pure_fn(
            21,
            "impure_str_caller",
            vec![(s_caller, str_ty.clone()), (flag_caller, ptr_bool.clone())],
            bool_ty,
            n::Expr {
                source: src(30, 50),
                ty: Term::Primitive(P::Bool),
                kind: K::Call {
                    callee: Box::new(n::Expr {
                        source: src(30, 39),
                        ty: bad_sig,
                        kind: K::Function(bad_decl),
                    }),
                    arguments: vec![
                        n::CallArgument {
                            passing: n::ArgumentPassing::Value,
                            parameter: 0,
                            value: n::Expr {
                                source: src(40, 41),
                                ty: str_ty.clone(),
                                kind: K::Local(s_caller),
                            },
                            is_default: false,
                        },
                        n::CallArgument {
                            passing: n::ArgumentPassing::Value,
                            parameter: 1,
                            value: n::Expr {
                                source: src(43, 47),
                                ty: ptr_bool,
                                kind: K::Local(flag_caller),
                            },
                            is_default: false,
                        },
                    ],
                    parameter_bindings: vec![],
                    env_arguments: vec![],
                },
            },
        ));
        let err = validate_runtime_promises(&impure_pkg, &impure_protocols).unwrap_err();
        assert!(err.message.contains("impure_str_caller"), "{err}");

        let ptr_str = Term::Pointer(Box::new(str_ty.clone()));
        let local_str = n::LocalId {
            owner: 22,
            index: 0,
        };
        let mut leak_pkg = n::Package::default();
        let leak_protocols = copy_drop_str_protocols(&mut leak_pkg);
        leak_pkg.functions.push(pure_fn(
            22,
            "leak_str",
            vec![],
            ptr_str.clone(),
            n::Expr {
                source: src(1, 30),
                ty: ptr_str.clone(),
                kind: K::Block {
                    statements: vec![n::Expr {
                        source: src(2, 15),
                        ty: Term::Primitive(P::Void),
                        kind: K::Let {
                            binding: local_str,
                            value: Box::new(n::Expr {
                                source: src(11, 14),
                                ty: str_ty.clone(),
                                kind: K::Literal(n::Literal::String("x".into())),
                            }),
                        },
                    }],
                    result: Some(Box::new(n::Expr {
                        source: src(16, 25),
                        ty: ptr_str,
                        kind: K::AddressOf(Box::new(n::Expr {
                            source: src(16, 17),
                            ty: str_ty,
                            kind: K::Local(local_str),
                        })),
                    })),
                },
            },
        ));
        let err = validate_runtime_promises(&leak_pkg, &leak_protocols).unwrap_err();
        assert!(err.message.contains("leak_str"), "{err}");
    }

    #[test]
    fn runtime_pure_fn_admits_pure_comptime_callees_and_static_str_literals() {
        let src = |start, end| n::SourceRange { start, end };
        let u8_ty = Term::Primitive(P::U8);
        let str_ty = Term::Primitive(P::Str);
        let ct_fn_ty = |pure: bool, is_unsafe: bool| {
            let base = Term::ComptimeFunction(Box::new(Term::Function {
                parameters: vec![nir::Parameter {
                    sort: Sort::Runtime,
                    ty: u8_ty.clone(),
                }],
                result: Box::new(u8_ty.clone()),
            }));
            if is_unsafe {
                Term::UnsafeFunction(Box::new(base))
            } else if pure {
                Term::PureFunction(Box::new(base))
            } else {
                base
            }
        };
        let build_pkg = |ct_pure: bool, ct_unsafe: bool| {
            let mut pkg = n::Package::default();
            let ct_decl = DeclarationId {
                package: 0,
                local: 100,
            };
            let ct_param = n::LocalId {
                owner: 100,
                index: 0,
            };
            pkg.functions.push(n::Function {
                interface: nir::program::FunctionDeclaration {
                    declaration: ct_decl,
                    name: "ct_helper".into(),
                    source: src(1, 10),
                    phase: n::FunctionPhase::Comptime,
                    inline: false,
                    pure: ct_pure,
                    is_unsafe: ct_unsafe,
                    type_parameters: vec![],
                    parameters: vec![ct_param],
                    env_parameters: vec![],
                    defaults: vec![],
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
                    signature: Term::Function {
                        parameters: vec![nir::Parameter {
                            sort: Sort::Runtime,
                            ty: u8_ty.clone(),
                        }],
                        result: Box::new(u8_ty.clone()),
                    },
                },
                body: n::Expr {
                    source: src(2, 9),
                    ty: u8_ty.clone(),
                    kind: K::Local(ct_param),
                },
                runtime_deliveries: Default::default(),
            });
            pkg.functions.push(n::Function {
                interface: nir::program::FunctionDeclaration {
                    declaration: DeclarationId {
                        package: 0,
                        local: 101,
                    },
                    name: "rt_caller".into(),
                    source: src(20, 40),
                    phase: n::FunctionPhase::Runtime,
                    inline: false,
                    pure: true,
                    is_unsafe: false,
                    type_parameters: vec![],
                    parameters: vec![],
                    env_parameters: vec![],
                    defaults: vec![],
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
                    signature: Term::Function {
                        parameters: vec![],
                        result: Box::new(u8_ty.clone()),
                    },
                },
                body: n::Expr {
                    source: src(25, 39),
                    ty: u8_ty.clone(),
                    kind: K::Call {
                        callee: Box::new(n::Expr {
                            source: src(25, 34),
                            ty: ct_fn_ty(ct_pure, ct_unsafe),
                            kind: K::Function(ct_decl),
                        }),
                        arguments: vec![n::CallArgument {
                            passing: n::ArgumentPassing::Value,
                            parameter: 0,
                            value: n::Expr {
                                source: src(35, 36),
                                ty: u8_ty.clone(),
                                kind: K::Literal(n::Literal::UnsignedInteger(1)),
                            },
                            is_default: false,
                        }],
                        parameter_bindings: vec![],
                        env_arguments: vec![],
                    },
                },
                runtime_deliveries: Default::default(),
            });
            pkg
        };

        // Pure, safe comptime callee is admitted by P4.
        assert!(validate_runtime_promises(&build_pkg(true, false), &Protocols::default()).is_ok());
        // Non-pure comptime callee is rejected by P4.
        assert!(
            validate_runtime_promises(&build_pkg(false, false), &Protocols::default()).is_err()
        );
        // Unsafe comptime callee is rejected by P4 even if marked pure.
        assert!(validate_runtime_promises(&build_pkg(true, true), &Protocols::default()).is_err());

        // Static `str` literal return is admitted by P4 without granting Copy to `str`.
        let mut str_pkg = n::Package::default();
        str_pkg.functions.push(n::Function {
            interface: nir::program::FunctionDeclaration {
                declaration: DeclarationId {
                    package: 0,
                    local: 102,
                },
                name: "static_label".into(),
                source: src(50, 70),
                phase: n::FunctionPhase::Runtime,
                inline: false,
                pure: true,
                is_unsafe: false,
                type_parameters: vec![],
                parameters: vec![],
                env_parameters: vec![],
                defaults: vec![],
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
                signature: Term::Function {
                    parameters: vec![],
                    result: Box::new(str_ty.clone()),
                },
            },
            body: n::Expr {
                source: src(55, 65),
                ty: str_ty,
                kind: K::Literal(n::Literal::String("INFO".into())),
            },
            runtime_deliveries: Default::default(),
        });
        assert!(validate_runtime_promises(&str_pkg, &Protocols::default()).is_ok());
    }
}

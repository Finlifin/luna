//! Compiled trait calls retain their public interface around the chosen body.
#[path = "support/execution.rs"]
#[allow(dead_code)]
mod support;
use comptime_interpretor::{Budget, ErrorKind, Interpreter, Value};

#[test]
fn interface_defaults_use_declaration_bindings_and_method_values_compile() {
    let package = support::compile(
        "trait Choose {
        comptime fn choose(self,value:bool,.first:bool=not value,.last:bool=first)->bool;
        }
        struct Host {}
        impl Choose for Host {comptime fn choose(self,input:bool,a:bool,b:bool)->bool {b}}
        comptime fn direct()->bool {Host {}.as(Choose).choose(true)}
        comptime fn overridden()->bool {Host {}.as(Choose).choose(true,.first=true)}
        comptime fn stored()->bool {let f=Host.as(Choose).choose;f(Host {},true,false,true)}
        trait Echo where T {comptime fn echo(value:T)->T;}
        impl Echo<T> for Host where T {comptime fn echo(input:T)->T {input}}
        comptime fn specialized()->bool {Host.as(Echo<bool>).echo(true)}",
    );
    for compiled in [false, true] {
        let mut vm = if compiled {
            Interpreter::for_comptime(&package, Budget::default()).unwrap()
        } else {
            Interpreter::for_comptime_tree(&package, Budget::default()).unwrap()
        };
        for (name, value) in [
            ("direct", false),
            ("overridden", true),
            ("stored", true),
            ("specialized", true),
        ] {
            let id = support::id(&package, name);
            let before = vm.bytecode_invocations();
            assert_eq!(
                vm.invoke(id, vec![])
                    .unwrap_or_else(|e| panic!("{name}: {e:?}")),
                Value::Bool(value),
                "{name}"
            );
            assert_eq!(
                vm.bytecode_invocations() - before,
                if compiled { 2 } else { 0 },
                "{name}"
            );
        }
    }
    let package = std::sync::Arc::new(package);
    let mut session = comptime_interpretor::CodeSession::new(package.clone());
    for _ in 0..2 {
        let mut vm =
            Interpreter::for_comptime_in_session(&package, &mut session, &mut Budget::default())
                .unwrap();
        for (name, expected) in [
            ("direct", false),
            ("overridden", true),
            ("stored", true),
            ("specialized", true),
        ] {
            let value = vm
                .with_code_session(&mut session, |vm| {
                    vm.invoke(support::id(&package, name), vec![])
                })
                .unwrap();
            assert_eq!(value, Value::Bool(expected), "session call {name}");
        }
    }
}

#[test]
fn interface_preconditions_and_postconditions_survive_weaker_implementations() {
    let mut package = support::compile(
        "trait Service {
        comptime fn accept(value:bool)->result:bool where requires value, ensures result;
        }
        impl Service for bool {comptime fn accept(input:bool)->bool {true}}
        comptime fn run(value:bool)->bool {assumes value;bool.as(Service).accept(value)}",
    );
    // Remove only the caller proof after elaboration to test the retained
    // interface boundary independently of source proof admission.
    let run = package
        .functions
        .iter_mut()
        .find(|f| f.name == "run")
        .unwrap();
    let nir::program::ExprKind::Block { statements, .. } = &mut run.body.kind else {
        panic!("run block")
    };
    statements.clear();
    let id = support::id(&package, "run");
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    for value in [false, true, false, true] {
        let before = vm.bytecode_invocations();
        let result = vm.invoke(id, vec![Value::Bool(value)]);
        if value {
            assert_eq!(result.unwrap(), Value::Bool(true));
        } else {
            assert_eq!(result.unwrap_err().kind, ErrorKind::ProgramContractRejected);
        }
        assert_eq!(
            vm.bytecode_invocations() - before,
            if value { 2 } else { 1 }
        );
    }
    let mut forged = package.clone();
    let body = forged
        .functions
        .iter_mut()
        .find(|f| f.name == "accept")
        .unwrap();
    body.body.kind = nir::program::ExprKind::Literal(nir::program::Literal::Bool(false));
    let mut vm = Interpreter::for_comptime(&forged, Budget::default()).unwrap();
    assert_eq!(
        vm.invoke(id, vec![Value::Bool(true)]).unwrap_err().kind,
        ErrorKind::ProgramContractRejected
    );
    assert_eq!(vm.bytecode_invocations(), 2);

    // Each fresh VM reuses declaration metadata, but must check the current
    // arguments and returned value even after a previous successful call.
    for (source, accepts_true) in [(package, true), (forged, false)] {
        let source = std::sync::Arc::new(source);
        let mut session = comptime_interpretor::CodeSession::new(source.clone());
        for value in [true, false, true, false] {
            let mut vm =
                Interpreter::for_comptime_in_session(&source, &mut session, &mut Budget::default())
                    .unwrap();
            let result =
                vm.with_code_session(&mut session, |vm| vm.invoke(id, vec![Value::Bool(value)]));
            if value && accepts_true {
                assert_eq!(result.unwrap(), Value::Bool(true));
            } else {
                assert_eq!(result.unwrap_err().kind, ErrorKind::ProgramContractRejected);
            }
            // A denied precondition must not enter the implementation; a
            // denied postcondition is observed only after its body executes.
            assert_eq!(vm.bytecode_invocations(), if value { 2 } else { 1 });
        }
    }
}

#[test]
fn nested_interface_exits_keep_independent_entry_snapshots() {
    let package = support::compile(
        "trait Echo {
        comptime fn echo(value:bool)->result:bool where ensures result == value'old;
        }
        impl Echo for bool {comptime fn echo(input:bool)->bool {input}}
        trait Wrap {
        comptime fn wrap(value:bool)->result:bool where ensures result == value'old;
        }
        impl Wrap for bool {comptime fn wrap(input:bool)->bool {bool.as(Echo).echo(input)}}
        comptime fn run(value:bool)->bool {bool.as(Wrap).wrap(value)}",
    );
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    for value in [false, true, false] {
        let before = vm.bytecode_invocations();
        assert_eq!(
            vm.invoke(support::id(&package, "run"), vec![Value::Bool(value)])
                .unwrap(),
            Value::Bool(value)
        );
        assert_eq!(vm.bytecode_invocations() - before, 3);
    }
}

#[test]
fn dynamic_trait_instances_keep_interface_defaults_and_contracts_in_bytecode() {
    let package = support::compile(
        "trait Choose {
            comptime fn choose(.value:bool=flag)->result:bool
            where flag:bool, ensures result == value;
        }
        struct Host {}
        impl Choose for Host {
            comptime fn choose(input:bool)->bool where flag:bool {input}
        }
        comptime fn run(flag:bool)->bool {Host.as(Choose).choose<flag>()}
        comptime fn overridden(flag:bool)->bool {Host.as(Choose).choose<flag>(.value=flag)}",
    );
    for name in ["run", "overridden"] {
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        for flag in [true, false, true] {
            let before = vm.bytecode_invocations();
            assert_eq!(
                vm.invoke(support::id(&package, name), vec![Value::Bool(flag)])
                    .unwrap(),
                Value::Bool(flag)
            );
            assert_eq!(vm.bytecode_invocations() - before, 2, "{name}");
        }
    }
    let mut forged = package.clone();
    forged
        .functions
        .iter_mut()
        .find(|f| f.name == "choose")
        .unwrap()
        .body
        .kind = nir::program::ExprKind::Literal(nir::program::Literal::Bool(true));
    let mut vm = Interpreter::for_comptime(&forged, Budget::default()).unwrap();
    for flag in [false, true, false, true] {
        let before = vm.bytecode_invocations();
        let result = vm.invoke(support::id(&forged, "run"), vec![Value::Bool(flag)]);
        if flag {
            assert_eq!(result.unwrap(), Value::Bool(true));
        } else {
            assert_eq!(result.unwrap_err().kind, ErrorKind::ProgramContractRejected);
        }
        assert_eq!(vm.bytecode_invocations() - before, 2);
    }
}

#[test]
fn dynamic_ordinary_instances_freeze_inputs_and_specialize_defaults_in_bytecode() {
    let package = support::compile(
        "comptime fn choose(.value:bool=flag)->bool where flag:bool {value}
        comptime fn select()->bool where flag:bool {flag}
        comptime fn run()->bool {
            var flag=true;
            let first=select<flag>;
            flag=false;
            let second=select<flag>;
            first() and not second() and not choose<flag>()
        }
        comptime fn early()->bool {choose<do {return true;}>()}",
    );
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    for (name, count) in [("run", 4), ("early", 1), ("run", 4)] {
        let before = vm.bytecode_invocations();
        assert_eq!(
            vm.invoke(support::id(&package, name), vec![]).unwrap(),
            Value::Bool(true)
        );
        assert_eq!(vm.bytecode_invocations() - before, count, "{name}");
    }
}

#[test]
fn associated_values_are_selected_without_forcing_function_tree_fallback() {
    let mut package = support::compile(
        "typealias Char=.char'builtin;
        pure comptime trait Flag {assoc enabled:bool=true;}
        comptime impl Flag for bool {}
        comptime impl Flag for Char {assoc enabled:bool=false;}
        comptime fn run()->bool {bool.as(Flag).enabled and not Char.as(Flag).enabled}",
    );
    let run = package
        .functions
        .iter()
        .find(|function| function.name == "run")
        .unwrap();
    assert!(run.body.to_string().contains("(associated-value "));
    let roots = [iir::InstanceKey {
        declaration: support::id(&package, "run"),
        arguments: vec![].into(),
    }];
    package.dispatch_instances = elaboration::materialization::dispatch_instances_for_invocation(
        &package,
        &roots,
        Default::default(),
    )
    .unwrap()
    .into();
    let graph = elaboration::materialization::instantiate(
        &package,
        &roots,
        Default::default(),
        Default::default(),
    )
    .unwrap();
    for materialized in [false, true] {
        for compiled in [false, true] {
            let mut vm = match (materialized, compiled) {
                (true, true) => Interpreter::from_iir_for_comptime(&graph, Budget::default()),
                (true, false) => Interpreter::from_iir_for_comptime_tree(&graph, Budget::default()),
                (false, true) => Interpreter::for_comptime(&package, Budget::default()),
                (false, false) => Interpreter::for_comptime_tree(&package, Budget::default()),
            }
            .unwrap();
            for iteration in 0..2 {
                let compilations = vm.bytecode_compilations();
                let before = vm.bytecode_invocations();
                assert_eq!(
                    if materialized {
                        vm.invoke_instance(&graph.roots[0], vec![])
                    } else {
                        vm.invoke(roots[0].declaration, vec![])
                    }
                    .unwrap(),
                    Value::Bool(true)
                );
                assert_eq!(vm.bytecode_invocations() - before, usize::from(compiled));
                if iteration == 1 {
                    assert_eq!(vm.bytecode_compilations(), compilations);
                }
            }
        }
    }
}

#[test]
fn associated_code_keeps_generic_interfaces_subjects_and_dependent_domains_distinct() {
    let mut package = support::compile(
        "typealias Char=.char'builtin;
        comptime fn invert(value:bool)->bool {not value}
        pure comptime trait Flags where enabled:bool {
            assoc flag:bool=invert(enabled);
        }
        struct Holder where enabled:bool {}
        struct Other {}
        comptime impl Flags<enabled> for Holder<enabled> where enabled:bool {}
        comptime impl Flags<true> for Other {assoc flag:bool=true;}
        pure comptime trait Data where T,value:T {assoc data:T=value;}
        comptime impl Data<bool,true> for Other {}
        comptime impl Data<Char,'x'> for Other {}
        comptime fn run(select:bool)->bool {
            let selected=if select {
                Holder<true>.as(Flags<true>).flag
            } else {
                Holder<false>.as(Flags<false>).flag
            };
            selected == not select and Other.as(Flags<true>).flag
                and Other.as(Data<bool,true>).data
                and Other.as(Data<Char,'x'>).data == 'x'
        }",
    );
    let roots = [iir::InstanceKey {
        declaration: support::id(&package, "run"),
        arguments: vec![].into(),
    }];
    package.dispatch_instances = elaboration::materialization::dispatch_instances_for_invocation(
        &package,
        &roots,
        Default::default(),
    )
    .unwrap()
    .into();
    let graph = elaboration::materialization::instantiate(
        &package,
        &roots,
        Default::default(),
        Default::default(),
    )
    .unwrap();
    for materialized in [false, true] {
        for compiled in [false, true] {
            let mut vm = match (materialized, compiled) {
                (false, false) => Interpreter::for_comptime_tree(&package, Budget::default()),
                (false, true) => Interpreter::for_comptime(&package, Budget::default()),
                (true, false) => Interpreter::from_iir_for_comptime_tree(&graph, Budget::default()),
                (true, true) => Interpreter::from_iir_for_comptime(&graph, Budget::default()),
            }
            .unwrap();
            for (iteration, selected) in [true, false, false, true].into_iter().enumerate() {
                let compilations = vm.bytecode_compilations();
                let calls = vm.bytecode_invocations();
                let result = if materialized {
                    vm.invoke_instance(&graph.roots[0], vec![Value::Bool(selected)])
                } else {
                    vm.invoke(roots[0].declaration, vec![Value::Bool(selected)])
                }
                .unwrap();
                assert_eq!(result, Value::Bool(true));
                assert_eq!(vm.bytecode_invocations() > calls, compiled);
                if iteration >= 2 {
                    assert_eq!(vm.bytecode_compilations(), compilations);
                }
            }
        }
    }
}

#[test]
fn cached_associated_code_creates_independent_stateful_closure_values() {
    let mut package = support::compile(
        "typealias Counter=%{value:bool} comptime fn()->bool;
        comptime fn counter(initial:bool)->Counter {
            var value:bool=initial;
            || {value=not value;value}
        }
        typealias Pair=%{left:Counter,right:Counter} comptime fn()->bool;
        comptime fn pair()->Pair {
            let left=counter(false);
            let right=left;
            || {left() and not right()}
        }
        struct Packet {left:Counter,right:Counter}
        comptime fn packet()->Packet {
            let next=counter(false);
            Packet {left:next,right:next}
        }
        pure comptime trait Counters where initial:bool {
            assoc next:Counter=counter(initial);
            assoc paired:Pair=pair();
            assoc packed:Packet=packet();
        }
        struct Host {}
        comptime impl Counters<initial> for Host where initial:bool {}
        comptime fn run()->bool {
            let first=Host.as(Counters<false>).next;
            let second=Host.as(Counters<false>).next;
            let opposite=Host.as(Counters<true>).next;
            let paired=Host.as(Counters<false>).paired;
            let packed=Host.as(Counters<false>).packed;
            first() and second() and not first() and not opposite()
                and opposite() and not second() and paired() and paired()
                and packed.left() and not packed.right()
        }",
    );
    let roots = [iir::InstanceKey {
        declaration: support::id(&package, "run"),
        arguments: vec![].into(),
    }];
    package.dispatch_instances = elaboration::materialization::dispatch_instances_for_invocation(
        &package,
        &roots,
        Default::default(),
    )
    .unwrap()
    .into();
    let graph = elaboration::materialization::instantiate(
        &package,
        &roots,
        Default::default(),
        Default::default(),
    )
    .unwrap();
    for materialized in [false, true] {
        for compiled in [false, true] {
            let mut vm = match (materialized, compiled) {
                (false, false) => Interpreter::for_comptime_tree(&package, Budget::default()),
                (false, true) => Interpreter::for_comptime(&package, Budget::default()),
                (true, false) => Interpreter::from_iir_for_comptime_tree(&graph, Budget::default()),
                (true, true) => Interpreter::from_iir_for_comptime(&graph, Budget::default()),
            }
            .unwrap();
            for _ in 0..3 {
                let calls = vm.bytecode_invocations();
                let result = if materialized {
                    vm.invoke_instance(&graph.roots[0], vec![])
                } else {
                    vm.invoke(roots[0].declaration, vec![])
                }
                .unwrap();
                assert_eq!(
                    result,
                    Value::Bool(true),
                    "materialized={materialized} compiled={compiled}"
                );
                assert_eq!(vm.bytecode_invocations() > calls, compiled);
            }
        }
    }
    let package = std::sync::Arc::new(package);
    assert!(
        package
            .dispatch_instances
            .iter()
            .any(|instance| !instance.associated_initializers.is_empty())
    );
    let mut session = comptime_interpretor::CodeSession::new(package.clone());
    for iteration in 0..3 {
        let mut budget = Budget::default();
        let mut vm =
            Interpreter::for_comptime_in_session(&package, &mut session, &mut budget).unwrap();
        if iteration > 0 {
            assert_eq!(Budget::default().steps - budget.steps, 1);
        }
        assert_eq!(
            vm.with_code_session(&mut session, |vm| vm.invoke(roots[0].declaration, vec![]))
                .unwrap(),
            Value::Bool(true)
        );
    }
    let mut reordered = package.as_ref().clone();
    reordered.dispatch_instances.reverse();
    for instance in &mut reordered.dispatch_instances {
        instance.associated_initializers.reverse();
    }
    let mut vm =
        Interpreter::for_comptime_in_session(&reordered, &mut session, &mut Budget::default())
            .unwrap();
    assert_eq!(
        vm.invoke(roots[0].declaration, vec![]).unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn source_sessions_share_dispatch_world_but_recheck_each_invocation() {
    use comptime_interpretor::CodeSession;
    use std::sync::Arc;
    let mut package = support::compile(
        "pure comptime trait Flag {
            assoc enabled:bool=true;
            comptime fn invert(value:bool)->bool;
        }
        comptime impl Flag for bool {
            comptime fn invert(value:bool)->bool {not value}
        }
        comptime fn run(value:bool)->bool where requires value {
            bool.as(Flag).enabled and not bool.as(Flag).invert(value)
        }",
    );
    let root = support::id(&package, "run");
    package.dispatch_instances = elaboration::materialization::dispatch_instances_for_invocation(
        &package,
        &[iir::InstanceKey {
            declaration: root,
            arguments: vec![].into(),
        }],
        Default::default(),
    )
    .unwrap()
    .into();
    assert!(!package.dispatch_instances.is_empty());
    let source = Arc::new(package);
    let mut probe = CodeSession::new(source.clone());
    let mut cold = Budget::default();
    Interpreter::for_comptime_in_session(&source, &mut probe, &mut cold).unwrap();
    let cost = Budget::default().steps - cold.steps;
    assert!(cost > 1);
    let mut session = CodeSession::new(source.clone());
    let mut insufficient = Budget {
        steps: cost - 1,
        ..Budget::default()
    };
    assert!(
        Interpreter::for_comptime_in_session(&source, &mut session, &mut insufficient).is_err()
    );
    assert!(
        Interpreter::for_comptime_in_session(
            &source,
            &mut session,
            &mut Budget {
                steps: 1,
                ..Budget::default()
            },
        )
        .is_err()
    );
    for (iteration, value) in [true, false, true].into_iter().enumerate() {
        let mut budget = Budget::default();
        let mut vm =
            Interpreter::for_comptime_in_session(&source, &mut session, &mut budget).unwrap();
        if iteration > 0 {
            assert_eq!(Budget::default().steps - budget.steps, 1);
        }
        let result =
            vm.with_code_session(&mut session, |vm| vm.invoke(root, vec![Value::Bool(value)]));
        if value {
            assert_eq!(result.unwrap(), Value::Bool(true));
        } else {
            assert_eq!(result.unwrap_err().kind, ErrorKind::ProgramContractRejected);
        }
    }
    // Identical declaration IDs do not permit sharing positional evidence.
    let mut changed = source.as_ref().clone();
    changed.functions.reverse();
    changed.dispatch_instances.reverse();
    let mut budget = Budget::default();
    let mut vm = Interpreter::for_comptime_in_session(&changed, &mut session, &mut budget).unwrap();
    assert!(Budget::default().steps - budget.steps > 1);
    assert_eq!(
        vm.invoke(root, vec![Value::Bool(true)]).unwrap(),
        Value::Bool(true)
    );
    let mut tiny = Budget {
        steps: 1,
        ..Budget::default()
    };
    let mut vm = Interpreter::for_comptime_in_session(&source, &mut session, &mut tiny).unwrap();
    assert_eq!(tiny.steps, 0);
    assert_eq!(
        vm.invoke(root, vec![Value::Bool(true)]).unwrap_err().kind,
        ErrorKind::StepsExhausted
    );
}

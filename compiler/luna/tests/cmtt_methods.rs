//! Contextual-code methods: selection, receiver frames, clauses and contracts.
#[path = "support/execution.rs"]
#[allow(dead_code)]
mod support;
#[path = "support/sysroot_execution.rs"]
#[allow(dead_code)]
mod sysroot;
use comptime_interpretor::Value;
use support::run_iir as run;

#[test]
fn unresolved_contextual_method_classification_cannot_fall_back_to_data() {
    let source = "trait Need {}
        impl Need for T where T :- Need {}
        struct Holder where T {}
        impl Holder<T> where T :- Need {
            comptime fn code() -> <|- bool> { '(true) }
        }
        fn run() -> bool { const generated = Holder<bool>.code(); ~<generated> }";
    let failure = sysroot::compile(source).unwrap_err();
    assert!(
        failure.contains("contextual method classification is unsettled"),
        "{failure}"
    );
    assert_eq!(
        sysroot::run(&source.replace("struct Holder", "impl Need for bool {} struct Holder")),
        Value::Bool(true)
    );
}

#[test]
fn contextual_classification_depth_is_a_failure_not_an_ordinary_value() {
    for quote in ["'(true)", "'<value>"] {
        let nested = format!("{}{}{}", "do { ".repeat(40), quote, " }".repeat(40));
        let source = format!("fn run() -> bool {{ const code = {nested}; true }}");
        let failure = support::compile_with_protocols(&source, &Default::default()).unwrap_err();
        assert!(
            failure.contains("contextual code classification depth budget exhausted"),
            "{failure}"
        );
    }
}

#[test]
fn contextual_categories_use_implicit_capability_contracts_before_inherent_search() {
    for (signature, body, forwarding, call) in [
        (
            "comptime fn produce() -> <|- bool>",
            "'(true)",
            "T.produce()",
            "~<Caller.produce<Flag>()>",
        ),
        (
            "comptime fn produce() -> <bool -| value: bool>",
            "'<value>",
            "T.produce()",
            "do { const p = Caller.produce<Flag>(); let ~<p> = true; value }",
        ),
        (
            "comptime fn produce(code: <|- bool>) -> bool",
            "true",
            "T.produce(code)",
            "do { const result = Caller.produce<Flag>('(false)); result }",
        ),
    ] {
        let source = format!(
            "trait Producer {{ {signature}; }}
            struct Flag {{}}
            impl Producer for Flag {{ {signature} {{ {body} }} }}
            struct Caller {{
                pub {signature}
                where T :- Producer
                {{
                    {forwarding}
                }}
            }}
            fn run() -> bool {{ {call} }}"
        );
        assert_eq!(sysroot::run(&source), Value::Bool(true), "{signature}");
        let inherited = source
            .replace("struct Flag", "trait Child :- Producer {} struct Flag")
            .replace("struct Caller", "impl Child for Flag {} struct Caller")
            .replace("where T :- Producer", "where T :- Child");
        assert_eq!(sysroot::run(&inherited), Value::Bool(true), "{signature}");
        let ambiguous = source
            .replace(
                "trait Producer",
                &format!("trait Other {{ {signature}; }} trait Producer"),
            )
            .replace("where T :- Producer", "where T :- Producer + Other");
        let failure = sysroot::compile(&ambiguous).unwrap_err();
        assert!(failure.contains("ambiguous capability member"), "{failure}");
    }
}

#[test]
fn explicit_contextual_classification_respects_associated_member_shadowing() {
    for (signature, body) in [
        ("comptime fn produce() -> <|- bool>", "'(false)"),
        ("comptime fn produce() -> <bool -| value: bool>", "'<value>"),
        ("comptime fn produce(code: <|- bool>) -> bool", "false"),
    ] {
        let source = format!(
            "pure comptime trait Parent {{ {signature}; }}
            pure comptime trait Child :- Parent {{
                assoc produce: comptime fn() -> bool;
            }}
            comptime fn accept() -> bool {{ true }}
            struct Flag {{}}
            comptime impl Parent for Flag {{ {signature} {{ {body} }} }}
            comptime impl Child for Flag {{
                assoc produce: comptime fn() -> bool = accept;
            }}
            fn run() -> bool {{ const value = Flag.as(Child).produce(); value }}"
        );
        assert_eq!(sysroot::run(&source), Value::Bool(true), "{signature}");
        let diamond = source
            .replace(
                "struct Flag",
                "pure comptime trait Left :- Child {}
                pure comptime trait Right :- Child {}
                pure comptime trait Outer :- Left + Right {}
                struct Flag",
            )
            .replace(
                "fn run()",
                "comptime impl Left for Flag {}
                comptime impl Right for Flag {}
                comptime impl Outer for Flag {}
                fn run()",
            )
            .replace("Flag.as(Child)", "Flag.as(Outer)");
        assert_eq!(sysroot::run(&diamond), Value::Bool(true), "{signature}");
        let ordinary_method = source
            .replace(
                "assoc produce: comptime fn() -> bool;",
                "comptime fn produce() -> bool;",
            )
            .replace(
                "assoc produce: comptime fn() -> bool = accept;",
                "comptime fn produce() -> bool { accept() }",
            );
        assert_eq!(
            sysroot::run(&ordinary_method),
            Value::Bool(true),
            "{signature}"
        );
    }
}

#[test]
fn contextual_category_deduplication_does_not_merge_interface_instances() {
    let source = "pure comptime trait Parent where flag: bool {
            comptime fn produce() -> <|- bool>;
        }
        pure comptime trait Left :- Parent<true> {}
        pure comptime trait Right :- Parent<true> {}
        pure comptime trait Child :- Left + Right {}
        struct Flag {}
        comptime impl Parent<flag> for Flag
        where flag: bool
        {
            comptime fn produce() -> <|- bool> { '(flag) }
        }
        comptime impl Left for Flag {}
        comptime impl Right for Flag {}
        comptime impl Child for Flag {}
        fn run() -> bool { ~<Flag.as(Child).produce()> }";
    assert_eq!(sysroot::run(source), Value::Bool(true));
    let distinct = source.replace("Right :- Parent<true>", "Right :- Parent<false>");
    let failure = sysroot::compile(&distinct).unwrap_err();
    assert!(failure.contains("ambiguous inherited member"), "{failure}");
}

#[test]
fn contextual_classification_keeps_comptime_capability_source_priority() {
    let source = "trait Ordinary { comptime fn produce() -> bool; }
        pure comptime trait Code { comptime fn produce() -> <|- bool>; }
        struct Flag {}
        impl Ordinary for Flag { comptime fn produce() -> bool { false } }
        comptime impl Code for Flag { comptime fn produce() -> <|- bool> { '(true) } }
        comptime fn generate() -> <|- bool>
        where T :- Ordinary + Code
        {
            T.produce()
        }
        fn run() -> bool { ~<generate<Flag>()> }";
    assert_eq!(sysroot::run(source), Value::Bool(true));
}

#[test]
fn contextual_runtime_method_transport_preserves_the_public_contract() {
    let source =
        include_str!("../../../development/repros/cmtt-runtime-associated-method-transport.fl");
    let package = sysroot::compile(source).unwrap();
    let run = package.functions.iter().find(|f| f.name == "run").unwrap();
    let mut retained = 0;
    nir::visit::expressions(run, &mut 10_000, |expr, _| {
        if matches!(expr.kind, nir::program::ExprKind::TraitMethod { .. }) {
            assert!(matches!(
                &expr.ty,
                nir::Term::Function { result, .. }
                    if matches!(result.as_ref(), nir::Term::AssociatedType { .. })
            ));
            retained += 1;
        }
        Ok(())
    })
    .unwrap();
    assert!(retained > 0, "public method identity must survive staging");
    nir::phases::validate(&package).unwrap();
    let graph = luna::instantiation::instantiate(&package, "run", 1_000_000).unwrap();
    let mut vm = comptime_interpretor::Interpreter::from_iir(&graph, Default::default()).unwrap();
    assert_eq!(
        vm.invoke_instance(&graph.roots[0], vec![]).unwrap(),
        Value::Bool(true)
    );
    sysroot::compile(&source.replace(
        "fn make() -> bool {\n        true\n    }",
        "fn make() -> bool {\n        while true {}\n        false\n    }",
    ))
    .unwrap();
    let wrong = source
        .replace("callback: fn() -> bool", "callback: fn() -> char")
        .replace("< |- bool >", "< |- char >")
        .replace("fn run() -> bool", "fn run() -> char");
    assert!(sysroot::compile(&wrong).is_err());
}

#[test]
fn transported_runtime_methods_preserve_clause_domains_and_nested_storage() {
    for selected in [true, false] {
        let source = format!(
            "trait Factory where T {{
                assoc Item: Type;
                fn make() -> Item where enabled: bool;
            }}
            impl Factory<bool> for bool {{
                assoc Item: Type = bool;
                fn make() -> bool where enabled: bool {{ enabled }}
            }}
            struct Callback {{ apply: fn() -> bool }}
            comptime fn wrapper(value: Callback) -> <|- bool> {{ '(value.apply()) }}
            fn run() -> bool {{
                const callback = bool.as(Factory<bool>).make<{selected}>;
                ~<wrapper(Callback {{ apply: callback }})>
            }}"
        );
        assert_eq!(sysroot::run(&source), Value::Bool(selected));
        let ordinary = source
            .replace("struct Callback", "fn make() -> bool.as(Factory<bool>).Item where enabled: bool { enabled } struct Callback")
            .replace("const callback = bool.as(Factory<bool>).make", "const callback = make");
        assert_eq!(sysroot::run(&ordinary), Value::Bool(selected));
    }
}

#[test]
fn runtime_method_field_transport_obeys_explicit_conversion() {
    for selected in [true, false] {
        let source = format!(
            "trait Factory where T {{
                assoc Item: Type;
                fn make() -> Item where enabled: bool;
            }}
            impl Factory<bool> for bool {{
                assoc Item: Type = bool;
                fn make() -> bool where enabled: bool {{ enabled }}
            }}
            struct Callback {{ apply: fn() -> bool }}
            comptime fn wrapper(value: Callback) -> <|- bool> {{ '(value.apply()) }}
            fn run() -> bool {{
                const callback = bool.as(Factory<bool>).make<{selected}>;
                ~<wrapper(Callback {{ apply: callback }})>
            }}"
        );
        let ordinary = source
            .replace("struct Callback", "fn make() -> bool.as(Factory<bool>).Item where enabled: bool { enabled } struct Callback")
            .replace("const callback = bool.as(Factory<bool>).make", "const callback = make");
        // Isolate method identity transport with an explicit local protocol.
        // This does not claim that builtin provides callable conversion, nor
        // grant a user package an orphan implementation of builtin.Splice.
        for source in [source, ordinary] {
            let source = format!(
                "typealias Type = .Type'builtin;
                trait Transfer {{
                    assoc RuntimeTarget: Type;
                    fn splice(comptime data: Self) -> RuntimeTarget;
                }}
                impl Transfer for fn() -> bool {{
                    assoc RuntimeTarget: Type = fn() -> bool;
                    fn splice(comptime data: fn() -> bool) -> fn() -> bool {{ data }}
                }}
                fn alternate() -> bool {{ {} }}
                {source}",
                !selected
            );
            let start = source.find("impl Transfer for fn() -> bool").unwrap();
            let end = source.find("fn alternate()").unwrap();
            let missing = format!("{}{}", &source[..start], &source[end..]);
            let failure = support::compile_with_bindings(
                &missing,
                &Default::default(),
                Some("input.Transfer"),
            )
            .unwrap_err();
            assert!(
                failure.contains("while selecting cross-stage Splice conversion from"),
                "{failure}"
            );
            assert!(failure.contains("no-applicable-candidate"), "{failure}");
            for (source, expected) in [
                (source.clone(), selected),
                (source.replace("{ data }", "{ alternate }"), !selected),
            ] {
                let package = support::compile_with_bindings(
                    &source,
                    &Default::default(),
                    Some("input.Transfer"),
                )
                .unwrap();
                let graph = luna::instantiation::instantiate(&package, "run", 1_000_000).unwrap();
                let mut vm =
                    comptime_interpretor::Interpreter::from_iir(&graph, Default::default())
                        .unwrap();
                assert_eq!(
                    vm.invoke_instance(&graph.roots[0], vec![]).unwrap(),
                    Value::Bool(expected)
                );
            }
        }
    }
}

#[test]
fn projected_comptime_callees_are_invoked_before_result_delivery() {
    let definitions = "struct Callback { apply: comptime fn(bool) -> bool }
        struct Nested { callback: Callback }
        comptime fn invert(value: bool) -> bool { not value }";
    for body in [
        "const data = Nested { callback: Callback { apply: invert } };
         fn run() -> bool { data.callback.apply(false) }",
        "const data = Nested { callback: Callback { apply: invert } };
         comptime fn wrapper() -> <|- bool> { '(data.callback.apply(false)) }
         fn run() -> bool { ~<wrapper()> }",
    ] {
        assert_eq!(
            sysroot::run(&format!("{definitions} {body}")),
            Value::Bool(true)
        );
    }
    let invalid = format!(
        "{definitions}
        const data = Nested {{ callback: Callback {{ apply: invert }} }};
        fn run(value: bool) -> bool {{ data.callback.apply(value) }}"
    );
    let failure = sysroot::compile(&invalid).unwrap_err();
    assert!(failure.contains("runtime parameter"), "{failure}");
}

#[test]
fn contextual_calls_observe_associated_signatures_through_public_library_types() {
    let source = "trait Source {
            assoc Output: Type;
            comptime fn produce() -> Output;
        }
        impl Source for bool {
            assoc Output: Type = meta.List<bool>;
            comptime fn produce() -> meta.List<bool> { [true, false] }
        }
        comptime fn identity(value: T) -> T where T { value }
        comptime fn code() -> <|- bool> {
            let values = identity(bool.as(Source).produce());
            let good = values.length() == 2 and values[0] and not values[1];
            '(good)
        }
        fn run() -> bool { ~<code()> }";
    assert_eq!(sysroot::run(source), Value::Bool(true));
}

#[test]
fn trait_pattern_method_results_use_success_output_context() {
    let source = "trait Make {fn make()->Self;} impl Make for bool {fn make()->bool {true}}
        trait Builder {comptime fn pattern()-><bool -| value:T> where T :- Make;}
        struct Flag {} impl Builder for Flag {
            comptime fn pattern()-><bool -| value:T> where T :- Make {'<(_ and T.as(Make).make() is value)>}
        }
        fn run()->bool {const p:<bool -| value:bool> = Flag.as(Builder).pattern();false match {~<p> => value,_ => false}}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn trait_code_method_pattern_parameters_supply_partial_subject_context() {
    let source = "comptime fn pair(seed:B)-><Tuple<A,B> -| left:A,right:B> where A,B {'<(left,right)>}
        trait Builder {comptime fn build(code:<Tuple<bool,T> -| left:bool,right:T>)-><|-bool> where T;}
        struct Flag {} impl Builder for Flag {
            comptime fn build(input:<Tuple<bool,T> -| left:bool,right:T>)-><|-bool> where T {'(true)}
        }
        fn run()->bool {~<Flag.as(Builder).build(pair('a'))>}";
    assert_eq!(
        support::run_iir_with_tuple(source, "run", vec![]),
        Value::Bool(true)
    );
}

#[test]
fn trait_expression_methods_supply_subject_context_to_pattern_producers() {
    let source = "comptime fn binding()-><T -| value:T> where T {'<value>}
        trait Builder {comptime fn build(code:<bool -| value:bool>)-><|-bool>;}
        struct Flag {} impl Builder for Flag {
            comptime fn build(input:<bool -| value:bool>)-><|-bool> {'(true match {~<input> => value,_ => false})}
        }
        fn run()->bool {~<Flag.as(Builder).build(binding())>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn inherited_pattern_outputs_follow_forward_generic_and_diamond_contracts() {
    let source = "fn run()->bool {const p=Flag.as(Child).pattern();let ~<p> = true;value}
        trait Parent where T {comptime fn pattern()-><T -| value:T> {'<value>}}
        trait Left :- Parent<bool> {} trait Right :- Parent<bool> {}
        trait Child :- Left + Right {}
        struct Flag {} impl Parent<bool> for Flag {} impl Left for Flag {} impl Right for Flag {} impl Child for Flag {}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let shadowed = source.replace("const p=", "let Parent=false;const p=");
    assert_eq!(run(&shadowed, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("impl Child for Flag {}", "");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(
        failure.contains("interface") || failure.contains("trait"),
        "{failure}"
    );
}

#[test]
fn inherited_pattern_outputs_do_not_merge_distinct_member_origins() {
    let source = "trait Left {comptime fn pattern()-><bool -| value:bool> {'<value>}}
        trait Right {comptime fn pattern()-><bool -| value:bool> {'<value>}}
        trait Child :- Left + Right {}
        struct Flag {} impl Left for Flag {} impl Right for Flag {} impl Child for Flag {}
        fn run()->bool {let ~[value=value]<Flag.as(Child).pattern()> = true;value}";
    let failure = support::compile_with_protocols(source, &Default::default()).unwrap_err();
    assert!(failure.contains("ambiguous inherited member"), "{failure}");
}

#[test]
fn automatic_pattern_method_outputs_do_not_supply_implementation_evidence() {
    let source = "trait Rule {comptime fn pattern()-><bool -| value:bool>;}
        struct Flag {}
        fn run()->bool {let ~<Flag.as(Rule).pattern()> = true;value}";
    let failure = support::compile_with_protocols(source, &Default::default()).unwrap_err();
    assert!(
        failure.contains("requested code method interface is not established"),
        "{failure}"
    );
}

#[test]
fn trait_pattern_method_outputs_follow_public_declarations_without_annotations() {
    let source = "fn run()->bool {
            const p=Flag.as(Rule).pattern();let ~<p> = true;value
        }
        trait Rule {comptime fn pattern()-><bool -| value:bool>;}
        struct Flag {} impl Rule for Flag {comptime fn pattern()-><bool -| value:bool> {'<value>}}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let direct = source.replace(
        "const p=Flag.as(Rule).pattern();let ~<p>",
        "let ~<Flag.as(Rule).pattern()>",
    );
    assert_eq!(run(&direct, "run", vec![]), Value::Bool(true));
    let renamed = source.replace(
        "let ~<p> = true;value",
        "let ~[value=selected]<p> = true;selected",
    );
    assert_eq!(run(&renamed, "run", vec![]), Value::Bool(true));
}

#[test]
fn generic_trait_pattern_method_outputs_survive_receiver_selection() {
    let source = "trait Rule where T {comptime fn pattern(self)-><T -| value:T>;}
        struct Flag {} impl Rule<bool> for Flag {comptime fn pattern(self)-><bool -| value:bool> {'<value>}}
        fn run()->bool {const p=Flag {}.as(Rule<bool>).pattern();let ~<p> = true;value}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn static_container_pattern_method_outputs_need_no_repeated_interface() {
    let source = "struct Flag {comptime fn pattern()-><bool -| value:bool> {'<value>}}
        fn run()->bool {const p=Flag.pattern();let ~<p> = true;value}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn pattern_lambda_methods_use_public_routing_and_selected_callbacks() {
    let source = "trait Rule {comptime fn pattern(value:bool,lambda action:comptime fn(bool)->bool)-><bool -| value:bool>;}
        struct Flag {} impl Rule for Flag {
            comptime fn pattern(input:bool,callback:comptime fn(bool)->bool)-><bool -| value:bool> {
                let expected=callback(input);'<value if value == expected>
            }
        }
        fn run()->bool {const p:<bool -| value:bool> = Flag.as(Rule).pattern(false) do {not _0};
            true match {~<p> => value,_ => false}}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn pattern_expression_inputs_pass_through_inherent_and_trait_methods() {
    let source = "trait Rule {comptime fn pattern(guard_code:<x:bool|-bool>)-><bool -| value:bool>;}
    struct Flag {} impl Rule for Flag {
        comptime fn pattern(input:<item:bool|-bool>)-><bool -| value:bool> {'<value if ~[item=value]<input>>}
    }
    impl Flag {
        comptime fn pattern(guard_code:<x:bool|-bool>)-><bool -| value:bool> {Flag.as(Rule).pattern(guard_code)}
    }
    fn run()->bool {const guard_code:<x:bool|-bool> = '(x);const p:<bool -| value:bool> = Flag.pattern(guard_code);
        true match {~<p> => value,_ => false}}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn trait_pattern_methods_keep_live_receivers_and_single_evaluation() {
    let source = "trait Rule {comptime fn pattern(self,flag:bool)-><bool -| value:bool>;}
        struct Flag {state:bool} impl Rule for Flag {
            comptime fn pattern(self,enabled:bool)-><bool -| value:bool> {
                self.state=enabled;'<value>
            }
        }
        struct Tick {state:bool}
        impl Tick {comptime fn next(self)->bool {let before=self.state;self.state=not before;before}}
        comptime fn emit()-><|-bool> {
            var flag=Flag {state:false};let tick=Tick {state:true};
            const p:<bool -| value:bool> = flag.as(Rule).pattern(tick.next());
            let changed=flag.state;let once=not tick.state;'(changed and once and (true match {~<p> => value,_ => false}))
        }
        fn run()->bool {~<emit()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("~<p> => value,_ => false", "~<p> => value");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(failure.contains("non-exhaustive"), "{failure}");
}

#[test]
fn trait_pattern_methods_check_public_contracts_and_refinement() {
    let source = "trait Rule {comptime fn pattern(flag:bool)-><bool -| value:bool> where requires flag;}
        struct Flag {} impl Rule for Flag {
            comptime fn pattern(enabled:bool)-><bool -| value:bool> {'<value>}
        }
        fn run()->bool {const p:<bool -| value:bool> = Flag.as(Rule).pattern(true);let ~<p> = true;value}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    for contract in ["requires", "ensures"] {
        let invalid = source
            .replace("requires", contract)
            .replace(".pattern(true)", ".pattern(false)");
        let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
        assert!(failure.contains("condition"), "{failure}");
    }
    let strengthened = source.replace("where requires flag;", ";").replace(
        "bool> {'<value>}",
        "bool> where requires enabled {'<value>}",
    );
    let failure = support::compile_with_protocols(&strengthened, &Default::default()).unwrap_err();
    assert!(failure.contains("precondition"), "{failure}");
}

#[test]
fn trait_pattern_methods_specialize_value_clauses_and_abstract_forwarders() {
    let source = "trait Rule {
        comptime fn pattern()-><bool -| value:bool> where enabled:bool;
    }
    struct Flag {} impl Rule for Flag {
        comptime fn pattern()-><bool -| value:bool> where selected:bool {'<value if value == selected>}
    }
    comptime fn forward()-><bool -| value:bool> where T :- Rule, flag:bool {T.as(Rule).pattern<flag>()}
    fn run()->bool {const p:<bool -| value:bool> = forward<Flag,true>();true match {~<p> => value,_ => false}}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn trait_pattern_methods_accept_abstract_self_receiver() {
    let source = "trait Rule {comptime fn pattern(self)-><bool -| value:bool>;}
        struct Flag {flag:bool} impl Rule for Flag {
            comptime fn pattern(self)-><bool -| value:bool> {let flag=self.flag;'<value if value == flag>}
        }
        fn run()->bool {const p:<bool -| value:bool> = Flag {flag:true}.as(Rule).pattern();
            true match {~<p> => value,_ => false}}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn trait_pattern_methods_select_bodies_and_public_defaults() {
    let source = "trait Rule {comptime fn pattern(.flag:bool=true)-><bool -| value:bool>;}
        struct Flag {} impl Rule for Flag {
            comptime fn pattern(.enabled:bool=false)-><bool -| value:bool> {'<value if value == enabled>}
        }
        fn run()->bool {const p:<bool -| value:bool> = Flag.as(Rule).pattern();
            true match {~<p> => value,_ => false}}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let explicit = source
        .replace(".pattern()", ".pattern(.flag=false)")
        .replace("true match", "false match")
        .replace("=> value", "=> not value");
    assert_eq!(run(&explicit, "run", vec![]), Value::Bool(true));
}

#[test]
fn trait_pattern_methods_support_default_bodies_and_forwarding() {
    let source = "trait Rule {
        comptime fn pattern()-><bool -| value:bool>;
        comptime fn forwarded()-><bool -| value:bool> {Self.as(Rule).pattern()}
    }
    struct Flag {} impl Rule for Flag {
        comptime fn pattern()-><bool -| value:bool> {'<value>}
    }
    fn run()->bool {const p:<bool -| value:bool> = Flag.as(Rule).forwarded();let ~<p> = true;value}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn trait_pattern_methods_preserve_input_code_and_generic_subjects() {
    let source = "trait Rule where T {
        comptime fn pattern(code:<T -| value:T>)-><T -| value:T>;
    }
    struct Flag where T {} impl Rule<T> for Flag<T> where T {
        comptime fn pattern(input:<T -| value:T>)-><T -| value:T> {input}
    }
    fn run()->bool {const p:<bool -| value:bool> = Flag<bool>.as(Rule<bool>).pattern('<value>);
        let ~<p> = true;value}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn trait_pattern_methods_reject_incompatible_success_interfaces() {
    for output in [
        "<bool -| other:bool>",
        "<.char'builtin -| value:.char'builtin>",
    ] {
        let source = format!(
            "trait Rule {{comptime fn pattern()-><bool -| value:bool>;}}
            struct Flag {{}} impl Rule for Flag {{comptime fn pattern()->{output} {{'<value>}}}}
            fn run()->bool {{true}}"
        );
        let failure = support::compile_with_protocols(&source, &Default::default()).unwrap_err();
        assert!(
            failure.contains("does not match its trait signature"),
            "{failure}"
        );
    }
}

#[test]
fn pattern_method_requirements_use_the_selected_container_arguments() {
    let source = "struct Rule where T {
        comptime fn pattern()-><T -| value:T> where requires T == bool {'<value>}
    }
    fn run()->bool {const p:<bool -| value:bool> = Rule<bool>.pattern();let ~<p> = true;value}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("Rule<bool>.pattern()", "Rule<.char'builtin>.pattern()");
    assert!(support::compile_with_protocols(&invalid, &Default::default()).is_err());
}

#[test]
fn inherent_pattern_methods_support_static_and_value_receivers() {
    let source="struct Rule {flag:bool} impl Rule {
        comptime fn fixed()-><bool -| value:bool> {'<true as value>}
        comptime fn pattern(self)-><bool -| value:bool> {let flag=self.flag;'<value if value == flag>}
    }
    fn run()->bool {
        const p:<bool -| value:bool> = Rule.fixed();
        const q:<bool -| value:bool> = Rule {flag:false}.pattern();
        (true match {~<p> => value,_ => false}) and (false match {~<q> => not value,_ => false})
    }";
    let package = support::compile(source);
    assert!(
        package
            .functions
            .iter()
            .all(|function| function.name != "pattern" && function.name != "fixed")
    );
    assert!(package.implementations.iter().all(|implementation| {
        implementation
            .methods
            .iter()
            .all(|(name, _)| name != "pattern" && name != "fixed")
    }));
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let implicit = source
        .replace("const p:<bool -| value:bool>", "const p")
        .replace("~<p>", "~[value=value]<p>");
    assert_eq!(run(&implicit, "run", vec![]), Value::Bool(true));
}

#[test]
fn inherent_pattern_methods_capture_container_types_and_values() {
    let source = "struct Rule where T,enabled:bool {
        comptime fn pattern()-><T -| value:T> {if enabled {'<value>} else {'<value>}}
    }
    fn run()->bool {
        const p:<bool -| value:bool> = Rule<bool,true>.pattern();
        const q:<.char'builtin -| value:.char'builtin> = Rule<.char'builtin,false>.pattern();
        let ~<p> = true;let flag=value;let ~<q> = 'a';flag and value == 'a'
    }";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn inherent_pattern_reference_receivers_keep_mutation_and_contracts() {
    let source = "struct Rule {flag:bool} impl Rule {
        comptime fn pattern(self)-><bool -| value:bool> where ensures self.flag {
            self.flag=true;'<value>
        }
    }
    comptime fn emit()-><|-bool> {
        var rule=Rule {flag:false};const p:<bool -| value:bool> = rule.pattern();
        let changed=rule.flag;'(changed and (true match {~<p> => value}))
    }
    fn run()->bool {~<emit()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn inherent_pattern_methods_preserve_access_and_stage_boundaries() {
    for source in [
        "mod hidden {pub struct Rule {private comptime fn pattern()-><bool -| value:bool> {'<value>}}}
         fn run()->bool {const p:<bool -| value:bool> = hidden.Rule.pattern();let ~<p> = true;value}",
        "struct Rule {flag:bool} impl Rule {comptime fn pattern(self)-><bool -| value:bool> {'<value>}}
         fn run(rule:Rule)->bool {const p:<bool -| value:bool> = rule.pattern();let ~<p> = true;value}",
    ] {
        let failure=support::compile_with_protocols(source,&Default::default()).unwrap_err();
        assert!(!failure.contains("parsing failed"),"{failure}");
    }
}

#[test]
fn trait_code_methods_accept_pattern_code_inputs() {
    let source = "trait Builder {
        comptime fn build(p:<bool -| value:bool>)-><input:bool|-bool>;
    }
    struct Rule {}
    impl Builder for Rule {
        comptime fn build(p:<bool -| value:bool>)-><input:bool|-bool> {
            '(input match {~<p> => true,_ => false})
        }
    }
    fn run()->bool {
        const code=Rule.as(Builder).build('<true as value>);
        let t=true;let f=false;
        ~[input=t]<code> and not ~[input=f]<code>
    }";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace(
        "impl Builder for Rule {
        comptime fn build(p:<bool -| value:bool>)",
        "impl Builder for Rule {
        comptime fn build(p:<bool -| other:bool>)",
    );
    assert!(support::compile_with_protocols(&invalid, &Default::default()).is_err());
}

#[test]
fn code_method_declarations_coexist_with_ordinary_trait_dispatch() {
    let source = "trait Builder {
            comptime fn build(code:<x:bool|-bool>)-><x:bool|-bool>;
            fn read(self)->bool;
        }
        struct Flag {}
        impl Builder for Flag {
            comptime fn build(code:<renamed:bool|-bool>)-><renamed:bool|-bool> {code}
            fn read(self)->bool {true}
        }
        comptime fn constant()->bool {true}
        fn run()->bool {const flag=constant();flag and Flag{}.as(Builder).read()}";
    let package = support::compile(source);
    let contract = package.traits.iter().find(|t| t.name == "Builder").unwrap();
    assert_eq!(contract.methods.len(), 1);
    assert_eq!(contract.methods[0].name, "read");
    assert!(package.implementations.iter().all(|implementation| {
        implementation
            .methods
            .iter()
            .all(|(name, _)| name != "build")
    }));
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn code_method_default_bodies_and_generic_interfaces_are_checked() {
    let source = "trait Builder where T {
            comptime fn build(code:<x:T|-T>)-><x:T|-T> {code}
            fn read(self)->bool;
        }
        struct Flag {}
        impl Builder<bool> for Flag {fn read(self)->bool {true}}
        fn run()->bool {Flag{}.as(Builder<bool>).read()}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let value_input = "trait Builder where T {comptime fn build(value:T)-><|-T>;} struct Flag {} impl Builder<bool> for Flag {comptime fn build(value:bool)-><|-bool> {'(value)}} fn run()->bool {true}";
    assert_eq!(run(value_input, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("{code}", "{'(false)}");
    assert!(support::compile_with_protocols(&invalid, &Default::default()).is_err());
}

#[test]
fn code_method_contracts_reject_category_context_and_missing_members() {
    let prefix =
        "trait Builder {comptime fn build(code:<x:bool|-bool>)-><x:bool|-bool>;} struct Flag {}";
    for member in [
        "",
        "comptime fn build(code:bool)-><x:bool|-bool> {'(x)}",
        "comptime fn build(code:<x:bool|-bool>)-><|-bool> {'(true)}",
        "comptime fn build(code:<x:.char'builtin|-.char'builtin>)-><x:.char'builtin|-.char'builtin> {code}",
        "fn build(code:bool)->bool {code}",
    ] {
        let source = format!("{prefix} impl Builder for Flag {{{member}}} fn run()->bool {{true}}");
        let failure = support::compile_with_protocols(&source, &Default::default()).unwrap_err();
        assert!(
            failure.contains(if member.is_empty() {
                "missing required trait method"
            } else {
                "does not match its trait signature"
            }),
            "{source}: {failure}"
        );
    }
}

#[test]
fn code_method_declarations_preserve_comptime_sibling_dispatch() {
    let source = "trait Builder {
            comptime fn build(code:<|-T>)-><|-T> where T;
            comptime fn ready(self)->bool;
        }
        struct Flag {}
        impl Builder for Flag {
            comptime fn build(code:<|-U>)-><|-U> where U {code}
            comptime fn ready(self)->bool {true}
        }
        fn run()->bool {const ready=Flag{}.as(Builder).ready();ready}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn code_method_declarations_check_defaults_contracts_and_self_domains() {
    for declaration in [
        "comptime fn build(value:Self)-><|-bool> {'(true)}",
        "comptime fn build(.code:<x:bool|-bool> = '(x))-><x:bool|-bool> {code}",
        "comptime fn build(flag:bool)-><|-bool> where requires flag;",
    ] {
        let source = format!("trait Builder {{{declaration}}} fn run()->bool {{true}}");
        assert_eq!(run(&source, "run", vec![]), Value::Bool(true));
    }
    for source in [
        "fn runtime()->bool {true} trait Builder {comptime fn build(.flag:bool=runtime())-><|-bool>;} fn run()->bool {true}",
        "trait Builder {comptime fn build(code:<x:.Type'builtin|-bool>)-><|-bool>;} fn run()->bool {true}",
        "trait Builder {fn build(code:<|-bool>)-><|-bool>;} fn run()->bool {true}",
        "comptime fn build(code:<|-bool>)-><|-bool>; fn run()->bool {true}",
        "trait Builder {comptime fn build(code:<x:bool|-bool>)-><|-bool> where requires x;} fn run()->bool {true}",
    ] {
        assert!(
            support::compile_with_protocols(source, &Default::default()).is_err(),
            "{source}"
        );
    }
}

#[test]
fn trait_code_method_dispatch_requires_an_implementation() {
    for source in [
        "trait Builder {comptime fn build()-><|-bool> {'(true)}} struct Flag {} fn run()->bool {~<Flag.as(Builder).build()>}",
    ] {
        assert!(
            support::compile_with_protocols(source, &Default::default()).is_err(),
            "{source}"
        );
    }
}

#[test]
fn static_code_methods_emit_closed_and_contextual_code() {
    let source = "struct Builder {
            pub comptime fn closed()-><|-bool> {'(true)}
            pub comptime fn forward(code:<input:bool|-bool>)-><result:bool|-bool> {code}
        }
        fn run(value:bool)->bool {
            const original:<x:bool|-bool> = '(x);
            const code=Builder.forward(original);
            ~<Builder.closed()> and ~[result=value]<code>
        }";
    assert_eq!(
        run(source, "run", vec![Value::Bool(true)]),
        Value::Bool(true)
    );
    assert_eq!(
        run(source, "run", vec![Value::Bool(false)]),
        Value::Bool(false)
    );
}

#[test]
fn static_code_methods_infer_and_accept_method_type_arguments() {
    let source = "struct Builder {} impl Builder {
            comptime fn identity(code:<|-T>)-><|-T> where T {code}
        }
        fn run()->.u8'builtin {~<Builder.identity<.u8'builtin>('(200))>}
        fn inferred()->.u8'builtin {const code:<|-.u8'builtin> = Builder.identity('(201));~<code>}
        fn unannotated()->bool {const code=Builder.identity('(true));~<code>}";
    assert_eq!(run(source, "run", vec![]), Value::UnsignedInteger(200));
    assert_eq!(run(source, "inferred", vec![]), Value::UnsignedInteger(201));
    assert_eq!(run(source, "unannotated", vec![]), Value::Bool(true));
}

#[test]
fn static_code_methods_reuse_default_and_argument_evaluation_order() {
    let source="typealias Count=.u8'builtin;
        struct Counter {value:Count}
        impl Counter {
            comptime fn mark(self)->bool
            where requires self.value == 0
            {self.value+=1;true}
        }
        struct Builder {
            pub comptime fn build(first:bool,.second:bool=true)-><|-bool> where requires first {'(first and second)}
        }
        comptime fn outer()-><|-bool> {
            let count=Counter {value:0};
            let code=Builder.build(count.mark());
            if count.value == 1 {code} else {'(false)}
        }
        fn run()->bool {~<outer()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("Builder.build(count.mark())", "Builder.build(false)");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(failure.contains("precondition"), "{failure}");
}

#[test]
fn static_code_methods_reuse_spread_and_property_routing() {
    let source = "struct Builder {
            pub comptime fn flags(...items:Tuple<bool,bool>)-><|-bool> {let (a,b)=items;'(a and b)}
            pub comptime fn pack(...properties:T)-><|-T> where T {'(properties)}
        }
        fn run()->bool {
            const flags=Builder.flags(...(true,true));
            const packed=Builder.pack {flag:true};
            let record=~<packed>;
            ~<flags> and record.flag
        }";
    assert_eq!(
        support::run_iir_with_tuple(source, "run", vec![]),
        Value::Bool(true)
    );
}

#[test]
fn static_code_methods_enforce_method_type_requirements() {
    let source = "trait Allowed {} impl Allowed for bool {}
        struct Builder {} impl Builder {
            comptime fn build(code:<|-T>)-><|-T> where T :- Allowed {code}
        }
        fn run()->bool {const code=Builder.build<bool>('(true));~<code>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("build<bool>('(true))", "build<.char'builtin>('( 'x'))");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(
        failure.contains("trait") || failure.contains("requirement"),
        "{failure}"
    );
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn static_code_methods_reject_runtime_data_and_callable_escape() {
    for body in [
        "const code=Builder.build(value);~<code>",
        "let method=Builder.build;true",
    ] {
        let source = format!(
            "struct Builder {{pub comptime fn build(value:bool)-><|-bool> {{'(value)}}}}
            fn run(value:bool)->bool {{{body}}}"
        );
        assert!(
            support::compile_with_protocols(&source, &Default::default()).is_err(),
            "{source}"
        );
    }
}

#[test]
fn static_code_method_classification_preserves_ordinary_same_named_members() {
    let source = "struct Code {} impl Code {comptime fn build()-><|-bool> {'(true)}}
        struct Data {} impl Data {comptime fn build()->bool {false}}
        fn run()->bool {const code=Code.build();const flag=Data.build();~<code> and not flag}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn static_code_methods_preserve_nested_member_visibility() {
    let source = "mod hidden {pub struct Builder {private comptime fn build()-><|-bool> {'(true)}}}
        fn run()->bool {~<hidden.Builder.build()>}";
    assert!(support::compile_with_protocols(source, &Default::default()).is_err());
    assert_eq!(
        run(
            &source.replace("private comptime fn", "pub comptime fn"),
            "run",
            vec![]
        ),
        Value::Bool(true)
    );
}

#[test]
fn contextual_classification_preserves_generic_container_source_through_an_alias() {
    let source = "struct Generator where T {
            pub comptime fn attrs() -> <|-bool> { '(true) }
        }
        typealias BoolGenerator = Generator<bool>;
        fn run() -> bool {
            const direct = Generator<bool>.attrs();
            const aliased = BoolGenerator.attrs();
            ~<direct> and ~<aliased>
        }";
    assert_eq!(sysroot::run(source), Value::Bool(true));
}

#[test]
fn generic_container_code_methods_substitute_code_contexts() {
    let source = "struct Builder where T {
        pub comptime fn forward(code:<input:T|-T>)-><result:T|-T> {code}
    }
    fn run(value:bool)->bool {
        const original:<x:bool|-bool> = '(x);
        const code = Builder<bool>.forward(original);
        ~[result=value]<code>
    }";
    assert_eq!(
        run(source, "run", vec![Value::Bool(true)]),
        Value::Bool(true)
    );
    assert_eq!(
        run(source, "run", vec![Value::Bool(false)]),
        Value::Bool(false)
    );
}

#[test]
fn generic_impl_code_methods_substitute_body_and_data_defaults() {
    let source = "struct Builder where T {}
    impl Builder<T> where T {
        comptime fn build(value:T,.code:<|-T> = '(value))-><|-T> {let copied:T=value;code}
    }
    fn run()->bool {~<Builder<bool>.build(true)>}
    fn byte()->.u8'builtin {~<Builder<.u8'builtin>.build(201)>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    assert_eq!(run(source, "byte", vec![]), Value::UnsignedInteger(201));
}

#[test]
fn generic_code_methods_keep_parent_and_method_types_distinct() {
    let source = "struct Builder where T {} impl Builder<T> where T {
        comptime fn build(left:<|-T>,right:<|-U>)-><|-U> where U {right}
    }
    fn run()->bool {~<Builder<.u8'builtin>.build<bool>('(200),'(true))>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generic_code_methods_restore_recursive_instantiation_environments() {
    let source = "struct Builder where T {} impl Builder<T> where T {
        comptime fn build(value:T,again:bool)-><|-T> {
            if again {let ignored:<|-bool> = Builder<bool>.build(false,false);}
            let restored:T=value;
            '(restored)
        }
    }
    fn run()->.u8'builtin {~<Builder<.u8'builtin>.build(201,true)>}";
    assert_eq!(run(source, "run", vec![]), Value::UnsignedInteger(201));
}

#[test]
fn generic_code_methods_check_captured_type_requirements() {
    let source = "struct Builder where T {} impl Builder<T> where T {
        comptime fn build(code:<|-U>)-><|-U> where U, requires U == T {code}
    }
    fn run()->bool {~<Builder<bool>.build<bool>('(true))>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("Builder<bool>", "Builder<.u8'builtin>");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(
        failure.contains("requirement") || failure.contains("precondition"),
        "{failure}"
    );
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generic_code_methods_default_type_parameters_from_parent() {
    let source = "struct Builder where T {} impl Builder<T> where T {
        comptime fn build(code:<|-U>)-><|-U> where .U:.Type'builtin=T {code}
    }
    fn run()->bool {const code=Builder<bool>.build('(true));~<code>}
    fn byte()->.u8'builtin {const code=Builder<.u8'builtin>.build('(203));~<code>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    assert_eq!(run(source, "byte", vec![]), Value::UnsignedInteger(203));
}

#[test]
fn generic_code_methods_preserve_self_and_nominal_results() {
    let source = "struct Builder where T {value:T}
        impl Builder<T> where T {
            comptime fn build(value:Self)-><|-Self> {'(value)}
        }
        fn run()->bool {
            const code=Builder<bool>.build(Builder<bool>{value:true});
            let value=~<code>;value.value
        }";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generic_code_methods_do_not_erase_parent_formation_requirements() {
    let source = "trait Allowed {} impl Allowed for bool {}
        struct Builder where T :- Allowed {
            pub comptime fn build(code:<|-T>)-><|-T> {code}
        }
        fn run()->bool {~<Builder<bool>.build('(true))>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace(
        "Builder<bool>.build('(true))",
        "Builder<.u8'builtin>.build('(200))",
    );
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(
        failure.contains("trait") || failure.contains("requirement"),
        "{failure}"
    );
}

#[test]
fn trait_code_methods_invoke_default_bodies() {
    let source = "trait Builder {comptime fn build()-><|-bool> {'(true)}}
        struct Flag {} impl Builder for Flag {}
        fn run()->bool {const code=Flag.as(Builder).build();~<code>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn trait_code_methods_remap_implementation_contexts() {
    let source = "trait Builder {comptime fn build(code:<x:bool|-bool>)-><y:bool|-bool>;}
        struct Flag {} impl Builder for Flag {
            comptime fn build(input:<a:bool|-bool>)-><b:bool|-bool> {input}
        }
        fn run(value:bool)->bool {
            const original:<source:bool|-bool> = '(source);
            const code=Flag.as(Builder).build(original);
            ~[y=value]<code>
        }";
    assert_eq!(
        run(source, "run", vec![Value::Bool(true)]),
        Value::Bool(true)
    );
    assert_eq!(
        run(source, "run", vec![Value::Bool(false)]),
        Value::Bool(false)
    );
}

#[test]
fn trait_code_methods_use_public_parameter_names_and_defaults() {
    let source = "trait Builder {comptime fn build(.flag:bool=true)-><|-bool>;}
        struct Flag {} impl Builder for Flag {
            comptime fn build(.renamed:bool=false)-><|-bool> {'(renamed)}
        }
        fn run()->bool {~<Flag.as(Builder).build()>}
        fn named()->bool {~<Flag.as(Builder).build(.flag=false)>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    assert_eq!(run(source, "named", vec![]), Value::Bool(false));
}

#[test]
fn trait_code_methods_check_public_preconditions() {
    let source = "trait Builder {comptime fn build(flag:bool)-><|-bool> where requires flag;}
        struct Flag {} impl Builder for Flag {comptime fn build(input:bool)-><|-bool> {'(true)}}
        fn run()->bool {~<Flag.as(Builder).build(true)>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("build(true)", "build(false)");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(failure.contains("precondition"), "{failure}");
}

#[test]
fn trait_code_methods_specialize_trait_and_method_types() {
    let source="trait Builder where T {comptime fn build(value:T,code:<|-U>)-><|-U> where U;}
        struct Flag {} impl Builder<bool> for Flag {
            comptime fn build(input:bool,result:<|-V>)-><|-V> where V {result}
        }
        fn run()->.u8'builtin {const code=Flag.as(Builder<bool>).build<.u8'builtin>(true,'(201));~<code>}";
    assert_eq!(run(source, "run", vec![]), Value::UnsignedInteger(201));
}

#[test]
fn trait_code_method_defaults_forward_through_abstract_self() {
    let source = "trait Builder {
        comptime fn build(code:<|-T>)-><|-T> where T;
        comptime fn wrap(code:<|-T>)-><|-T> where T {Self.as(Builder).build<T>(code)}
    }
    struct Flag {} impl Builder for Flag {comptime fn build(code:<|-U>)-><|-U> where U {code}}
    fn run()->bool {const code=Flag.as(Builder).wrap('(true));~<code>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn trait_code_methods_preserve_single_input_evaluation() {
    let source = "typealias Count=.Integer'builtin;
        struct Counter {value:Count}
        impl Counter {comptime fn next(self)->bool {self.value+=1;true}}
        trait Builder {comptime fn build(flag:bool)-><|-bool>;}
        struct Flag {} impl Builder for Flag {comptime fn build(input:bool)-><|-bool> {'(input)}}
        comptime fn outer()-><|-bool> {
            let count=Counter {value:0};
            let code=Flag.as(Builder).build(count.next());
            if count.value == 1 {code} else {'(false)}
        }
        fn run()->bool {~<outer()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn trait_code_methods_preserve_inherited_view_requirements() {
    let source = "trait Parent {comptime fn build()-><|-bool> {'(true)}}
        trait Child :- Parent {}
        struct Flag {} impl Parent for Flag {} impl Child for Flag {}
        fn run()->bool {const code=Flag.as(Child).build();~<code>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("impl Child for Flag {}", "");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(
        failure.contains("interface") || failure.contains("trait"),
        "{failure}"
    );
}

#[test]
fn trait_code_methods_keep_implicit_context_connections() {
    let source = "trait Builder {comptime fn build(code:<x:bool|-bool>)-><x:bool|-bool>;}
        struct Flag {} impl Builder for Flag {
            comptime fn build(input:<a:bool|-bool>)-><a:bool|-bool> {input}
        }
        fn run(value:bool)->bool {
            const code=Flag.as(Builder).build('[source=value](value));
            ~<code>
        }";
    assert_eq!(
        run(source, "run", vec![Value::Bool(true)]),
        Value::Bool(true)
    );
    assert_eq!(
        run(source, "run", vec![Value::Bool(false)]),
        Value::Bool(false)
    );
}

#[test]
fn trait_code_methods_route_spread_and_property_inputs() {
    let source = "trait Builder {
        comptime fn flags(...items:Tuple<bool,bool>)-><|-bool>;
        comptime fn pack(...properties:T)-><|-T> where T;
    }
    struct Flag {} impl Builder for Flag {
        comptime fn flags(...values:Tuple<bool,bool>)-><|-bool> {let (a,b)=values;'(a and b)}
        comptime fn pack(...fields:U)-><|-U> where U {'(fields)}
    }
    fn run()->bool {
        const flags=Flag.as(Builder).flags(...(true,true));
        const packed=Flag.as(Builder).pack {flag:true};
        let record=~<packed>;~<flags> and record.flag
    }";
    assert_eq!(
        support::run_iir_with_tuple(source, "run", vec![]),
        Value::Bool(true)
    );
}

#[test]
fn trait_code_methods_specialize_generic_implementation_captures() {
    let source = "trait Builder where T {comptime fn build(value:T)-><|-T>;}
        struct Flag where U {} impl Builder<U> for Flag<U> where U {
            comptime fn build(input:U)-><|-U> {let copied:U=input;'(copied)}
        }
        fn run()->bool {const code=Flag<bool>.as(Builder<bool>).build(true);~<code>}
        fn byte()->.u8'builtin {~<Flag<.u8'builtin>.as(Builder<.u8'builtin>).build(202)>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    assert_eq!(run(source, "byte", vec![]), Value::UnsignedInteger(202));
}

#[test]
fn trait_code_methods_check_public_postconditions() {
    let source = "trait Builder {comptime fn build(flag:bool)-><|-bool> where ensures flag;}
        struct Flag {} impl Builder for Flag {comptime fn build(input:bool)-><|-bool> {'(true)}}
        fn run()->bool {~<Flag.as(Builder).build(true)>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("build(true)", "build(false)");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(failure.contains("postcondition"), "{failure}");
}

#[test]
fn trait_code_methods_defer_selection_in_generic_generator_definitions() {
    let source = "trait Builder {comptime fn build()-><|-bool>;}
        struct Flag {} impl Builder for Flag {comptime fn build()-><|-bool> {'(true)}}
        comptime fn generate()-><|-bool> where T :- Builder {T.as(Builder).build()}
        fn run()->bool {~<generate<Flag>()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn code_method_value_receivers_generate_from_nominal_data() {
    let source = "struct Builder {flag:bool} impl Builder {
        comptime fn build(self)-><|-bool> {let flag=self.flag;'(flag)}
    }
    fn run()->bool {const code=Builder{flag:true}.build();~<code>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    assert_eq!(
        run(&source.replace("flag:true", "flag:false"), "run", vec![]),
        Value::Bool(false)
    );
}

#[test]
fn trait_code_method_value_receivers_use_selected_body() {
    let source = "trait Build {comptime fn build(self)-><|-bool>;}
        struct Builder {flag:bool} impl Build for Builder {
            comptime fn build(self)-><|-bool> {let flag=self.flag;'(flag)}
        }
        fn run()->bool {const code=Builder{flag:true}.as(Build).build();~<code>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generic_code_method_value_receivers_preserve_parent_types() {
    let source = "struct Builder where T {value:T} impl Builder<T> where T {
        comptime fn build(self)-><|-T> {let value:T=self.value;'(value)}
    }
    fn run()->.u8'builtin {const code=Builder<.u8'builtin>{value:200}.build();~<code>}";
    assert_eq!(run(source, "run", vec![]), Value::UnsignedInteger(200));
}

#[test]
fn code_method_value_receivers_evaluate_once_before_arguments() {
    let source="typealias Count=.Integer'builtin;
        struct Builder {flag:bool}
        struct Counter {value:Count}
        impl Counter {
            comptime fn make(self)->Builder {self.value=self.value * 10 + 1;Builder {flag:true}}
            comptime fn next(self)->bool {let ordered=self.value == 1;self.value=self.value * 10 + 2;ordered}
        }
        impl Builder {comptime fn build(self,flag:bool)-><|-bool> {let result=self.flag and flag;'(result)}}
        comptime fn outer()-><|-bool> {
            let count=Counter {value:0};
            let code=count.make().build(count.next());
            if count.value == 12 {code} else {'(false)}
        }
        fn run()->bool {~<outer()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn trait_code_method_value_receivers_forward_from_defaults() {
    let source = "trait Build {
        comptime fn build(self)-><|-bool>;
        comptime fn wrap(self)-><|-bool> {self.as(Build).build()}
    }
    struct Builder {flag:bool} impl Build for Builder {
        comptime fn build(self)-><|-bool> {let flag=self.flag;'(flag)}
    }
    fn run()->bool {const code=Builder{flag:true}.as(Build).wrap();~<code>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn code_method_value_receivers_keep_code_contexts() {
    let source = "struct Builder {flag:bool} impl Builder {
        comptime fn build(self,code:<x:bool|-bool>)-><x:bool|-bool> {
            if self.flag {code} else {'(not x)}
        }
    }
    fn run(value:bool)->bool {
        const code=Builder{flag:true}.build('[input=value](value));~<code>
    }";
    assert_eq!(
        run(source, "run", vec![Value::Bool(true)]),
        Value::Bool(true)
    );
    assert_eq!(
        run(source, "run", vec![Value::Bool(false)]),
        Value::Bool(false)
    );
}

#[test]
fn code_method_value_receivers_route_property_and_spread_inputs() {
    let source="struct Builder {flag:bool} impl Builder {
        comptime fn pack(self,...properties:T)-><|-T> where T {'(properties)}
        comptime fn flags(self,...items:Tuple<bool,bool>)-><|-bool> {let(a,b)=items;let flag=self.flag;'(flag and a and b)}
    }
    fn run()->bool {
        const code=Builder{flag:true}.pack {flag:true};let record=~<code>;
        const flags=Builder{flag:true}.flags(...(true,true));record.flag and ~<flags>
    }";
    assert_eq!(
        support::run_iir_with_tuple(source, "run", vec![]),
        Value::Bool(true)
    );
}

#[test]
fn code_method_value_receivers_reject_runtime_inputs_and_missing_receivers() {
    let prefix = "struct Builder {flag:bool} impl Builder {
        comptime fn build(self)-><|-bool> {let flag=self.flag;'(flag)}
        comptime fn static_build()-><|-bool> {'(true)}
    }";
    for body in [
        "const code=value.build();~<code>",
        "~<Builder.build()>",
        "~<Builder{flag:true}.static_build()>",
    ] {
        let source = format!("{prefix} fn run(value:Builder)->bool {{{body}}}");
        assert!(
            support::compile_with_protocols(&source, &Default::default()).is_err(),
            "{source}"
        );
    }
}

#[test]
fn code_method_value_receivers_enforce_receiver_contracts() {
    let source = "struct Builder {flag:bool} impl Builder {
        comptime fn build(self)-><|-bool> where requires self.flag {'(true)}
    }
    fn run()->bool {~<Builder{flag:true}.build()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("flag:true", "flag:false");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(failure.contains("precondition"), "{failure}");
}

#[test]
fn code_method_value_receivers_support_primitive_literals() {
    let source = "trait Invert {comptime fn inverted(self)-><|-bool>;}
    impl Invert for bool {
        comptime fn inverted(self)-><|-bool> {let flag=not self;'(flag)}
    }
    fn run()->bool {const code=(true).as(Invert).inverted();~<code>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(false));
}

#[test]
fn code_method_value_clauses_specialize_inherent_bodies() {
    let source = "struct Builder {} impl Builder {
        comptime fn build()-><|-bool> where flag:bool {'(flag)}
    }
    fn run()->bool {const code=Builder.build<true>();~<code>}
    fn disabled()->bool {~<Builder.build<false>()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    assert_eq!(run(source, "disabled", vec![]), Value::Bool(false));
}

#[test]
fn code_method_value_clauses_preserve_trait_binder_sorts() {
    let source = "trait Build {comptime fn build()-><|-bool> where flag:bool;}
        struct Builder {} impl Build for Builder {
            comptime fn build()-><|-bool> where enabled:bool {'(enabled)}
        }
        fn run()->bool {const code=Builder.as(Build).build<true>();~<code>}
        fn disabled()->bool {~<Builder.as(Build).build<false>()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    assert_eq!(run(source, "disabled", vec![]), Value::Bool(false));
}

#[test]
fn code_method_value_clauses_use_public_defaults_and_names() {
    let source = "trait Build {comptime fn build()-><|-bool> where .flag:bool=true;}
        struct Builder {} impl Build for Builder {
            comptime fn build()-><|-bool> where .enabled:bool=false {'(enabled)}
        }
        fn run()->bool {~<Builder.as(Build).build()>}
        fn disabled()->bool {~<Builder.as(Build).build<.flag=false>()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    assert_eq!(run(source, "disabled", vec![]), Value::Bool(false));
}

#[test]
fn code_method_value_clauses_support_dependent_domains() {
    let source = "trait Build {comptime fn build()-><|-T> where T,value:T;}
        struct Builder {} impl Build for Builder {
            comptime fn build()-><|-U> where U,item:U {'(item)}
        }
        fn run()->.u8'builtin {~<Builder.as(Build).build<.u8'builtin,201>()>}";
    assert_eq!(run(source, "run", vec![]), Value::UnsignedInteger(201));
}

#[test]
fn code_method_value_clauses_reject_unused_domain_mismatches() {
    let prefix = "trait Build {comptime fn build()-><|-bool> where flag:bool;} struct Builder {}";
    for domain in [".u8'builtin", ".Type'builtin"] {
        let source = format!(
            "{prefix} impl Build for Builder {{comptime fn build()-><|-bool> where flag:{domain} {{'(true)}}}} fn run()->bool {{true}}"
        );
        let failure = support::compile_with_protocols(&source, &Default::default()).unwrap_err();
        assert!(failure.contains("trait signature"), "{failure}");
    }
}

#[test]
fn code_method_value_clauses_keep_program_contracts_out_of_type_proofs() {
    let source = "trait Build {comptime fn build()-><|-bool> where enabled:bool, requires enabled;}
        struct Builder {} impl Build for Builder {
            comptime fn build()-><|-bool> where flag:bool {'(flag)}
        }
        fn run()->bool {~<Builder.as(Build).build<true>()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("build<true>", "build<false>");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(failure.contains("precondition"), "{failure}");
}

#[test]
fn code_method_value_clauses_work_with_receivers_and_default_bodies() {
    let source = "trait Build {
        comptime fn build(self)-><|-bool> where enabled:bool {'(enabled)}
        comptime fn wrap(self)-><|-bool> where flag:bool {self.as(Build).build<flag>()}
    }
    struct Builder {} impl Build for Builder {}
    fn run()->bool {const code=Builder{}.as(Build).wrap<true>();~<code>}
    fn disabled()->bool {~<Builder{}.as(Build).wrap<false>()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    assert_eq!(run(source, "disabled", vec![]), Value::Bool(false));
}

#[test]
fn code_method_value_clauses_preserve_indexed_type_propositions() {
    let source="pure comptime fn Tagged<flag:bool>->.Type'builtin {bool}
        struct Builder {} impl Builder {
            comptime fn build()-><|-bool> where flag:bool, requires Tagged<flag> == Tagged<true> {'(flag)}
        }
        fn run()->bool {~<Builder.build<true>()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("build<true>", "build<false>");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(
        failure.contains("requirement") || failure.contains("precondition"),
        "{failure}"
    );
}

#[test]
fn code_method_parent_value_clauses_reach_trait_default_bodies() {
    let source = "trait Build where enabled:bool {comptime fn build()-><|-bool> {'(enabled)}}
        struct Builder {} impl Build<true> for Builder {} impl Build<false> for Builder {}
        fn run()->bool {const code=Builder.as(Build<true>).build();~<code>}
        fn disabled()->bool {~<Builder.as(Build<false>).build()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    assert_eq!(run(source, "disabled", vec![]), Value::Bool(false));
}

#[test]
fn code_method_parent_value_clauses_supply_method_defaults() {
    let source = "trait Build where enabled:bool {
        comptime fn build()-><|-bool> where .flag:bool=enabled {'(flag)}
    }
    struct Builder {} impl Build<true> for Builder {} impl Build<false> for Builder {}
    fn run()->bool {~<Builder.as(Build<true>).build()>}
    fn disabled()->bool {~<Builder.as(Build<false>).build()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    assert_eq!(run(source, "disabled", vec![]), Value::Bool(false));
}

#[test]
fn code_method_parent_value_clauses_instantiate_dependent_domains() {
    let source="trait Build where T,value:T {comptime fn build()-><|-T> {'(value)}}
        struct Builder {} impl Build<bool,true> for Builder {} impl Build<.u8'builtin,201> for Builder {}
        fn run()->bool {~<Builder.as(Build<bool,true>).build()>}
        fn byte()->.u8'builtin {~<Builder.as(Build<.u8'builtin,201>).build()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    assert_eq!(run(source, "byte", vec![]), Value::UnsignedInteger(201));
}

#[test]
fn code_method_parent_value_clauses_keep_program_preconditions() {
    let source = "trait Build where enabled:bool {
        comptime fn build()-><|-bool> where requires enabled {'(true)}
    }
    struct Builder {} impl Build<true> for Builder {} impl Build<false> for Builder {}
    fn run()->bool {~<Builder.as(Build<true>).build()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("as(Build<true>)", "as(Build<false>)");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(failure.contains("precondition"), "{failure}");
}

#[test]
fn code_method_parent_value_clauses_restore_nested_instances() {
    let source = "trait Build where enabled:bool {
        comptime fn build()-><|-bool> {
            if enabled {let nested:<|-bool> = Builder.as(Build<false>).build();}
            '(enabled)
        }
    }
    struct Builder {} impl Build<true> for Builder {} impl Build<false> for Builder {}
    fn run()->bool {~<Builder.as(Build<true>).build()>}
    fn disabled()->bool {~<Builder.as(Build<false>).build()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    assert_eq!(run(source, "disabled", vec![]), Value::Bool(false));
}

#[test]
fn code_method_parent_value_clauses_survive_trait_inheritance() {
    let source = "trait Parent where enabled:bool {comptime fn build()-><|-bool> {'(enabled)}}
        trait Child :- Parent<true> {}
        struct Builder {} impl Parent<true> for Builder {} impl Child for Builder {}
        fn run()->bool {const code=Builder.as(Child).build();~<code>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("impl Child for Builder {}", "");
    assert!(support::compile_with_protocols(&invalid, &Default::default()).is_err());
}

#[test]
fn code_method_parent_value_clauses_check_unused_defaults() {
    let source = "trait Build where enabled:bool {
        comptime fn build()-><|-bool> where .flag:bool='x' {'(flag)}
    }
    struct Builder {} impl Build<true> for Builder {}
    fn run()->bool {~<Builder.as(Build<true>).build<.flag=true>()>}";
    assert!(support::compile_with_protocols(source, &Default::default()).is_err());
}

#[test]
fn code_method_parent_value_clauses_form_indexed_code_signatures() {
    let source = "pure comptime fn Tagged<flag:bool>->.Type'builtin {bool}
        trait Build where flag:bool {
            comptime fn keep(code:<|-Tagged<flag>>)-><|-Tagged<flag>> {code}
        }
        struct Builder {} impl Build<true> for Builder {}
        fn run()->bool {true}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid=source.replace("impl Build<true> for Builder {}","impl Build<true> for Builder {comptime fn keep(code:<|-Tagged<false>>)-><|-Tagged<false>> {code}}");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(failure.contains("trait signature"), "{failure}");
}

#[test]
fn contextual_signatures_share_parent_value_scope_across_code_categories() {
    for (method, use_code) in [
        (
            "comptime fn keep(code: <|- Token<flag>>) -> <|- Token<flag>> { code }",
            "let value = ~<Token<FLAG>.as(Build<FLAG>).keep('(Token<FLAG> { value: FLAG }))>; value.value",
        ),
        (
            "comptime fn keep(code: <x: Token<flag> |- bool>) -> <x: Token<flag> |- bool> { code }",
            "const input: <x: Token<FLAG> |- bool> = '(x.value); const code = Token<FLAG>.as(Build<FLAG>).keep(input); let value = Token<FLAG> { value: FLAG }; ~[x = value]<code>",
        ),
        (
            "comptime fn bind() -> <Token<flag> -| value: Token<flag>> { '<value> }",
            "const pattern = Token<FLAG>.as(Build<FLAG>).bind(); let ~<pattern> = Token<FLAG> { value: FLAG }; value.value",
        ),
        (
            "comptime fn inspect(code: <|- Token<flag>>) -> bool { flag }",
            "const result = Token<FLAG>.as(Build<FLAG>).inspect('(Token<FLAG> { value: FLAG })); result",
        ),
    ] {
        for explicit in [false, true] {
            let (declaration, implementation) = if explicit {
                (format!("{};", method.split(" { ").next().unwrap()), method)
            } else {
                (method.to_owned(), "")
            };
            let source = format!(
                "struct Token where flag: bool {{ value: bool }}
                trait Build where flag: bool {{ {declaration} }}
                impl Build<flag> for Token<flag> where flag: bool {{ {implementation} }}
                fn yes() -> bool {{ {} }}
                fn no() -> bool {{ {} }}
                fn run() -> bool {{ yes() and not no() and yes() }}",
                use_code.replace("FLAG", "true"),
                use_code.replace("FLAG", "false"),
            );
            assert_eq!(sysroot::run(&source), Value::Bool(true), "{source}");
            let invalid = source.replace(
                "Token<true> { value: true }",
                "Token<false> { value: true }",
            );
            assert!(sysroot::compile(&invalid).is_err(), "{invalid}");
        }
    }
}

#[test]
fn code_method_program_refinement_rejects_unused_strengthening() {
    let source = "trait Build {comptime fn build(flag:bool)-><|-bool>;}
        struct Builder {} impl Build for Builder {
            comptime fn build(input:bool)-><|-bool> where requires input {'(true)}
        }
        fn run()->bool {true}";
    let failure = support::compile_with_protocols(source, &Default::default()).unwrap_err();
    assert!(
        failure.contains("strengthens trait program preconditions"),
        "{failure}"
    );
}

#[test]
fn code_method_program_refinement_remaps_data_and_preserves_code_contexts() {
    let source = "trait Build {
            comptime fn build(flag:bool,code:<x:bool|-bool>)-><x:bool|-bool> where requires flag;
        }
        struct Builder {} impl Build for Builder {
            comptime fn build(renamed:bool,value:<y:bool|-bool>)-><y:bool|-bool> where requires renamed {value}
        }
        fn run()->bool {let x=true;const code=Builder.as(Build).build(true,'[x=x](x));~<code>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn code_method_program_refinement_accepts_weaker_arithmetic_domain() {
    let source = "trait Build {
            comptime fn build(count:.u8'builtin)-><|-bool> where requires count > 10;
        }
        struct Builder {} impl Build for Builder {
            comptime fn build(n:.u8'builtin)-><|-bool> where requires n > 0 {'(true)}
        }
        fn run()->bool {~<Builder.as(Build).build(11)>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("requires n > 0", "requires n > 20");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(
        failure.contains("strengthens trait program preconditions"),
        "{failure}"
    );
}

#[test]
fn code_method_program_refinement_remaps_method_value_clauses() {
    let source = "trait Build {
            comptime fn build()-><|-bool> where flag:bool, requires flag;
        }
        struct Builder {} impl Build for Builder {
            comptime fn build()-><|-bool> where renamed:bool, requires renamed {'(true)}
        }
        fn run()->bool {~<Builder.as(Build).build<true>()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("requires renamed", "requires not renamed");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(
        failure.contains("strengthens trait program preconditions"),
        "{failure}"
    );
}

#[test]
fn code_method_program_refinement_substitutes_parent_value_clauses() {
    let source = "trait Build where enabled:bool {
            comptime fn build(flag:bool)-><|-bool> where requires enabled and flag;
        }
        struct Builder {} impl Build<true> for Builder {
            comptime fn build(renamed:bool)-><|-bool> where requires renamed {'(true)}
        }
        fn run()->bool {~<Builder.as(Build<true>).build(true)>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("enabled and flag", "enabled or flag");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(
        failure.contains("strengthens trait program preconditions"),
        "{failure}"
    );
}

#[test]
fn code_method_program_refinement_substitutes_parent_integer_clauses() {
    let source = "trait Build where limit:.u8'builtin {
            comptime fn build(count:.u8'builtin)-><|-bool> where requires count > limit;
        }
        struct Builder {} impl Build<10> for Builder {
            comptime fn build(n:.u8'builtin)-><|-bool> where requires n > 0 {'(true)}
        }
        fn run()->bool {~<Builder.as(Build<10>).build(11)>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("requires n > 0", "requires n > 20");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(
        failure.contains("strengthens trait program preconditions"),
        "{failure}"
    );
}

#[test]
fn code_method_program_refinement_checks_predicate_definedness() {
    let source = "trait Build {
            comptime fn build(count:.u8'builtin)-><|-bool> where requires count > 0;
        }
        struct Builder {} impl Build for Builder {
            comptime fn build(n:.u8'builtin)-><|-bool> where requires 1 / n <= 1 {'(true)}
        }
        fn run()->bool {~<Builder.as(Build).build(3)>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("where requires count > 0", "");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(failure.contains("definedness is not proven"), "{failure}");
}

#[test]
fn code_method_program_refinement_accepts_unbounded_integer_half_lines() {
    let source = "trait Build {
            comptime fn build(count:.Integer'builtin)-><|-bool> where requires count > 10;
        }
        struct Builder {} impl Build for Builder {
            comptime fn build(n:.Integer'builtin)-><|-bool> where requires n > 0 {'(true)}
        }
        fn run()->bool {~<Builder.as(Build).build(11)>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("requires n > 0", "requires n > 20");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(failure.contains("definedness is not proven"), "{failure}");
}

#[test]
fn reference_code_method_receivers_write_back_to_generator_owned_state() {
    let source = "struct Builder {flag:bool}
        impl Builder {
            comptime fn build(self)-><|-bool> {self.flag=true;let flag=self.flag;'(flag)}
        }
        comptime fn outer()-><|-bool> {
            var builder=Builder {flag:false};
            let code=builder.build();
            if builder.flag {code} else {'(false)}
        }
        fn run()->bool {~<outer()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn trait_reference_code_methods_share_state_and_keep_earlier_quotes() {
    let source = "trait Build {comptime fn build(self)-><|-bool>;}
        struct Builder {flag:bool}
        impl Build for Builder {
            comptime fn build(self)-><|-bool> {self.flag=not self.flag;let flag=self.flag;'(flag)}
        }
        comptime fn outer()-><|-bool> {
            var builder=Builder {flag:false};
            let first=builder.as(Build).build();
            let second=builder.as(Build).build();
            if not builder.flag {first} else {second}
        }
        fn run()->bool {~<outer()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generator_receiver_writeback_checks_entry_and_exit_contracts() {
    let source = "struct Builder {flag:bool}
        impl Builder {
            comptime fn build(self)-><|-bool>
            where requires not self.flag, ensures self.flag and not self'old.flag
            {
                self.flag=true;let flag=self.flag;'(flag)
            }
        }
        comptime fn outer()-><|-bool> {
            let builder=Builder {flag:false};
            let code=builder.build();
            if builder.flag {code} else {'(false)}
        }
        fn run()->bool {~<outer()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
    for (from, to, diagnostic) in [
        (
            "Builder {flag:false}",
            "Builder {flag:true}",
            "precondition",
        ),
        ("self.flag=true", "self.flag=false", "postcondition"),
        ("not self'old.flag", "self'old.flag", "postcondition"),
    ] {
        let invalid = source.replace(from, to);
        let error = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
        assert!(error.contains(diagnostic), "{error}");
    }
}

#[test]
fn code_methods_cannot_treat_value_receivers_as_runtime_pointers() {
    let source = "struct Builder {flag:bool}
        impl Builder {comptime fn leak(self)-><|-*Builder> {'(self)}}
        comptime fn outer()-><|-*Builder> {
            var builder=Builder {flag:false};builder.leak()
        }
        fn run()->*Builder {~<outer()>}";
    assert!(support::compile_with_protocols(source, &Default::default()).is_err());
}

#[test]
fn generator_callback_arguments_evaluate_once_in_source_order() {
    let source = "typealias Count=.Integer'builtin;
        typealias Cell=%{flag:bool} comptime fn(bool)->bool;
        comptime fn cell()->Cell {
            var flag=false;|value:bool| {let before=flag;flag=value;before}
        }
        comptime fn build(update:Cell,flag:bool)-><|-bool> {
            let before=update(flag);'(not before and flag)
        }
        comptime fn outer()-><|-bool> {
            let update=cell();var count:Count=0;
            let code=build(do {count+=1;update}, do {count+=1;count == 2});
            let changed=update(false);
            if changed and count == 2 {code} else {'(false)}
        }
        fn run()->bool {~<outer()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generic_reference_code_methods_preserve_parent_types_and_writeback() {
    let source = "struct Builder where T {value:T}
        impl Builder<T> where T {
            comptime fn replace(self,value:T)-><|-T> {self.value=value;let saved=self.value;'(saved)}
        }
        comptime fn outer()-><|-bool> {
            var builder=Builder<bool> {value:false};
            let code=builder.replace(true);
            if builder.value {code} else {'(false)}
        }
        fn run()->bool {~<outer()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn trait_default_reference_code_methods_forward_the_same_owner() {
    let source = "trait Build {
            comptime fn build(self)-><|-bool>;
            comptime fn again(self)-><|-bool> {self.as(Build).build()}
        }
        struct Builder {flag:bool}
        impl Build for Builder {
            comptime fn build(self)-><|-bool> {self.flag=true;let saved=self.flag;'(saved)}
        }
        comptime fn outer()-><|-bool> {
            var builder=Builder {flag:false};
            let code=builder.as(Build).again();
            if builder.flag {code} else {'(false)}
        }
        fn run()->bool {~<outer()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn code_dispatch_checks_public_value_contracts_after_local_updates() {
    let source = "struct State {flag:bool}
        trait Build {
            comptime fn build(self,state:State)-><|-bool>
            where requires not state.flag, ensures state.flag;
        }
        struct Builder {}
        impl Build for Builder {
            comptime fn build(self,output:State)-><|-bool> {output.flag=true;'(true)}
        }
        comptime fn outer()-><|-bool> {
            let builder=Builder {};let state=State {flag:false};
            let code=builder.as(Build).build(state);
            if not state.flag {code} else {'(false)}
        }
        fn run()->bool {~<outer()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
    for (from, to, diagnostic) in [
        ("State {flag:false}", "State {flag:true}", "precondition"),
        ("output.flag=true", "output.flag=false", "postcondition"),
    ] {
        let rejected = source.replace(from, to);
        let error = support::compile_with_protocols(&rejected, &Default::default()).unwrap_err();
        assert!(error.contains(diagnostic), "{error}");
    }
}

#[test]
fn quoted_runtime_pointer_arguments_observe_each_write_across_statements() {
    for (right, expected, final_left) in [("left", "true", "false"), ("right", "false", "true")] {
        let source = format!(
            "fn write(first:*bool,second:*bool,expected:bool)->bool {{
                first.* = true;
                let seen=second.*;
                second.* = false;
                seen == expected
            }}
            comptime fn build()-><|-bool> {{
                '(do {{
                    var left=false;var right=false;
                    let result=write(left.ref,{right}.ref,{expected});
                    result and left == {final_left} and not right
                }})
            }}
            fn run()->bool {{~<build()>}}"
        );
        assert_eq!(support::run_iir(&source, "run", vec![]), Value::Bool(true));
    }
}

#[test]
fn quoted_runtime_pointer_bindings_keep_aliases_and_refresh_indirect_owners() {
    let source = "comptime fn build()-><|-bool> {
            '(do {
                var first=false;var second=false;
                var pointer=first.ref;
                let alias=pointer;
                pointer.* = true;
                let seen=first and alias.*;
                pointer=second.ref;
                pointer.* = true;
                alias.* = false;
                let result=seen and not first and second;
                result
            })
        }
        fn run()->bool {~<build()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generator_local_pointers_reject_dead_owners_and_runtime_exports() {
    for source in [
        "comptime fn build()-><|-bool> {let pointer=do {var inner=false;inner.ref};let value=pointer.*;'(value)} fn run()->bool {~<build()>}",
        "comptime fn build()-><|-*bool> {var flag=false;let pointer=flag.ref;'(pointer)} fn run()->*bool {~<build()>}",
        "comptime fn build()-><|-bool> {var first=false;var second=false;let pointer=first.ref;pointer=second.ref;'(true)} fn run()->bool {~<build()>}",
    ] {
        assert!(
            support::compile_with_protocols(source, &Default::default()).is_err(),
            "{source}"
        );
    }
}

#[test]
fn quoted_runtime_pointer_patterns_keep_aliases_and_frozen_observations() {
    let source = "comptime fn build()-><|-bool> {
            '(do {
                var flag=false;
                let pointer and pointer.* is original=flag.ref;
                pointer.* = true;
                let result=not original and flag;
                result
            })
        }
        fn run()->bool {~<build()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn quoted_runtime_pointer_tuples_destructure_without_copying_owners() {
    let source = "comptime fn build()-><|-bool> {
            '(do {
                var left=false;var right=false;
                let pair=(left.ref,right.ref);
                let (first,second)=pair;
                first.* = true;second.* = true;
                let result=left and right;
                result
            })
        }
        fn run()->bool {~<build()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn quoted_runtime_pointer_records_preserve_targets_across_calls() {
    let source = "struct Links {first:*bool,second:*bool}
        fn write(links:Links)->bool {
            links.first.* = true;links.second.* = true;
            links.first.* and links.second.*
        }
        comptime fn build()-><|-bool> {
            '(do {
                var left=false;var right=false;
                let links=Links {first:left.ref,second:right.ref};
                let result=write(links);
                result and left and right
            })
        }
        fn run()->bool {~<build()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generator_aggregates_preserve_mutable_callback_state() {
    let source = "typealias Toggle=%{flag:bool} comptime fn()->bool;
        comptime fn make()->Toggle {var flag=false;|| {flag=not flag;flag}}
        comptime fn build()-><|-bool> {
            let packet=(true,make());
            let (enabled,action)=packet;
            let first=action();let second=action();
            '(enabled and first and not second)
        }
        fn run()->bool {~<build()>}";
    assert_eq!(
        support::run_iir_with_tuple(source, "run", vec![]),
        Value::Bool(true)
    );
}

#[test]
fn quoted_runtime_pointer_nominal_wrappers_preserve_payload_identity() {
    let source = "enum Link {some(*bool)}
        newtype Address=*bool;
        comptime fn build()-><|-bool> {
            '(do {
                var flag=false;
                let wrapped=flag.ref.as(Address);
                let link=Link.some(wrapped.as(*bool));
                let .some(pointer)=link;
                pointer.* = true;
                let result=flag;
                result
            })
        }
        fn run()->bool {~<build()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn pointer_aggregates_do_not_admit_runtime_callbacks() {
    let source = "struct Packet {pointer:*bool,callback:fn()->bool}
        fn runtime()->bool {true}
        comptime fn build()-><|-bool> {
            var flag=false;
            let packet=Packet {pointer:flag.ref,callback:runtime};
            '(true)
        }
        fn run()->bool {~<build()>}";
    assert!(support::compile_with_protocols(source, &Default::default()).is_err());
}

#[test]
fn generator_variadic_inputs_preserve_callback_identity_and_value_siblings() {
    let source = "typealias Count=.Integer'builtin;
        typealias Counter=%{visits:Count} comptime fn()->Count;
        comptime fn counter()->Counter {var visits:Count=0;|| {visits+=1;visits}}
        comptime fn write(...items:Tuple<Counter,Counter,bool>)-><|-bool> {
            let (first,second,value)=items;
            let one=first();let two=second();let result=value and one == 1 and two == 2;'(result)
        }
        comptime fn outer()-><|-bool> {
            let next=counter();let code=write(next,next,true);
            let complete=next() == 3;'(complete and ~<code>)
        }
        fn run()->bool {~<outer()>}";
    assert_eq!(
        support::run_iir_with_tuple(source, "run", vec![]),
        Value::Bool(true)
    );
}

#[test]
fn generator_callback_spread_packets_evaluate_once_before_later_arguments() {
    for signature in [
        "first:Counter,second:Counter,value:bool",
        "...items:Tuple<Counter,Counter,bool>",
    ] {
        let binding = if signature.starts_with("...") {
            "let (first,second,value)=items;"
        } else {
            ""
        };
        let source = format!(
            "typealias Count=.Integer'builtin;
            typealias Counter=%{{visits:Count}} comptime fn()->Count;
            comptime fn counter()->Counter {{var visits:Count=0;|| {{visits+=1;visits}}}}
            comptime fn write({signature})-><|-bool> {{
                {binding}let one=first();let two=second();
                let correct=value and one == 3 and two == 4;'(correct)
            }}
            comptime fn outer()-><|-bool> {{
                let next=counter();
                let code=write(...do {{let step=next();assumes step == 1;(next,next)}},next() == 2);
                let complete=next() == 5;'(complete and ~<code>)
            }}
            fn run()->bool {{~<outer()>}}"
        );
        assert_eq!(
            support::run_iir_with_tuple(&source, "run", vec![]),
            Value::Bool(true)
        );
    }
}

#[test]
fn generator_property_packets_preserve_callback_state_and_value_fields() {
    let source = "typealias Count=.Integer'builtin;
        typealias Counter=%{visits:Count} comptime fn()->Count;
        comptime fn counter()->Counter {var visits:Count=0;|| {visits+=1;visits}}
        comptime fn schema(...properties:T)->T where T {properties}
        typealias Fields=(schema {action:counter(),enabled:true})'type;
        comptime fn write(...fields:Fields)-><|-bool> {
            let visit=fields.action();let correct=fields.enabled and visit == 2;'(correct)
        }
        comptime fn outer()-><|-bool> {
            let next=counter();
            let code=write {action:next,enabled:next() == 1};
            let complete=next() == 3;'(complete and ~<code>)
        }
        fn run()->bool {~<outer()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generator_live_collections_and_spreads_cannot_export_pointers() {
    for argument in ["flag.ref,true", "...do {(flag.ref,true)}"] {
        let source = format!(
            "comptime fn export(...items:Tuple<*bool,bool>)-><|-Tuple<*bool,bool>> {{'(items)}}
            comptime fn outer()-><|-Tuple<*bool,bool>> {{
                var flag=false;export({argument})
            }}
            fn run()->Tuple<*bool,bool> {{~<outer()>}}"
        );
        assert!(support::compile_with_tuple_protocols(&source, &Default::default()).is_err());
    }
}

#[test]
fn generator_postconditions_keep_entry_values_after_parameter_updates() {
    let source = "struct State {flag:bool}
        comptime fn build(state:State)-><|-bool>
        where ensures state.flag and not state'old.flag
        {
            state.flag=true;let result=state.flag;'(result)
        }
        fn run()->bool {~<build(State {flag:false})>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("state.flag=true", "state.flag=false");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(failure.contains("postcondition rejected"), "{failure}");
}

#[test]
fn generator_entry_aggregates_preserve_nested_value_snapshots() {
    let source = "struct Flag {value:bool}
        struct State {flag:bool,nested:Flag}
        comptime fn build(state:State)-><|-bool>
        where ensures state.flag and state.nested.value
            and not state'old.flag and not state'old.nested.value
        {
            state.flag=true;state.nested.value=true;'(true)
        }
        comptime fn outer()-><|-bool> {
            let state=State {flag:false,nested:Flag {value:false}};
            let code=build(state);let unchanged=not state.flag and not state.nested.value;
            '(unchanged and ~<code>)
        }
        fn run()->bool {~<outer()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
    for old in ["not state'old.flag", "not state'old.nested.value"] {
        let invalid = source.replace(old, &old[4..]);
        let error = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
        assert!(error.contains("postcondition rejected"), "{error}");
    }
}

#[test]
fn generator_entry_values_are_isolated_across_nested_calls() {
    let source = "struct State {flag:bool}
        comptime fn build(state:State)-><|-bool>
        where ensures not state'old.flag and state.flag
        {
            state.flag=true;'(true)
        }
        comptime fn outer(state:State)-><|-bool>
        where ensures state'old.flag and not state.flag
        {
            let nested=build(State {flag:false});state.flag=false;nested
        }
        fn run()->bool {~<outer(State {flag:true})>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace(
        "not state'old.flag and state.flag",
        "state'old.flag and state.flag",
    );
    let error = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(error.contains("postcondition rejected"), "{error}");
}

#[test]
fn trait_default_forwarding_preserves_value_and_entry_snapshots() {
    let source = "struct State {flag:bool}
        trait Build {
            comptime fn build(self,state:State)-><|-bool>
                where ensures not state'old.flag and state.flag;
            comptime fn again(self,state:State)-><|-bool>
                where ensures not state'old.flag and not state.flag
            {
                self.as(Build).build(state)
            }
        }
        struct Builder {}
        impl Build for Builder {
            comptime fn build(self,input:State)-><|-bool> {
                input.flag=true;'(true)
            }
        }
        comptime fn outer()-><|-bool> {
            let builder=Builder {};let state=State {flag:false};
            let code=builder.as(Build).again(state);
            if not state.flag {code} else {'(false)}
        }
        fn run()->bool {~<outer()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("input.flag=true", "input.flag=false");
    let error = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(error.contains("postcondition rejected"), "{error}");
}

#[test]
fn generator_matches_mutate_owned_payloads_without_changing_the_source() {
    let source = "struct State {flag:bool}
        enum Link {some(State),none}
        comptime fn build(link:Link)-><|-bool> {
            link match {
                .some(state)=>{state.flag=true;let value=state.flag;'(value)},
                .none=>'(false)
            }
        }
        comptime fn outer()-><|-bool> {
            let state=State {flag:false};let link=Link.some(state);
            let code=build(link);
            let unchanged=not state.flag and (link match {.some(saved)=>not saved.flag,.none=>false});
            '(unchanged and ~<code>)
        }
        fn run()->bool {~<outer()> and not ~<build(Link.none)>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generator_let_else_exports_owned_values_and_evaluates_guards_once() {
    let source = "typealias Count=.Integer'builtin;
        struct State {flag:bool}
        comptime fn build(enabled:bool)-><|-bool> {
            let state=State {flag:false};var visits:Count=0;
            let (copy,true) if do {visits+=1;true} = (state,enabled)
                else {let skipped=visits == 0;return '(skipped);};
            copy.flag=true;
            let result=copy.flag and not state.flag and visits == 1;
            '(result)
        }
        fn run()->bool {~<build(true)> and ~<build(false)>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generator_failed_guards_preserve_writes_for_later_candidates() {
    let source = "comptime fn build()-><|-bool> {
        var changed=false;var initialized=false;
        do {initialized=not initialized;true} match {
            first if do {changed=true;false} => '(false),
            second if changed => {let result=initialized and changed and second;'(result)},
            _=>'(false)
        }
    }
    fn run()->bool {~<build()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generator_failed_let_else_guard_keeps_outer_receiver_writeback() {
    let source = "struct State {flag:bool}
        impl State {comptime fn mark(self)->bool {self.flag=true;false}}
        comptime fn build()-><|-bool> {
            let state=State {flag:false};
            let copy if state.mark() = state
                else {let marked=state.flag;return '(marked);};
            '(false)
        }
        fn run()->bool {~<build()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("return '(marked);", "'(marked);");
    let error = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(error.contains("must diverge"), "{error}");
}

#[test]
fn generator_tuple_iteration_preserves_shared_owned_callbacks() {
    let source = "typealias Toggle=%{flag:bool} comptime fn()->bool;
        comptime fn toggle()->Toggle {var flag=false;|| {flag=not flag;flag}}
        comptime fn build()-><|-bool> {
            let first=toggle();let second=toggle();
            let actions=(first,second,first);
            inline for action in actions'tuple_enumerate {action();}
            let result=first() and not second();'(result)
        }
        fn run()->bool {~<build()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generator_tuple_iteration_preserves_guard_continue_and_break_effects() {
    let source = "typealias Cell=%{flag:bool} comptime fn(bool)->bool;
        comptime fn cell(initial:bool)->Cell {
            var flag=initial;|value:bool| {let before=flag;flag=value;before}
        }
        comptime fn build()-><|-bool> {
            let first=cell(false);let second=cell(false);let third=cell(false);let fourth=cell(false);
            inline for (run_body, do_continue, action) if do {action(true); run_body}
                in ((false,false,first),(true,true,second),(true,false,third),(true,false,fourth))'tuple_enumerate {
                inline if do_continue {action(false);continue;}
                break;
            }
            let result=first(false) and not second(false) and third(false) and not fourth(false);
            '(result)
        }
        fn run()->bool {~<build()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generator_tuple_iteration_preserves_nominal_callback_fields() {
    let source = "typealias Cell=%{flag:bool} comptime fn(bool)->bool;
        comptime fn cell(initial:bool)->Cell {
            var flag=initial;|value:bool| {let before=flag;flag=value;before}
        }
        struct Action {update:Cell,value:bool}
        comptime fn build()-><|-bool> {
            let first=cell(false);let second=cell(true);
            let items=(Action {update:first,value:true},Action {update:second,value:false});
            inline for item in items'tuple_enumerate {item.update(item.value);}
            let result=first(false) and not second(false);'(result)
        }
        fn run()->bool {~<build()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generator_tuple_callback_elements_keep_binding_and_stage_restrictions() {
    let prefix = "typealias Toggle=%{flag:bool} comptime fn()->bool;
        comptime fn toggle()->Toggle {var flag=false;|| {flag=not flag;flag}}";
    let source = format!(
        "{prefix}
        comptime fn build()-><|-bool> {{
            let action=toggle();
            inline for next in (action,action)'tuple_enumerate {{next=action;}}
            '(true)
        }}
        fn run()->bool {{~<build()>}}"
    );
    let error = support::compile_with_protocols(&source, &Default::default()).unwrap_err();
    assert!(error.contains("immutable"), "{error}");
    let source = format!(
        "{prefix}
        comptime fn build()-><|-Toggle> {{
            let action=toggle();
            inline for next in (action,action)'tuple_enumerate {{return '(next);}}
        }}
        fn run()->Toggle {{~<build()>}}"
    );
    let error = support::compile_with_protocols(&source, &Default::default()).unwrap_err();
    assert!(
        error.contains("expression code must deliver a runtime result")
            || error.contains("comptime")
            || error.contains("capture"),
        "{error}"
    );
}

#[test]
fn generator_enum_replacement_preserves_owned_payload_snapshots() {
    let source = "struct State {flag:bool}
        enum Link {none,some(State)}
        comptime fn build()-><|-bool> {
            let state=State {flag:false};var slot=Link.none;
            slot=Link.some(state);let saved=slot;
            let .some(copy)=slot else {return '(false);};
            copy.flag=true;slot=Link.none;
            let .none=slot else {return '(false);};
            let .some(original)=saved else {return '(false);};
            let correct=copy.flag and not original.flag and not state.flag;
            '(correct)
        }
        fn run()->bool {~<build()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn quoted_runtime_aggregate_replacement_preserves_pointer_targets() {
    let source = "struct Link {pointer:*bool}
        comptime fn build()-><|-bool> {
            '(do {
                var first=false;var second=false;
                var link=Link {pointer:first.ref};
                let old=link.pointer;let address=link.ref;
                link=Link {pointer:second.ref};
                old.* = true;address.*.pointer.* = true;
                first and second
            })
        }
        fn run()->bool {~<build()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn code_method_contracts_observe_associated_values() {
    let source = "trait Flags {assoc enabled:bool=true;}
        struct Builder {}
        impl Builder {
            comptime fn build()-><|-bool>
                where requires Self.as(Flags).enabled, ensures Self.as(Flags).enabled {'(true)}
        }
        impl Flags for Builder {}
        fn run()->bool {~<Builder.build()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("enabled:bool=true", "enabled:bool=false");
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(failure.contains("precondition"), "{failure}");
    let bad_postcondition = invalid.replace("requires Self.as(Flags).enabled, ", "");
    let failure =
        support::compile_with_protocols(&bad_postcondition, &Default::default()).unwrap_err();
    assert!(failure.contains("postcondition"), "{failure}");
}

#[test]
fn generic_code_method_contracts_preserve_associated_instances() {
    let source = "trait Flags where enabled:bool {assoc flag:bool=enabled;}
        struct Holder where enabled:bool {}
        trait Builder where enabled:bool {
            comptime fn build(code:<x:bool|-bool>)-><x:bool|-bool>
                where requires Holder<enabled>.as(Flags<enabled>).flag,
                      ensures Holder<enabled>.as(Flags<enabled>).flag {code}
        }
        impl Builder<enabled> for Holder<enabled> where enabled:bool {}
        impl Flags<enabled> for Holder<enabled> where enabled:bool {}
        fn run(value:bool)->bool {const original:<source:bool|-bool> = '(not source);const code=Holder<true>.as(Builder<true>).build(original);~[x=value]<code>}";
    assert_eq!(
        run(source, "run", vec![Value::Bool(false)]),
        Value::Bool(true)
    );
    assert_eq!(
        run(source, "run", vec![Value::Bool(true)]),
        Value::Bool(false)
    );
    let explicit = source.replace(
        "impl Builder<enabled> for Holder<enabled> where enabled:bool {}",
        "impl Builder<enabled> for Holder<enabled> where enabled:bool {comptime fn build(input:<a:bool|-bool>)-><b:bool|-bool> where requires Holder<enabled>.as(Flags<enabled>).flag, ensures Holder<enabled>.as(Flags<enabled>).flag {input}}",
    );
    assert_eq!(
        run(&explicit, "run", vec![Value::Bool(false)]),
        Value::Bool(true)
    );
    let stronger = explicit.replace(
        "where requires Holder<enabled>.as(Flags<enabled>).flag, ensures",
        "where requires Holder<enabled>.as(Flags<enabled>).flag and Holder<false>.as(Flags<false>).flag, ensures",
    );
    let failure = support::compile_with_protocols(&stronger, &Default::default()).unwrap_err();
    assert!(
        failure.contains("precondition") || failure.contains("program-domain"),
        "{failure}"
    );
    let invalid = source.replace(
        "Holder<true>.as(Builder<true>)",
        "Holder<false>.as(Builder<false>)",
    );
    let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(failure.contains("precondition"), "{failure}");
}

#[test]
fn discarded_trait_pattern_calls_keep_selection_and_mutation() {
    let source = "typealias Byte=.u8'builtin;
        trait Builder {comptime fn touch(self)-><bool -| value:bool>;}
        struct Host {count:Byte} impl Builder for Host {
            comptime fn touch(self)-><bool -| value:bool> {
                assumes self.count < 255;self.count+=1;'<value>
            }
        }
        comptime fn emit()-><|-bool> {
            let host=Host {count:0};
            host.as(Builder).touch();
            let correct=host.count==1;'(correct)
        }
        fn run()->bool {~<emit()>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn expression_method_results_receive_partial_result_context() {
    let source="trait Builder {comptime fn pair(seed:B)-><x:A |-Tuple<A,B>> where A,B;}
        struct Host {} impl Builder for Host {
            comptime fn pair(seed:B)-><x:A |-Tuple<A,B>> where A,B {'((x,seed))}
        }
        comptime fn accepts(code:<x:bool |-Tuple<bool,T>>)-><|-bool> where T {'(true)}
        fn run()->bool {~<accepts(if true {Host.as(Builder).pair('a')} else {Host.as(Builder).pair('b')})>}";
    assert_eq!(
        support::run_iir_with_tuple(source, "run", vec![]),
        Value::Bool(true)
    );
}

#[test]
fn generator_refutable_tuple_filters_preserve_callback_state_and_failed_writes() {
    for (pattern, guard, body, expected) in [
        (
            "(1,action)",
            "",
            "action(true);",
            "not first(false) and second(false)",
        ),
        (
            "(index,action if do {let before=action(false);action(not before);false})",
            "",
            "action(false);",
            "not first(false) and second(false)",
        ),
        (
            "(9,action)",
            "if do {action(true);true}",
            "action(true);",
            "not first(false) and not second(false)",
        ),
        (
            "((0 or 1) as index,action)",
            "",
            "action(true);continue;",
            "first(false) and second(false)",
        ),
    ] {
        let source = format!("typealias Cell=%{{flag:bool}} comptime fn(bool)->bool;
        comptime fn cell()->Cell {{var flag=false;|value:bool| {{let before=flag;flag=value;before}}}}
        comptime fn build()-><|-bool> {{
            let first=cell();let second=cell();
            inline for {pattern} {guard} in ((0,first),(1,second),(0,first))'tuple_enumerate {{ {body} }}
            let result={expected};'(result)
        }} fn run()->bool {{~<build()>}}");
        assert_eq!(
            support::run_iir(&source, "run", vec![]),
            Value::Bool(true),
            "{pattern}"
        );
    }
}

#[test]
fn generator_range_pattern_failure_keeps_receiver_updates() {
    for pattern in [
        "(index if do {state.toggle();false})",
        "(index and do {state.toggle();false} is true)",
    ] {
        let source = format!(
            "typealias Count=.Integer'builtin;
        struct State {{flag:bool,visits:Count}}
        impl State {{comptime fn toggle(self) {{self.flag=not self.flag;self.visits+=1;}}}}
        comptime fn build()-><|-bool> {{
            let state=State {{flag:false,visits:0}};
            inline for {pattern} in 0..3 {{state.flag=false;}}
            let result=state.flag and state.visits == 3;'(result)
        }} fn run()->bool {{~<build()>}}"
        );
        assert_eq!(
            support::run_iir(&source, "run", vec![]),
            Value::Bool(true),
            "{pattern}"
        );
    }
}

#[test]
fn generator_range_patterns_export_callbacks_and_keep_candidate_effects() {
    let source = "typealias Count=.Integer'builtin;
        typealias Counter=%{visits:Count} comptime fn()->Count;
        comptime fn counter()->Counter {var visits:Count=0;|| {visits+=1;visits}}
        comptime fn build()-><|-bool> {
            let next=counter();
            inline for (index and next is action) in 0..3 {action();}
            let result=next() == 4;'(result)
        } fn run()->bool {~<build()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
    let source = "typealias Count=.Integer'builtin;
        comptime fn build()-><|-bool> {
            var flag=false;var visits:Count=0;
            inline for ((index if do {flag=not flag;false}) or index) in 0..3 {
                visits += 1;
            }
            let result=flag and visits == 3;'(result)
        } fn run()->bool {~<build()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generator_range_pattern_guard_and_body_observe_current_state_in_order() {
    let source = "comptime fn build()-><|-bool> {
        var flag=false;var guards=0;var visits=0;
        inline for (index if do {flag=not flag;flag})
            if do {guards += 1;flag} in 0..3 {
            visits += 1;
        }
        let result=flag and guards == 2 and visits == 2;'(result)
    } fn run()->bool {~<build()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generator_var_else_mutability_applies_during_matching() {
    for pattern in [
        "value if do {value=true;true}",
        "(value and do {value=true;true} is true)",
    ] {
        let source = format!(
            "comptime fn build()-><|-bool> {{
            var {pattern}=false else {{return '(false);}};
            '(value)
        }} fn run()->bool {{~<build()>}}"
        );
        assert_eq!(
            support::run_iir(&source, "run", vec![]),
            Value::Bool(true),
            "{pattern}"
        );
        let immutable = source.replace("var ", "let ");
        assert!(support::compile_with_protocols(&immutable, &Default::default()).is_err());
    }
}

#[test]
fn generator_var_else_failure_discards_candidate_bindings_but_keeps_writes() {
    let source = "comptime fn build()-><|-bool> {
        let value=false;var touched=false;
        var value if do {value=true;touched=value;false} = false
            else {let result=touched and not value;return '(result);};
        '(false)
    } fn run()->bool {~<build()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
    let source = "comptime fn build()-><|-bool> {
        var touched=false;
        var ((value and do {value=true;touched=value;false} is true) or value) = false
            else {return '(false);};
        let result=touched and not value;'(result)
    } fn run()->bool {~<build()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generator_var_else_rebinding_preserves_callback_identity() {
    let source = "typealias Cell=%{flag:bool} comptime fn(bool)->bool;
        comptime fn cell()->Cell {var flag=false;|value:bool| {let before=flag;flag=value;before}}
        comptime fn build()-><|-bool> {
            let first=cell();let second=cell();
            var action if do {action=second;true} = first
                else {return '(false);};
            action(true);
            let result=not first(false) and second(false);'(result)
        } fn run()->bool {~<build()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn generator_irrefutable_bindings_share_pattern_computation_state() {
    for declaration in [
        "let (value and do {state.flag=true;state.flag} is observed)=false;",
        "let (action and do {action();state.flag=true;state.flag} is observed)=next;",
        "let (value and next is action)=false;action();state.flag=true;let observed=state.flag;",
        "var (value and do {value=true;state.flag=value;value} is observed)=false;",
    ] {
        let source = format!(
            "typealias Count=.Integer'builtin;
        typealias Counter=%{{visits:Count}} comptime fn()->Count;
        comptime fn counter()->Counter {{var visits:Count=0;|| {{visits+=1;visits}}}}
        struct State {{flag:bool}}
        comptime fn build()-><|-bool> {{
            let state=State {{flag:false}};let next=counter();{declaration}
            let calls=next();let result=state.flag and observed and calls == EXPECTED;'(result)
        }} fn run()->bool {{~<build()>}}"
        );
        let source = source.replace(
            "EXPECTED",
            if declaration.contains("action") {
                "2"
            } else {
                "1"
            },
        );
        assert_eq!(
            support::run_iir(&source, "run", vec![]),
            Value::Bool(true),
            "{declaration}"
        );
    }
}

#[test]
fn generator_irrefutable_tuple_patterns_export_shared_callbacks() {
    for (pattern, body, count) in [
        ("(1,(value and next is action))", "action();", 2),
        ("(index,(value and next() is observed))", "", 4),
        ("(index,(value and next is action))", "action();", 4),
    ] {
        let source = format!(
            "typealias Count=.Integer'builtin;
        typealias Counter=%{{visits:Count}} comptime fn()->Count;
        comptime fn counter()->Counter {{var visits:Count=0;|| {{visits+=1;visits}}}}
        comptime fn build()-><|-bool> {{
            let next=counter();
            inline for {pattern} in ((0,true),(1,false),(2,true))'tuple_enumerate {{{body}}}
            let result=next() == {count};'(result)
        }} fn run()->bool {{~<build()>}}"
        );
        assert_eq!(
            support::run_iir(&source, "run", vec![]),
            Value::Bool(true),
            "{pattern}"
        );
    }
}

#[test]
fn dependent_type_indices_preserve_code_method_program_refinement() {
    let source = "typealias Type=.Type'builtin;
        trait Build where T,index:T {
            comptime fn build(flag:bool)-><|-bool> where requires flag;
        }
        struct Builder {}
        impl Build<Type,bool> for Builder {
            comptime fn build(renamed:bool)-><|-bool> where requires renamed {'(true)}
        }
        fn run()->bool {~<Builder.as(Build<Type,bool>).build(true)>}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("build(true)", "build(false)");
    assert!(support::compile_with_protocols(&invalid, &Default::default()).is_err());
    let stronger = source.replace("requires renamed", "requires not renamed");
    let failure = support::compile_with_protocols(&stronger, &Default::default()).unwrap_err();
    assert!(
        failure.contains("strengthens trait program preconditions"),
        "{failure}"
    );
}

#[test]
fn dependent_type_indices_survive_generated_nominal_values() {
    let source = "typealias Type=.Type'builtin;
        struct Tagged where T,index:T {value:bool}
        trait Build where T,index:T {
            comptime fn build()-><|-Tagged<T,index>> {'(Tagged<T,index>{value:true})}
        }
        struct Builder {} impl Build<Type,bool> for Builder {}
        fn run()->bool {let value=~<Builder.as(Build<Type,bool>).build()>;value.value}";
    assert_eq!(run(source, "run", vec![]), Value::Bool(true));
    let scalar = source.replace("Build<Type,bool>", "Build<bool,true>");
    assert_eq!(run(&scalar, "run", vec![]), Value::Bool(true));
    let wrong = source.replace("let value=", "let value:Tagged<Type,Type>=");
    assert!(support::compile_with_protocols(&wrong, &Default::default()).is_err());
}

#[test]
fn comptime_code_receivers_keep_projected_places_across_argument_effects() {
    let source = "struct Builder {flag:bool}
        struct Owner {builder:Builder, sibling:bool}
        impl Builder {
            comptime fn build(self,flag:bool)-><|-bool> where ensures self.flag {
                self.flag=flag;let saved=self.flag;'(saved)
            }
        }
        comptime fn generate()-><|-bool> {
            let owner=Owner {builder:Builder {flag:false},sibling:false};
            let code=owner.builder.build(do {owner.sibling=true;true});
            if owner.builder.flag and owner.sibling {code} else {'(false)}
        }
        fn run()->bool {~<generate()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
    let invalid = source.replace("owner.sibling=true;true", "owner.sibling=true;false");
    let error = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
    assert!(error.contains("postcondition"), "{error}");
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn comptime_default_code_receivers_forward_after_local_writes() {
    let source = "trait Build {
            comptime fn build(self)-><|-bool>;
            comptime fn again(self)-><|-bool> {
                let before=self.as(Build).build();self.as(Build).build()
            }
        }
        struct Builder {flag:bool}
        struct Owner {inner:Builder,sibling:bool}
        impl Build for Builder {
            comptime fn build(self)-><|-bool> {
                self.flag=not self.flag;let saved=self.flag;'(saved)
            }
        }
        comptime fn generate()-><|-bool> {
            let owner=Owner {inner:Builder {flag:false},sibling:true};
            let code=owner.inner.as(Build).again();
            if not owner.inner.flag and owner.sibling {'(not ~<code>)} else {'(false)}
        }
        fn run()->bool {~<generate()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn comptime_code_receiver_rebinding_preserves_the_callers_permission() {
    let source = "struct Builder {flag:bool}
        impl Builder {
            comptime fn replace(self)-><|-bool> {self=Builder {flag:true};'(true)}
            comptime fn forward(self)-><|-bool> {self.replace()}
        }
        comptime fn generate()-><|-bool> {
            var owner=Builder {flag:false};let code=owner.forward();
            if owner.flag {code} else {'(false)}
        }
        fn run()->bool {~<generate()>}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
    let failure = support::compile_with_protocols(
        &source.replace("var owner", "let owner"),
        &Default::default(),
    )
    .unwrap_err();
    assert!(failure.contains("InvalidValueReference"), "{failure}");
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn quoting_a_value_receiver_freezes_its_value_before_later_mutation() {
    let source = "struct Builder {flag:bool}
        impl Builder {
            comptime fn build(self)-><|-Builder> {
                let saved='(self);self.flag=false;saved
            }
        }
        comptime fn generate()-><|-Builder> {
            let owner=Builder {flag:true};let code=owner.build();
            if not owner.flag {code} else {'(Builder {flag:false})}
        }
        fn run()->bool {let value=~<generate()>;value.flag}";
    assert_eq!(support::run_iir(source, "run", vec![]), Value::Bool(true));
}

#[test]
fn comptime_code_receiver_spreads_preserve_places_and_packet_evaluation() {
    let prefix = "struct Builder {flag:bool}
        impl Builder {
            comptime fn build(self,flag:bool)-><|-bool> {
                self=Builder {flag:flag};self.forward()
            }
            comptime fn forward(self)-><|-bool> {let flag=self.flag;'(flag)}
        }";
    for (preparation, call, observation) in [
        ("", "Builder.build(...(owner,true))", "owner.flag"),
        (
            "let packet=(owner,true);",
            "Builder.build(...packet)",
            "not owner.flag",
        ),
        (
            "var seen=false;",
            "Builder.build(...do {seen=not seen;(owner,true)})",
            "seen and not owner.flag",
        ),
    ] {
        let source = format!(
            "{prefix}
            comptime fn generate()-><|-bool> {{
                var owner=Builder {{flag:false}};{preparation}
                let code={call};if {observation} {{code}} else {{'(false)}}
            }} fn run()->bool {{~<generate()>}}"
        );
        assert_eq!(
            support::run_iir_with_tuple(&source, "run", vec![]),
            Value::Bool(true),
            "{source}"
        );
    }
}

#[test]
fn selected_contextual_methods_export_exit_state_for_public_postconditions() {
    for (parameters, result, body, call, tail) in [
        (
            "state:State",
            "<bool -| value:bool>",
            "'<value>",
            "const p=Host.as(Build).build(state);",
            "'(unchanged and (true match {~<p> => value,_=>false}))",
        ),
        (
            "code:<|-bool>,state:State",
            "bool",
            "true",
            "const result=Host.as(Build).build('(true),state);",
            "'(unchanged and result)",
        ),
    ] {
        let source = format!(
            "struct State {{flag:bool}}
            trait Build {{
                comptime fn build({parameters})->{result}
                where requires not state.flag, ensures not state'old.flag and state.flag;
            }}
            struct Host {{}}
            impl Build for Host {{
                comptime fn build({parameters})->{result} {{state.flag=true;{body}}}
            }}
            comptime fn outer()-><|-bool> {{
                let state=State {{flag:false}};
                {call}let unchanged=not state.flag;
                {tail}
            }}
            fn run()->bool {{~<outer()>}}"
        );
        assert_eq!(run(&source, "run", vec![]), Value::Bool(true));
        let invalid = source.replace("state.flag=true", "state.flag=false");
        let failure = support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
        assert!(failure.contains("postcondition rejected"), "{failure}");
    }
}

#[test]
fn contextual_consumer_receivers_write_back_through_inherent_and_trait_calls() {
    for call in [
        "host.read('(true),state)",
        "host.as(Read).read('(true),state)",
        "host.as(Read).forward('(true),state)",
    ] {
        let source = format!(
            "struct State {{flag:bool}}
            trait Read {{
                comptime fn read(self,code:<|-bool>,state:State)->bool
                where requires not state.flag, ensures state.flag;
                comptime fn forward(self,code:<|-bool>,state:State)->bool {{
                    self.as(Read).read(code,state)
                }}
            }}
            struct Host {{changed:bool}}
            impl Host {{comptime fn read(self,code:<|-bool>,state:State)->bool {{
                self.changed=true;state.flag=true;true
            }}}}
            impl Read for Host {{comptime fn read(self,code:<|-bool>,state:State)->bool {{
                self.changed=true;state.flag=true;true
            }}}}
            comptime fn outer()-><|-bool> {{
                let host=Host {{changed:false}};let state=State {{flag:false}};
                const result={call};let correct=result and host.changed and not state.flag;
                '(correct)
            }}
            fn run()->bool {{~<outer()>}}"
        );
        assert_eq!(run(&source, "run", vec![]), Value::Bool(true), "{call}");
        if call.contains("as(Read)") {
            let invalid = source.replace("state.flag=true", "state.flag=false");
            let failure =
                support::compile_with_protocols(&invalid, &Default::default()).unwrap_err();
            assert!(failure.contains("postcondition rejected"), "{failure}");
        }
    }
}

#[test]
fn contextual_consumer_receivers_evaluate_once_before_routed_inputs() {
    for call in [
        "factory.make().read('(true),.flag=factory.next())",
        "factory.make().read(.flag=factory.next(),'(true))",
        "Host.read(factory.make(),'(true),.flag=factory.next())",
        "factory.make().read(...('(true),),.flag=factory.next())",
    ] {
        let source=format!("typealias Count=.Integer'builtin;
            struct Host {{changed:bool}}
            impl Host {{
                comptime fn read(self,code:<|-bool>,.flag:bool=false)->bool {{
                    let first=not self.changed;self.changed=true;first and flag
                }}
            }}
            struct Factory {{trace:Count}}
            impl Factory {{
                comptime fn make(self)->Host {{self.trace=self.trace * 10 + 1;Host {{changed:false}}}}
                comptime fn next(self)->bool {{let ordered=self.trace == 1;self.trace=self.trace * 10 + 2;ordered}}
            }}
            comptime fn outer()-><|-bool> {{
                let factory=Factory {{trace:0}};const result={call};
                let correct=result and factory.trace == 12;'(correct)
            }}
            fn run()->bool {{~<outer()>}}");
        assert_eq!(
            support::run_iir_with_tuple(&source, "run", vec![]),
            Value::Bool(true),
            "{call}"
        );
    }
}

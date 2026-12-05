//! Source comptime reflection feeds ordinary list transformations and type inputs.
#[path = "support/execution.rs"]
#[allow(dead_code)]
mod support;

#[path = "support/sysroot_execution.rs"]
#[allow(dead_code)]
mod sysroot;

use comptime_interpretor::Value;

fn compile(source: &str) -> Result<nir::program::Package, String> {
    support::compile_with_source_bindings(
        &format!(
            "mod meta {{ {} }} {source}",
            include!("support/meta_source.rs")
        ),
        &support::meta_fixture_protocols(),
        luna::protocols::type_constructors::Selectors {
            meta_list: Some("input.meta.List"),
            ..Default::default()
        },
    )
}

#[test]
fn struct_fields_are_observed_in_order_with_applied_generic_types() {
    let package = compile(
        "
        typealias Type = .Type'builtin;
        typealias Symbol = .Symbol'builtin;
        struct Sample where T { first: T, second: bool }
        struct Empty {}
        comptime fn run() -> bool {
            let types = meta.struct_field_types(Sample<.u32'builtin>);
            let names = meta.struct_field_names(Sample<.u32'builtin>);
            types.length() == 2 and types[0] == .u32'builtin and types[1] == bool
                and names.length() == 2 and names[0] == .first and names[1] == .second
                and (meta.struct_field_types(Empty)).length() == 0
                and (meta.struct_field_names(Empty)).length() == 0
        }
        pure comptime fn Packet<...fields: meta.List<Type>> -> Type {Packet<...fields>}
        pure comptime fn Generated() -> Type {
            Packet<...meta.struct_field_types(Sample<bool>)>
        }
        comptime fn Direct() -> Type {Packet<bool,bool>}
    ",
    )
    .unwrap();
    assert_eq!(
        luna::invocation::invoke(&package, "run", 500_000).unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        luna::invocation::invoke(&package, "Generated", 500_000).unwrap(),
        luna::invocation::invoke(&package, "Direct", 500_000).unwrap()
    );
    let dump = package.to_string();
    assert!(dump.contains("(struct-field-types "), "{dump}");
    assert!(dump.contains("(struct-field-names "), "{dump}");
}

#[test]
fn reflection_evaluates_the_subject_once_and_preserves_opaque_fields() {
    let package = compile(
        "
        typealias Type = .Type'builtin;
        typealias Integer = .Integer'builtin;
        pure comptime fn Identity<T> -> Type {T}
        struct Sample { field: Identity<bool> }
        struct Counter { calls: Integer }
        impl Counter {
            comptime fn Selected(self) -> Type {
                self.calls = self.calls + 1;
                Sample
            }
        }
        comptime fn run() -> bool {
            let counter = Counter { calls: 0 };
            let types = meta.struct_field_types(counter.Selected());
            let names = meta.struct_field_names(counter.Selected());
            counter.calls == 2 and types[0] == Identity<bool> and names[0] == .field
        }
        comptime fn bad() -> Type {meta.struct_field_types(Identity<Sample>)[0]}
    ",
    )
    .unwrap();
    assert_eq!(
        luna::invocation::invoke(&package, "run", 500_000).unwrap(),
        Value::Bool(true)
    );
    assert!(luna::invocation::invoke(&package, "bad", 500_000).is_err());
}

#[test]
fn reflection_rejects_non_structs_wrong_operands_and_runtime_invocation() {
    for source in [
        "comptime fn bad() {meta.struct_field_types(true);}",
        "fn bad() {meta.struct_field_types(bool);}",
        "comptime fn bad() {.struct_field_names'builtin();}",
        "comptime fn bad() {.struct_field_types'builtin(bool, bool);}",
    ] {
        assert!(compile(source).is_err(), "{source}");
    }
    let package = compile(
        "
        comptime fn bad() {meta.struct_field_types(bool);}
        struct Good { flag: bool }
        comptime fn good() -> bool {meta.struct_field_types(Good)[0] == bool}
    ",
    )
    .unwrap();
    assert!(luna::invocation::invoke(&package, "bad", 100_000).is_err());
    assert_eq!(
        luna::invocation::invoke(&package, "good", 100_000).unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn reflected_types_participate_in_required_elaboration_and_runtime_results() {
    let package = compile(
        "
        typealias Type = .Type'builtin;
        struct Flags { flag: bool }
        pure comptime fn First() -> Type {meta.struct_field_types(Flags)[0]}
        typealias Reflected = First();
        fn entry() -> Reflected {true}
        comptime fn early() -> bool {
            .struct_field_types'builtin(do {return true;}); false
        }
    ",
    )
    .unwrap();
    assert_eq!(
        luna::execution::interpret(&package, "entry", 100_000).unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        luna::invocation::invoke(&package, "early", 100_000).unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn ordinary_package_observes_fields_through_meta_without_builtin_access() {
    let directory =
        std::env::temp_dir().join(format!("luna-source-reflection-{}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let input = directory.join("input.fl");
    std::fs::write(
        &input,
        "
        use builtin.bool;
        struct Flags { enabled: bool }
        comptime fn run() -> bool {
            let names = meta.struct_field_names(Flags);
            let types = meta.struct_field_types(Flags);
            names.length() == 1 and names[0] == .enabled and types[0] == bool
        }
    ",
    )
    .unwrap();
    let library = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_luna"))
        .arg(&input)
        .arg("--sysroot")
        .arg(&library)
        .args(["--build-target", "x86_64", "linux", "64"])
        .args(["--invoke-comptime", "run"])
        .output()
        .unwrap();
    std::fs::remove_dir_all(directory).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "(bool true)"
    );
}

#[test]
fn existing_source_invocation_can_observe_a_newly_published_struct_in_the_same_vm() {
    let source = "
        typealias Type = .Type'builtin;
        comptime fn First(subject: Type) -> Type {meta.struct_field_types(subject)[0]}
    ";
    let baseline = compile(source).unwrap();
    let published = compile(&format!("{source} struct Generated {{flag:bool}}")).unwrap();
    let generated = published
        .structs
        .iter()
        .find(|item| item.name == "Generated")
        .unwrap();
    let entry = baseline
        .functions
        .iter()
        .find(|item| item.name == "First")
        .unwrap()
        .declaration;
    let ty = nir::Term::Nominal {
        declaration: generated.declaration,
        arguments: vec![],
    };
    let mut vm =
        comptime_interpretor::Interpreter::for_comptime(&baseline, Default::default()).unwrap();
    assert!(vm.invoke(entry, vec![Value::Type(ty.clone())]).is_err());
    let before = vm.remaining_steps();
    vm.install_generated_structs(std::slice::from_ref(generated))
        .unwrap();
    assert!(vm.remaining_steps() < before);
    assert_eq!(
        vm.invoke(entry, vec![Value::Type(ty)]).unwrap(),
        Value::Type(nir::Term::Primitive(nir::Primitive::Bool))
    );
}

#[test]
fn source_invocation_retains_generated_descriptors_after_publisher_storage_is_dropped() {
    let source = "
        typealias Type = .Type'builtin;
        comptime fn First(subject: Type) -> Type {meta.struct_field_types(subject)[0]}
    ";
    let baseline = compile(source).unwrap();
    let entry = baseline
        .functions
        .iter()
        .find(|item| item.name == "First")
        .unwrap()
        .declaration;
    let mut vm =
        comptime_interpretor::Interpreter::for_comptime(&baseline, Default::default()).unwrap();
    let (ty, witness) = {
        let published = compile(&format!("{source} struct Generated {{flag:bool}}")).unwrap();
        let generated = published
            .structs
            .into_iter()
            .find(|item| item.name == "Generated")
            .unwrap();
        let ty = nir::Term::Nominal {
            declaration: generated.declaration,
            arguments: vec![],
        };
        let definitions: std::sync::Arc<[nir::program::Struct]> = vec![generated].into();
        let witness = std::sync::Arc::downgrade(&definitions);
        vm.install_owned_generated_structs_with(definitions, || Ok::<_, ()>(()))
            .unwrap();
        (ty, witness)
    };
    assert_eq!(
        vm.invoke(entry, vec![Value::Type(ty)]).unwrap(),
        Value::Type(nir::Term::Primitive(nir::Primitive::Bool))
    );
    assert!(witness.upgrade().is_some());
    drop(vm);
    assert!(witness.upgrade().is_none());
}

#[test]
fn source_struct_build_uses_checked_publication_without_replaying_argument_effects() {
    use comptime_interpretor::{PreparedStructBuild, StructBuildRequest};
    use hir::{HirArena, Ident, Symbol};
    use rustc_span::DUMMY_SP;
    use std::{
        cell::{Cell, RefCell},
        collections::BTreeMap,
        sync::Arc,
    };
    let package = compile(
        "
        typealias Type = .Type'builtin;
        typealias Integer = .Integer'builtin;
        comptime fn Selected(value:Type)->Type {value}
        comptime fn run() -> bool {
            var count: Integer = 0;
            let built = .build_struct'builtin(
                do { count = count * 10 + 1; .Generated },
                do { count = count * 10 + 2; [.flag] },
                do { count = count * 10 + 3; [Selected(bool)] });
            count == 123 and meta.struct_field_types(built)[0] == bool
                and meta.struct_field_names(built)[0] == .flag
        }
    ",
    )
    .unwrap();
    assert!(package.to_string().contains("(build-struct "));
    let entry = package
        .functions
        .iter()
        .find(|item| item.name == "run")
        .unwrap()
        .declaration;
    let arena = HirArena::new();
    let published = RefCell::new(hir::Package::new());
    let calls = Cell::new(0);
    let commits = Cell::new(0);
    let builder = |request: &StructBuildRequest, steps: &mut u64| {
        calls.set(calls.get() + 1);
        assert_eq!(published.borrow().num_defs(), 0);
        assert!(request.to_string().contains("(name \"Generated\")"));
        let mut candidate = published.borrow().clone();
        let mut batch = hir::definitions::DefinitionBatch::new(&mut candidate);
        let owner = batch.reserve().unwrap();
        let fields: Vec<_> = request
            .fields
            .iter()
            .map(|field| hir::definitions::TypedField {
                name: Ident::new(Symbol::intern(&field.name), DUMMY_SP),
                ty: Arc::new(field.ty.clone()),
                span: DUMMY_SP,
            })
            .collect();
        let mut fuel = 100_000;
        let info = hir::definitions::assemble_struct(
            &arena,
            owner,
            Ident::new(Symbol::intern(&request.name), DUMMY_SP),
            &fields,
            DUMMY_SP,
            &mut fuel,
        )
        .unwrap();
        batch.define(info, None, None).unwrap();
        let (_, checked) = elaboration::definitions::publish_with_invocation_budget(
            &mut batch,
            &mut fuel,
            steps,
            &BTreeMap::from([(0, 77123)]),
            &Default::default(),
            None,
        )
        .unwrap();
        let result = checked.structs[0].declaration;
        let published = &published;
        let commits = &commits;
        Ok(PreparedStructBuild {
            definitions: checked.structs.into(),
            result,
            commit: Box::new(move || {
                *published.borrow_mut() = candidate;
                commits.set(commits.get() + 1);
                Ok(())
            }),
        })
    };
    let mut vm = comptime_interpretor::Interpreter::for_comptime(&package, Default::default())
        .unwrap()
        .with_struct_builder(&builder);
    assert_eq!(vm.invoke(entry, vec![]).unwrap(), Value::Bool(true));
    assert_eq!(
        vm.bytecode_invocations(),
        support::calls(&package, &vm).len()
    );
    assert_eq!(
        support::calls(&package, &vm)
            .iter()
            .filter(|name| **name == "Selected")
            .count(),
        1
    );
    assert_eq!(calls.get(), 1);
    assert_eq!(commits.get(), 1);
    assert_eq!(published.borrow().num_defs(), 1);
}

#[test]
fn source_struct_build_rejects_runtime_wrong_inputs_and_missing_service() {
    for source in [
        "fn bad() -> .Type'builtin {.build_struct'builtin(.Generated, [.flag], [bool])}",
        "comptime fn Bad() -> .Type'builtin {.build_struct'builtin(true, [.flag], [bool])}",
        "comptime fn Bad() -> .Type'builtin {.build_struct'builtin(.Generated, [.flag])}",
    ] {
        assert!(compile(source).is_err(), "{source}");
    }
    let package = compile(
        "comptime fn Generate() -> .Type'builtin {.build_struct'builtin(.Generated, [.flag], [bool])}",
    )
    .unwrap();
    assert!(luna::invocation::invoke(&package, "Generate", 500_000).is_err());
}

#[test]
fn source_struct_build_rejection_does_not_commit_and_can_retry_in_the_same_vm() {
    use comptime_interpretor::{Error, ErrorKind, PreparedStructBuild, StructBuildRequest};
    use std::cell::Cell;
    let package = compile("
        comptime fn Generate() -> .Type'builtin {.build_struct'builtin(.Generated, [.flag], [bool])}
        comptime fn Mismatch() -> .Type'builtin {.build_struct'builtin(.Generated, [.flag], [])}
        comptime fn Duplicate() -> .Type'builtin {.build_struct'builtin(.Generated, [.flag, .flag], [bool, bool])}
    ").unwrap();
    let entry = |name| {
        package
            .functions
            .iter()
            .find(|item| item.name == name)
            .unwrap()
            .declaration
    };
    let mode = Cell::new(0);
    let calls = Cell::new(0);
    let commits = Cell::new(0);
    let builder = |request: &StructBuildRequest, steps: &mut u64| {
        calls.set(calls.get() + 1);
        *steps = steps.saturating_sub(7);
        let fail = Error {
            kind: ErrorKind::Type,
            source: Some(request.source),
        };
        if mode.get() == 0 {
            return Err(fail);
        }
        let result = nir::DeclarationId {
            package: 77124,
            local: 0,
        };
        let definition = nir::program::Struct {
            declaration: result,
            name: if mode.get() == 1 {
                "Wrong".into()
            } else {
                request.name.clone()
            },
            type_parameters: vec![],
            parameter_types: vec![],
            requirements: vec![],
            capabilities: vec![],
            fields: request
                .fields
                .iter()
                .map(|field| (field.name.clone(), field.ty.clone()))
                .collect(),
            packed: nir::program::PackedMode::None,
        };
        let mode = &mode;
        let commits = &commits;
        Ok(PreparedStructBuild {
            definitions: vec![definition].into(),
            result,
            commit: Box::new(move || {
                if mode.get() == 2 {
                    return Err(fail);
                }
                commits.set(commits.get() + 1);
                Ok(())
            }),
        })
    };
    let mut vm = comptime_interpretor::Interpreter::for_comptime(&package, Default::default())
        .unwrap()
        .with_struct_builder(&builder);
    for name in ["Mismatch", "Duplicate"] {
        assert!(vm.invoke(entry(name), vec![]).is_err());
    }
    assert_eq!(calls.get(), 0);
    for failure in 0..3 {
        mode.set(failure);
        let before = vm.remaining_steps();
        assert!(vm.invoke(entry("Generate"), vec![]).is_err());
        assert!(vm.remaining_steps() < before);
        assert_eq!(commits.get(), 0);
    }
    mode.set(3);
    let Value::Type(generated) = vm.invoke(entry("Generate"), vec![]).unwrap() else {
        panic!("expected Type")
    };
    assert_eq!(
        vm.reflect_struct(&generated).unwrap().fields[0].name,
        "flag"
    );
    assert_eq!(calls.get(), 4);
    assert_eq!(commits.get(), 1);
}

#[test]
fn source_struct_build_shares_budget_and_does_not_request_after_early_return() {
    use comptime_interpretor::{PreparedStructBuild, StructBuildRequest};
    use std::cell::Cell;
    let package = compile(
        "
        comptime fn Generate() -> .Type'builtin {.build_struct'builtin(.Generated, [.flag], [bool])}
        comptime fn early() -> bool {
            .build_struct'builtin(do {return true;}, [.flag], [bool]); false
        }
    ",
    )
    .unwrap();
    assert_eq!(
        luna::invocation::invoke(&package, "early", 500_000).unwrap(),
        Value::Bool(true)
    );
    let entry = package
        .functions
        .iter()
        .find(|item| item.name == "Generate")
        .unwrap()
        .declaration;
    let mode = Cell::new(0);
    let commits = Cell::new(0);
    let builder = |request: &StructBuildRequest, steps: &mut u64| {
        if mode.get() == 2 {
            panic!("host preparation failed")
        }
        *steps = if mode.get() == 0 { 0 } else { u64::MAX };
        let result = nir::DeclarationId {
            package: 77125,
            local: 0,
        };
        let definition = nir::program::Struct {
            declaration: result,
            name: request.name.clone(),
            type_parameters: vec![],
            parameter_types: vec![],
            requirements: vec![],
            capabilities: vec![],
            fields: request
                .fields
                .iter()
                .map(|field| (field.name.clone(), field.ty.clone()))
                .collect(),
            packed: nir::program::PackedMode::None,
        };
        let commits = &commits;
        Ok(PreparedStructBuild {
            definitions: vec![definition].into(),
            result,
            commit: Box::new(move || {
                commits.set(commits.get() + 1);
                Ok(())
            }),
        })
    };
    for current in 0..3 {
        mode.set(current);
        let mut vm = comptime_interpretor::Interpreter::for_comptime(&package, Default::default())
            .unwrap()
            .with_struct_builder(&builder);
        let before = vm.remaining_steps();
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| vm.invoke(entry, vec![])));
        match current {
            0 => {
                assert!(result.unwrap().is_err());
                assert_eq!(commits.get(), 0);
                assert_eq!(vm.remaining_steps(), 0);
            }
            1 => {
                assert!(result.unwrap().is_ok());
                assert_eq!(commits.get(), 1);
                assert!(vm.remaining_steps() < before);
            }
            _ => {
                assert!(result.is_err());
                assert_eq!(commits.get(), 1);
                assert_eq!(vm.remaining_steps(), 0);
            }
        }
    }
}

#[test]
fn source_builds_chain_through_the_compiler_publisher_and_keep_final_nir() {
    use std::collections::BTreeMap;
    let package = compile(
        "
        comptime fn Generate() -> .Type'builtin {
            let first = .build_struct'builtin(.First, [.flag], [bool]);
            .build_struct'builtin(.Second, [.nested], [first])
        }
    ",
    )
    .unwrap();
    let entry = package
        .functions
        .iter()
        .find(|item| item.name == "Generate")
        .unwrap()
        .declaration;
    let arena = hir::HirArena::new();
    let publisher = elaboration::definitions::StructPublisher::new(
        &arena,
        hir::Package::new(),
        0,
        BTreeMap::from([(0, 79123)]),
        Default::default(),
        None,
        100_000,
    )
    .unwrap();
    let generated = {
        let builder = |request: &comptime_interpretor::StructBuildRequest, steps: &mut u64| {
            publisher.prepare(request, steps)
        };
        let mut vm = comptime_interpretor::Interpreter::for_comptime(&package, Default::default())
            .unwrap()
            .with_struct_builder(&builder);
        let Value::Type(generated) = vm.invoke(entry, vec![]).unwrap() else {
            panic!("expected Type")
        };
        let nested = vm.reflect_struct(&generated).unwrap().fields[0].ty.clone();
        assert_eq!(
            vm.reflect_struct(&nested).unwrap().fields[0].ty,
            nir::Term::Primitive(nir::Primitive::Bool)
        );
        generated
    };
    let (hir, checked) = publisher.finish();
    assert_eq!(hir.num_defs(), 2);
    let checked = checked.unwrap();
    let mut next =
        comptime_interpretor::Interpreter::for_comptime(&checked, Default::default()).unwrap();
    let nested = next.reflect_struct(&generated).unwrap().fields[0]
        .ty
        .clone();
    assert_eq!(
        next.reflect_struct(&nested).unwrap().fields[0].ty,
        nir::Term::Primitive(nir::Primitive::Bool)
    );
}

#[test]
fn computed_type_receivers_keep_dynamic_inputs_and_evaluate_once() {
    let package = compile(
        "
        use meta.builtin.{Type, Integer};
        struct Row {flag:bool}
        struct Counter {calls:Integer}
        impl Counter {
            comptime fn Select(self, subject:Type)->Type {
                self.calls = self.calls + 1;
                subject
            }
        }
        comptime fn inspect(subject:Type)->bool {
            let counter = Counter {calls:0};
            let a = (if true {subject} else {bool}).struct_field_names();
            let b = (do {counter.Select(subject)}).struct_field_types();
            let c = counter.Select(subject).struct_field_names();
            let d = (true match {true=>subject,false=>bool}).struct_field_types();
            a[0] == .flag and b[0] == bool and c[0] == .flag and d[0] == bool
                and counter.calls == 2
        }
        comptime fn run()->bool {inspect(Row)}
        comptime fn returning(flag:bool)->bool {
            (if flag {return true;} else {Row}).struct_field_names(); false
        }
        comptime fn early()->bool {returning(true)}
        ",
    )
    .unwrap();
    for entry in ["run", "early"] {
        assert_eq!(
            luna::invocation::invoke(&package, entry, 500_000).unwrap(),
            Value::Bool(true)
        );
    }
}

#[test]
fn structure_observations_and_subject_calls_execute_as_bytecode() {
    let package = compile(
        "typealias Type=.Type'builtin;
        struct Record where T {first:T,second:bool}
        enum Event where T {net.{idle,data(T),record {value:T}},stopped,empty.{}}
        comptime fn Selected(value:Type)->Type {value}
        comptime fn run()->bool {
            let fields=meta.struct_field_types(Selected(Record<bool>));
            let names=Selected(Record<bool>).struct_field_names();
            let groups=meta.enum_group_paths(Selected(Event<bool>));
            let paths=meta.enum_variant_paths(Selected(Event<bool>));
            let shapes=meta.enum_variant_shapes(Selected(Event<bool>));
            let labels=meta.enum_variant_field_names(Selected(Event<bool>));
            let types=Selected(Event<bool>).enum_variant_field_types();
            fields.length()==2 and fields[0]==bool and fields[1]==bool
                and names[0]==.first and names[1]==.second
                and groups.length()==2 and groups[0][0]==.net and groups[1][0]==.empty
                and paths[1][0]==.net and paths[1][1]==.data
                and shapes[0]==.unit and shapes[1]==.tuple and shapes[2]==.named
                and labels[2][0]==.value and types[1][0]==bool and types[2][0]==bool
        }
        comptime fn early()->bool {meta.enum_group_paths(do {return true;});false}
        comptime fn bad()->bool {meta.struct_field_types(bool);false}",
    )
    .unwrap();
    let mut vm = comptime_interpretor::Interpreter::for_comptime(
        &package,
        comptime_interpretor::Budget {
            steps: 2_000_000,
            ..Default::default()
        },
    )
    .unwrap();
    for name in ["run", "early", "bad", "run"] {
        let before = vm.bytecode_invocations();
        let before_events = support::calls(&package, &vm).len();
        let result = vm.invoke(support::id(&package, name), vec![]);
        if name == "bad" {
            assert_eq!(
                result.unwrap_err().kind,
                comptime_interpretor::ErrorKind::Type
            );
        } else {
            assert_eq!(result.unwrap(), Value::Bool(true));
        }
        let calls = support::calls(&package, &vm);
        assert_eq!(
            vm.bytecode_invocations() - before,
            calls.len() - before_events,
            "{name}: {:?}",
            &calls[before_events..]
        );
        if name == "run" {
            assert_eq!(
                calls[before_events..]
                    .iter()
                    .filter(|name| **name == "Selected")
                    .count(),
                7
            );
        }
    }
}

#[test]
fn ordered_field_objects_keep_receiver_admission_and_recover_after_failure() {
    let package = compile(
        "use meta.builtin.Type;
        struct Row { field: bool }
        pure comptime fn Identity<T> -> Type { T }
        comptime fn bad_struct() -> meta.Object { bool.struct_fields() }
        comptime fn bad_enum() -> meta.List<meta.Object> { Row.enum_variant_fields() }
        comptime fn bad_opaque() -> meta.Object { Identity<Row>.struct_fields() }
        comptime fn good() -> bool {
            let fields = Row.struct_fields();
            fields.length() == 1 and (fields.key(0) matches .field?)
                and (fields.value<Type>(0) match { value? => value == bool, null => false, })
        }",
    )
    .unwrap();
    let mut vm = comptime_interpretor::Interpreter::for_comptime(
        &package,
        comptime_interpretor::Budget {
            steps: 1_000_000,
            ..Default::default()
        },
    )
    .unwrap();
    for name in ["bad_struct", "bad_enum", "bad_opaque"] {
        let failure = vm.invoke(support::id(&package, name), vec![]).unwrap_err();
        assert_eq!(
            failure.kind,
            comptime_interpretor::ErrorKind::Type,
            "{name}: {failure}"
        );
        assert_eq!(
            vm.invoke(support::id(&package, "good"), vec![]).unwrap(),
            Value::Bool(true)
        );
    }
}

#[test]
fn sysroot_reflection_uses_receiver_domains_without_unfolding_type_identity() {
    let package = sysroot::compile(
        "struct Row { field: bool }
        pure comptime fn Identity<T> -> Type { T }
        struct Counter { calls: Integer }
        struct Packet where T { item: T }
        impl Counter {
            comptime fn Selected(self) -> Type {
                self.calls = self.calls + 1;
                Row
            }
        }
        comptime fn good() -> bool {
            let counter = Counter { calls: 0 };
            let a = counter.Selected().struct_fields();
            let b = (do { counter.Selected() }).struct_fields();
            let c = (if true { counter.Selected() } else { bool }).struct_fields();
            let d = Packet<counter.Selected()>.struct_fields();
            counter.calls == 4 and (d.key(0) matches .item?) and a.length() == 1 and b.length() == 1
                and c.length() == 1 and (a.key(0) matches .field?)
                and (c.value<Type>(0) match { value? => value == bool, null => false, })
        }
        comptime fn bad() -> meta.Object { Identity<Row>.struct_fields() }",
    )
    .unwrap();
    let context = elaboration::ptc::Context::from_package(&package).unwrap();
    let queries =
        elaboration::materialization::SourceInvocationQueries::new(&package, &context, &[]);
    let solver = |predicate: &nir::program::TypePredicate, fuel: &mut u64| {
        queries.check(predicate, Default::default(), fuel)
    };
    let methods = |callee: &nir::program::Expr, fuel: &mut u64| queries.resolve(callee, fuel);
    let associated = |access: &nir::program::Expr, fuel: &mut u64| queries.associated(access, fuel);
    for tree in [false, true] {
        let budget = sysroot::COMPTIME_BUDGET;
        let mut vm = if tree {
            comptime_interpretor::Interpreter::for_comptime_tree(&package, budget)
        } else {
            comptime_interpretor::Interpreter::for_comptime(&package, budget)
        }
        .unwrap()
        .with_budgeted_type_solver(&solver)
        .with_method_resolver(&methods)
        .with_associated_resolver(&associated);
        for name in ["good", "bad", "good"] {
            let before = support::calls(&package, &vm).len();
            let result = vm.invoke(support::id(&package, name), vec![]);
            if name != "good" {
                assert_eq!(
                    result.unwrap_err().kind,
                    comptime_interpretor::ErrorKind::Type,
                    "tree={tree}"
                );
            } else {
                assert_eq!(result.unwrap(), Value::Bool(true), "tree={tree}");
            }
            assert_eq!(
                support::calls(&package, &vm)[before..]
                    .iter()
                    .filter(|name| *name == "Selected")
                    .count(),
                if name == "good" { 4 } else { 0 },
                "{name}: tree={tree}"
            );
        }
    }
}

#[test]
fn transparent_aliases_preserve_the_type_receiver_and_the_named_member_source() {
    let source = r#"
        ^attrs.metadata({ version: "1.0" })
        pure comptime fn Tagged<T> -> Type { T }
        typealias TaggedWord<T> = Tagged<T>;
        typealias Word = Tagged<u32>;
        typealias AnotherWord = Word;
        struct Catalog where T {
            pub typealias Entry = Tagged<T>;
        }
        typealias ConcreteCatalog = Catalog<u32>;
        pure comptime fn Factory() -> Type { Word }
        typealias Produced = Factory();
        struct Named where T {
            pub pure comptime fn attrs() -> bool { true }
        }
        typealias AlsoNamed = Named<bool>;
        struct OtherCatalog { pub typealias Entry = AlsoNamed; }
        typealias SecondCatalog = OtherCatalog;
        comptime fn inspect() -> bool {
            let inherited = AnotherWord'attribute.get<meta.Object>(.__flurry_metadata) match {
                data? => data.get<str>(.version) matches "1.0"?,
                null => false,
            };
            inherited and Named<bool>.attrs() and AlsoNamed.attrs()
                and TaggedWord<u32>'attribute.has_key(.__flurry_metadata)
                and Produced'attribute.has_key(.__flurry_metadata)
                and Catalog<u32>.Entry'attribute.has_key(.__flurry_metadata)
                and ConcreteCatalog.Entry'attribute.has_key(.__flurry_metadata)
                and SecondCatalog.Entry.attrs()
                and not u32'attribute.has_key(.__flurry_metadata)
        }
    "#;
    let package = sysroot::compile(source).unwrap();
    for reference in [false, true] {
        sysroot::with_comptime(&package, sysroot::COMPTIME_BUDGET, reference, |vm| {
            assert_eq!(
                vm.invoke(support::id(&package, "inspect"), vec![]).unwrap(),
                Value::Bool(true)
            );
        });
    }
}

#[test]
fn generic_type_receivers_keep_negative_evidence_separate_from_reflection_admission() {
    let source = "struct Row { field: bool }
        comptime fn field_count() -> Integer
        where T, requires T != Type
        {
            T.struct_fields().length()
        }
        comptime fn good() -> bool { field_count<Row>() == 1 }
        comptime fn bad() -> Integer { field_count<bool>() }";
    let package = sysroot::compile(source).unwrap();
    assert_eq!(
        luna::invocation::invoke(&package, "good", 1_000_000).unwrap(),
        Value::Bool(true)
    );
    let failure = luna::invocation::invoke(&package, "bad", 1_000_000).unwrap_err();
    assert!(
        failure.contains("type mismatch during comptime evaluation at"),
        "{failure}"
    );
    let failure = sysroot::compile(&source.replace(", requires T != Type", ""))
        .err()
        .expect("unknown subject identity must not refute the Type implementation");
    assert!(failure.contains("classification is unsettled"), "{failure}");
}

#[test]
fn computed_normal_form_receiver_keeps_live_clause_inputs() {
    let package = sysroot::compile(
        "struct Row { field: bool }
        pure comptime fn Identity<T> -> Type { T }
        struct Counter { calls: Integer }
        impl Counter {
            comptime fn Selected(self) -> Type {
                self.calls = self.calls + 1;
                Row
            }
        }
        comptime fn bad_computed() -> meta.Object {
            let counter = Counter { calls: 0 };
            Identity<counter.Selected()>.struct_fields()
        }",
    )
    .unwrap();
    for tree in [false, true] {
        let budget = sysroot::COMPTIME_BUDGET;
        let mut vm = if tree {
            comptime_interpretor::Interpreter::for_comptime_tree(&package, budget)
        } else {
            comptime_interpretor::Interpreter::for_comptime(&package, budget)
        }
        .unwrap();
        let failure = vm
            .invoke(support::id(&package, "bad_computed"), vec![])
            .unwrap_err();
        assert_eq!(failure.kind, comptime_interpretor::ErrorKind::Type);
        assert_eq!(
            support::calls(&package, &vm)
                .iter()
                .filter(|name| *name == "Selected")
                .count(),
            1,
            "tree={tree}"
        );
    }
}

#[test]
fn explicit_symbol_codes_are_reflected_without_inventing_discriminants() {
    let package = compile(
        "use meta.builtin.{Symbol, Type};
        enum Message {
            .base_type Symbol,
            .discrete_tag true,
            ready = .wire_ready,
            waiting = .wire_waiting,
        }
        enum Ordinary { ready, waiting }
        pure comptime fn Identity<T> -> Type {T}
        comptime fn run() -> bool {
            let codes = Message.enum_symbol_values();
            let again = meta.enum_symbol_values(Message);
            codes.length() == 2 and codes[0] == .wire_ready
                and codes[1] == .wire_waiting and again[0] == codes[0]
        }
        comptime fn bad() -> meta.List<Symbol> { Ordinary.enum_symbol_values() }
        comptime fn hidden_type() -> meta.List<Symbol> { Identity<Message>.enum_symbol_values() }
        comptime fn non_enum() -> meta.List<Symbol> { bool.enum_symbol_values() }",
    )
    .unwrap();
    let mut vm = comptime_interpretor::Interpreter::for_comptime(
        &package,
        comptime_interpretor::Budget {
            steps: 2_000_000,
            ..Default::default()
        },
    )
    .unwrap();
    for name in ["run", "bad", "hidden_type", "non_enum", "run"] {
        let before = vm.bytecode_invocations();
        let result = vm.invoke(support::id(&package, name), vec![]);
        if name == "run" {
            assert_eq!(result.unwrap(), Value::Bool(true));
        } else {
            assert_eq!(
                result.unwrap_err().kind,
                comptime_interpretor::ErrorKind::Type
            );
        }
        assert!(vm.bytecode_invocations() > before);
    }
}

#[test]
fn fixed_encoding_reflection_keeps_wide_values_and_absent_base_identity() {
    let zeros = "0".repeat(128);
    let source = format!(
        "use meta.builtin.{{Integer, Symbol}};
        enum Wide {{ .width 129, .discrete_tag true, high:0b1{zeros}, }}
        enum Ordinary {{ item }}
        enum Symbolic {{ .base_type Symbol, .discrete_tag true, item = .wire, }}
        comptime fn run() -> bool {{
            let masks = Wide.enum_bit_masks();
            let values = meta.enum_bit_values(Wide);
            let offsets = Wide.enum_bit_offsets();
            let absent = Wide.enum_bit_base_type() match {{ null => true, _ => false }};
            Wide.enum_bit_width() == 129 and absent and masks.length() == 1
                and masks[0] == 0x1ffffffffffffffffffffffffffffffff
                and values[0] == 0x100000000000000000000000000000000
                and offsets.length() == 1 and offsets[0].length() == 0
        }}
        comptime fn bad_width() -> Integer {{ Ordinary.enum_bit_width() }}
        comptime fn bad_masks() -> meta.List<Integer> {{ Symbolic.enum_bit_masks() }}
        comptime fn bad_values() -> meta.List<Integer> {{ bool.enum_bit_values() }}"
    );
    let package = compile(&source).unwrap();
    let mut vm = comptime_interpretor::Interpreter::for_comptime(
        &package,
        comptime_interpretor::Budget {
            steps: 2_000_000,
            ..Default::default()
        },
    )
    .unwrap();
    for name in ["run", "bad_width", "bad_masks", "bad_values", "run"] {
        let before = vm.bytecode_invocations();
        let result = vm.invoke(support::id(&package, name), vec![]);
        if name == "run" {
            assert_eq!(result.unwrap(), Value::Bool(true));
        } else {
            assert_eq!(
                result.unwrap_err().kind,
                comptime_interpretor::ErrorKind::Type
            );
        }
        assert!(vm.bytecode_invocations() > before);
    }
}

#[test]
fn anonymous_record_reflection_and_callable_reflection_work_through_sysroot() {
    let source = r#"
        struct Plain { value: u32 }
        pure comptime fn Identity<T> -> Type { T }
        comptime fn schema(...properties: T) -> T where T { properties }
        const COUNT_VAL: u32 = 1;
        const SAMPLE_RECORD = schema { flag: true, count: COUNT_VAL };
        typealias SampleRecord = SAMPLE_RECORD'type;

        comptime fn generic_record_field_count() -> Integer
        where Ps, requires Type.predicates.is_record(Ps)
        {
            assumes Type.predicates.is_record(Ps);
            Ps.record_fields().length()
        }

        comptime fn run_records() -> bool {
            let names = SampleRecord.record_field_names();
            let types = meta.record_field_types(SampleRecord);
            let fields = SampleRecord.record_fields();
            let flag_ok = fields.get<Type>(.flag) match {
                value? => value == bool,
                null => false,
            };
            let count_ok = fields.get<Type>(.count) match {
                value? => value == u32,
                null => false,
            };
            names.length() == 2
                and names[0] == .flag
                and names[1] == .count
                and types.length() == 2
                and types[0] == bool
                and types[1] == u32
                and flag_ok
                and count_ok
                and generic_record_field_count<SampleRecord>() == 2
        }

        comptime fn bad_struct_as_record() -> meta.List<Symbol> {
            Plain.record_field_names()
        }

        comptime fn bad_opaque_record() -> meta.List<Type> {
            meta.record_field_types(Identity<SampleRecord>)
        }

        comptime fn run_callables() -> bool {
            let rt = (fn(u32) -> bool).reflect_callable();
            let ct = meta.reflect_callable(comptime fn(u32) -> bool);
            let un = (unsafe fn(u32) -> bool).reflect_callable();
            let dep = (fn(comptime T: Type, T) -> T).reflect_callable();

            not rt.is_comptime()
                and not rt.is_unsafe()
                and rt.Subject() == fn(u32) -> bool
                and rt.Callable() == fn(u32) -> bool
                and rt.Signature() == fn(u32) -> bool
                and ct.is_comptime()
                and not ct.is_unsafe()
                and ct.Signature() == fn(u32) -> bool
                and not un.is_comptime()
                and un.is_unsafe()
                and un.Signature() == fn(u32) -> bool
                and dep.Signature() == fn(comptime T: Type, T) -> T
        }

        comptime fn bad_non_callable() -> meta.CallableReflection {
            bool.reflect_callable()
        }

        comptime fn bad_opaque_callable() -> meta.CallableReflection {
            meta.reflect_callable(Identity<fn(u32) -> bool>)
        }
    "#;
    let package = sysroot::compile(source).unwrap();
    for reference in [false, true] {
        sysroot::with_comptime(&package, sysroot::COMPTIME_BUDGET, reference, |vm| {
            assert_eq!(
                vm.invoke(support::id(&package, "run_records"), vec![])
                    .unwrap(),
                Value::Bool(true),
                "reference={reference}"
            );
            assert_eq!(
                vm.invoke(support::id(&package, "run_callables"), vec![])
                    .unwrap(),
                Value::Bool(true),
                "reference={reference}"
            );
            for bad in [
                "bad_struct_as_record",
                "bad_opaque_record",
                "bad_non_callable",
                "bad_opaque_callable",
            ] {
                assert_eq!(
                    vm.invoke(support::id(&package, bad), vec![])
                        .unwrap_err()
                        .kind,
                    comptime_interpretor::ErrorKind::Type,
                    "{bad}: reference={reference}"
                );
            }
        });
    }
    let dump = package.to_string();
    assert!(dump.contains("(record-field-names "), "{dump}");
    assert!(dump.contains("(record-field-types "), "{dump}");
    assert!(dump.contains("(reflect-callable "), "{dump}");
}

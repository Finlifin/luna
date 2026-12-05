#[path = "../../elaboration/test_support/gradual.rs"]
#[allow(dead_code)]
mod gradual;
#[path = "../../elaboration/test_support/type_computations/mod.rs"]
#[allow(dead_code)]
mod type_computations;
use elaboration::ptc;

#[path = "support/primitive_bindings.rs"]
mod primitive_bindings;
use comptime_interpretor::{Interpreter, Value};
use luna::{
    frontend::Artifact,
    packages::{SourcePackage, compile_and_invoke_with_struct_builders},
};
use std::path::PathBuf;

static NEXT_FIXTURE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new(source: &str) -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "luna-builder-invocation-{}-{nonce}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        std::fs::write(
            path.join("lib.fl"),
            primitive_bindings::with_bool_binding(source),
        )
        .unwrap();
        Self(path)
    }
    fn builtin_entry(&self) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library/builtin/lib.fl")
    }
    fn packages(&self) -> Vec<SourcePackage> {
        vec![SourcePackage {
            resolution_id: 17,
            identity: 900,
            name: "input".into(),
            entry: self.0.join("lib.fl"),
        }]
    }
    fn invoke(
        &self,
        entry: &str,
        structural: &mut usize,
        steps: u64,
    ) -> Result<(Artifact, Value, elaboration::program::Protocols), String> {
        compile_and_invoke_with_struct_builders(
            &self.packages(),
            &[],
            17,
            None,
            &Default::default(),
            luna::protocols::type_constructors::Selectors {
                meta_list: Some("input.List"),
                ..Default::default()
            },
            None,
            &[],
            entry,
            structural,
            steps,
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
const PREFIX: &str = "
    typealias Type = .Type'builtin;
    pub pure comptime fn List<T> -> Type {List<T>}
    pure comptime fn Identity<T> -> Type {T}
    struct Original {flag:bool}
";

#[test]
fn inherent_builder_can_form_the_subject_of_a_trait_implementation() {
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        struct Factory {{}}
        impl Factory {{
            comptime fn Make() -> Type {{.build_struct'builtin(.Created, [.flag], [bool])}}
        }}
        typealias Created = Factory.Make();
        trait Read {{fn read(self) -> bool;}}
        impl Read for Created {{fn read(self) -> bool {{self.flag}}}}
        fn run() -> bool {{Created {{flag:true}}.as(Read).read()}}
        comptime fn ready() -> bool {{true}}"
    ));
    let (Artifact::Nir(package), _, _) = fixture.invoke("ready", &mut 100_000, 100_000).unwrap()
    else {
        panic!("expected NIR")
    };
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        package
            .structs
            .iter()
            .filter(|def| def.name == "Created")
            .count(),
        1
    );
}

#[test]
fn early_inherent_builder_cannot_ignore_a_competing_later_candidate() {
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        struct Factory {{}}
        impl Factory {{comptime fn Make() -> Type {{.build_struct'builtin(.First, [.flag], [bool])}}}}
        typealias Created = Factory.Make();
        trait Read {{fn read(self) -> bool;}}
        impl Read for Created {{fn read(self) -> bool {{self.flag}}}}
        impl Factory {{comptime fn Make() -> Type {{.build_struct'builtin(.Second, [.flag], [bool])}}}}
        comptime fn ready() -> bool {{true}}"
    ));
    let failure = fixture
        .invoke("ready", &mut 100_000, 100_000)
        .err()
        .unwrap();
    assert!(
        failure.contains("overlap") || failure.contains("coherence"),
        "{failure}"
    );
}

#[test]
fn early_inherent_selection_respects_receiver_and_trait_requirements() {
    let source = format!(
        "{PREFIX}
        trait Allowed {{}}
        struct Factory where T {{}}
        struct Conditional where T {{}}
        typealias Alias<T> = Conditional<T>;
        impl Factory<T> where T {{ comptime fn Make() -> Type {{ Original }} }}
        impl Alias<T> where T :- Allowed {{ comptime fn Make() -> Type {{ Original }} }}
        typealias Chosen = Factory<bool>.Make();
        trait Read {{ fn read(self) -> bool; }}
        impl Read for Chosen {{ fn read(self) -> bool {{ self.flag }} }}
        comptime fn ready() -> bool {{ true }}"
    );
    assert_eq!(
        Fixture::new(&source)
            .invoke("ready", &mut 100_000, 100_000)
            .unwrap()
            .1,
        Value::Bool(true)
    );
    let conditional = source.replace("= Factory<bool>.Make()", "= Conditional<bool>.Make()");
    let error = Fixture::new(&conditional)
        .invoke("ready", &mut 100_000, 100_000)
        .err()
        .expect("selected a conditional impl without Allowed evidence");
    assert!(
        error.contains("trait") || error.contains("applicab"),
        "{error}"
    );
}

#[test]
fn early_inherent_builder_retains_receiver_type_arguments() {
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        struct Factory where T {{}}
        impl Factory<T> where T {{
            comptime fn Make() -> Type {{.build_struct'builtin(.Created, [.flag], [T])}}
        }}
        typealias Created = Factory<bool>.Make();
        trait Read {{fn read(self) -> bool;}}
        impl Read for Created {{fn read(self) -> bool {{self.flag}}}}
        fn run() -> bool {{Created {{flag:true}}.as(Read).read()}}
        comptime fn ready() -> bool {{true}}"
    ));
    let (Artifact::Nir(package), _, _) = fixture.invoke("ready", &mut 100_000, 100_000).unwrap()
    else {
        panic!("expected NIR")
    };
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
    let generated = package
        .structs
        .iter()
        .find(|def| def.name == "Created")
        .unwrap();
    assert_eq!(
        generated.fields[0].1,
        nir::Term::Primitive(nir::Primitive::Bool)
    );
}

#[test]
fn builder_loop_retains_a_long_chain_of_generated_layouts() {
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        comptime fn Build() -> Type {{
            var current: Type = Original;
            var index = 0;
            while index < 256 {{
                current = .build_struct'builtin(.Layer, [.inner], [current]);
                index = index + 1;
            }}
            current
        }}"
    ));
    let (Artifact::Nir(package), Value::Type(mut ty), _) =
        fixture.invoke("Build", &mut 1_000_000, 1_000_000).unwrap()
    else {
        panic!("expected generated Type and NIR")
    };
    assert_eq!(package.structs.len(), 257);
    let mut vm = Interpreter::for_comptime(&package, Default::default()).unwrap();
    let mut visited = std::collections::BTreeSet::new();
    for _ in 0..256 {
        let nir::Term::Nominal { declaration, .. } = &ty else {
            panic!("nominal layer")
        };
        assert!(visited.insert(*declaration));
        let layout = vm.reflect_struct(&ty).unwrap();
        assert_eq!(layout.fields.len(), 1);
        assert_eq!(layout.fields[0].name, "inner");
        ty = layout.fields[0].ty.clone();
    }
    assert_eq!(vm.reflect_struct(&ty).unwrap().fields[0].name, "flag");
}

#[test]
fn package_driver_returns_generated_types_and_their_checked_world() {
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        comptime fn Build(.enabled:bool = true) -> Type {{
            let first = .build_struct'builtin(.First, [.wrapped], [Identity<Original>]);
            if enabled {{ .build_struct'builtin(.Second, [.nested], [first]) }} else {{ first }}
        }}
    "
    ));
    let mut structural = 1_000_000;
    let (Artifact::Nir(package), Value::Type(generated), protocols) =
        fixture.invoke("Build", &mut structural, 1_000_000).unwrap()
    else {
        panic!("expected checked NIR and Type")
    };
    assert!(structural < 1_000_000);
    assert!(protocols.meta_list.is_some());
    assert_eq!(package.structs.len(), 3);
    let nir::Term::Nominal { declaration, .. } = &generated else {
        panic!("nominal result")
    };
    assert_eq!(declaration.package, 900);
    let mut vm = Interpreter::for_comptime(&package, Default::default()).unwrap();
    let second = vm.reflect_struct(&generated).unwrap();
    assert_eq!(second.fields[0].name, "nested");
    let first = vm.reflect_struct(&second.fields[0].ty).unwrap();
    assert_eq!(first.fields[0].name, "wrapped");
    let nir::Term::NormalForm {
        head, arguments, ..
    } = &first.fields[0].ty
    else {
        panic!("Identity head must remain opaque")
    };
    assert!(
        package
            .normal_forms
            .iter()
            .any(|item| item.declaration == *head)
    );
    assert!(matches!(arguments.as_slice(), [nir::Term::Nominal { .. }]));
}

#[test]
fn package_driver_preserves_ordinary_results_and_reports_builder_failures() {
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        comptime fn ready() -> bool {{true}}
        fn runtime() -> bool {{true}}
        comptime fn Bad() -> Type {{.build_struct'builtin(.Bad, [.x, .x], [bool, bool])}}
        comptime fn Build() -> Type {{.build_struct'builtin(.Generated, [.flag], [bool])}}
    "
    ));
    let (Artifact::Nir(package), value, _) =
        fixture.invoke("ready", &mut 1_000_000, 1_000_000).unwrap()
    else {
        panic!()
    };
    assert_eq!(value, Value::Bool(true));
    assert_eq!(package.structs.len(), 1);
    for entry in ["missing", "runtime", "Bad"] {
        assert!(
            fixture.invoke(entry, &mut 1_000_000, 1_000_000).is_err(),
            "{entry}"
        );
    }
    assert!(
        fixture
            .invoke("Build", &mut 0, 1_000_000)
            .err()
            .unwrap()
            .contains("preparation")
    );
    assert!(
        fixture
            .invoke("Build", &mut 1_000_000, 0)
            .err()
            .unwrap()
            .contains("positive")
    );
    assert!(fixture.invoke("Build", &mut 1_000_000, 1).is_err());
    assert!(fixture.invoke("Build", &mut 1_000_000, 1_000_000).is_ok());
}

#[test]
fn builder_driver_preserves_dependency_types_preludes_and_primary_entry_identity() {
    let fixture = Fixture::new(&format!("{PREFIX}
        use dependency.Shared;
        comptime fn Build() -> Type {{
            if enabled() {{ .build_struct'builtin(.Generated, [.shared], [Shared]) }} else {{ Original }}
        }}
    "));
    let dependency = fixture.0.join("dep.fl");
    std::fs::write(
        &dependency,
        "
        typealias bool=.bool'builtin; pub struct Shared {flag:bool}
        pub comptime fn Build() -> .Type'builtin {Shared}
        pub mod prelude {pub pure comptime fn enabled()->bool {true}}
    ",
    )
    .unwrap();
    let mut packages = fixture.packages();
    packages.push(SourcePackage {
        resolution_id: 42,
        identity: 901,
        name: "dependency".into(),
        entry: dependency,
    });
    let dependencies = [resolve::DependencyEdge {
        requester: 17,
        alias: "dependency".into(),
        provider: 42,
    }];
    let (Artifact::Nir(package), Value::Type(generated), _) =
        compile_and_invoke_with_struct_builders(
            &packages,
            &dependencies,
            17,
            None,
            &Default::default(),
            luna::protocols::type_constructors::Selectors {
                meta_list: Some("input.List"),
                ..Default::default()
            },
            None,
            &[42],
            "Build",
            &mut 1_000_000,
            1_000_000,
        )
        .unwrap()
    else {
        panic!()
    };
    let nir::Term::Nominal { declaration, .. } = generated.clone() else {
        panic!()
    };
    assert_eq!(declaration.package, 900);
    let mut vm = Interpreter::for_comptime(&package, Default::default()).unwrap();
    let fields = vm.reflect_struct(&generated).unwrap().fields;
    assert_eq!(fields[0].name, "shared");
    let nir::Term::Nominal { declaration, .. } = fields[0].ty else {
        panic!()
    };
    assert_eq!(declaration.package, 901);
}

impl Fixture {
    fn invoke_meta(
        &self,
        entry: &str,
    ) -> Result<(Artifact, Value, elaboration::program::Protocols), String> {
        let mut packages = self.packages();
        packages.push(SourcePackage {
            resolution_id: 44,
            identity: 903,
            name: "attrs".into(),
            entry: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library/attrs/lib.fl"),
        });
        packages.push(SourcePackage {
            resolution_id: 42,
            identity: 901,
            name: "meta".into(),
            entry: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library/meta/lib.fl"),
        });
        packages.push(SourcePackage {
            resolution_id: 43,
            identity: 902,
            name: "builtin".into(),
            entry: self.builtin_entry(),
        });
        let conf = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library/language-items.conf"),
        )
        .expect("read language-items.conf");
        let mut comptime_intrinsics = Vec::new();
        let mut host_intrinsics = Vec::new();
        for line in conf.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim().to_string();
            if value.starts_with("std.") {
                continue;
            }
            if let Some(name) = key.strip_prefix("comptime-intrinsic.") {
                if let Some(op) = nir::intrinsics::Operation::from_name(name) {
                    comptime_intrinsics.push((op, value));
                }
            } else if let Some(name) = key.strip_prefix("host-intrinsic.")
                && let Some(op) = nir::intrinsics::Operation::from_name(name)
            {
                host_intrinsics.push((op, value));
            }
        }
        compile_and_invoke_with_struct_builders(
            &packages,
            &[
                resolve::DependencyEdge {
                    requester: 42,
                    alias: "attrs".into(),
                    provider: 44,
                },
                resolve::DependencyEdge {
                    requester: 43,
                    alias: "attrs".into(),
                    provider: 44,
                },
                resolve::DependencyEdge {
                    requester: 43,
                    alias: "meta".into(),
                    provider: 42,
                },
                resolve::DependencyEdge {
                    requester: 44,
                    alias: "builtin".into(),
                    provider: 43,
                },
                resolve::DependencyEdge {
                    requester: 44,
                    alias: "meta".into(),
                    provider: 42,
                },
                resolve::DependencyEdge {
                    requester: 17,
                    alias: "meta".into(),
                    provider: 42,
                },
                resolve::DependencyEdge {
                    requester: 42,
                    alias: "builtin".into(),
                    provider: 43,
                },
                resolve::DependencyEdge {
                    requester: 17,
                    alias: "builtin".into(),
                    provider: 43,
                },
            ],
            17,
            Some(43),
            &elaboration::program::Protocols {
                builtin_implementation_packages: [901, 902, 903].into(),
                ..Default::default()
            },
            luna::protocols::type_constructors::Selectors {
                comptime_intrinsics: &comptime_intrinsics,
                host_intrinsics: &host_intrinsics,
                clone: Some("builtin.protocols.resources.Clone"),
                copy: Some("builtin.protocols.resources.Copy"),
                default_trait: Some("builtin.protocols.traits.Default"),
                drop: Some("builtin.protocols.resources.Drop"),
                index: Some("builtin.protocols.ops.Index"),
                index_mut: Some("builtin.protocols.ops.IndexMut"),
                space_apply: Some("builtin.protocols.ops.SpaceApply"),
                comptime_index: Some("meta.ops_impl.ComptimeIndex"),
                iterator: Some("builtin.protocols.iterator.Iterator"),
                into_iterator: Some("builtin.protocols.iterator.IntoIterator"),
                variadic_collector: Some("builtin.protocols.ops.VariadicCollector"),
                try_variadic_collector: Some("builtin.protocols.ops.TryVariadicCollector"),
                extended_variadic_collector: Some(
                    "builtin.protocols.ops.ExtendedVariadicCollector",
                ),
                ordering: Some("builtin.numeric.comparison.Ord"),
                equality: Some("builtin.numeric.comparison.Eq"),
                comptime_ordering: Some("meta.numeric.ordering.ComptimeOrd"),
                comptime_equality: Some("meta.numeric.equality.ComptimeEq"),
                list_pattern: Some("builtin.protocols.patterns.ListPatternView"),
                comptime_list_pattern: Some("meta.data.patterns.ComptimeListPatternView"),
                stable_list_pattern: Some("builtin.protocols.patterns.StableListPatternView"),
                list_pattern_endless: Some("builtin.protocols.patterns.ListPatternViewEndless"),
                stable_list_pattern_endless: Some(
                    "builtin.protocols.patterns.StableListPatternViewEndless",
                ),
                range_full: Some("builtin.range.RangeFull"),
                range_from: Some("builtin.range.RangeFrom"),
                range_to: Some("builtin.range.RangeTo"),
                range_to_inclusive: Some("builtin.range.RangeToInclusive"),
                range: Some("builtin.range.Range"),
                range_inclusive: Some("builtin.range.RangeInclusive"),
                range_end: Some("builtin.protocols.patterns.RangeEnd"),
                range_pattern: Some("builtin.protocols.patterns.RangePatternView"),
                stable_range_pattern: Some("builtin.protocols.patterns.StableRangePatternView"),
                concat: Some("builtin.protocols.ops.Concat"),
                comptime_concat: Some("meta.ops_impl.ComptimeConcat"),
                concat_pattern: Some("builtin.protocols.patterns.ConcatPatternView"),
                stable_concat_pattern: Some("builtin.protocols.patterns.StableConcatPatternView"),
                map_pattern: Some("builtin.protocols.patterns.MapPatternView"),
                stable_map_pattern: Some("builtin.protocols.patterns.StableMapPatternView"),
                struct_pattern: Some("builtin.protocols.patterns.StructPatternView"),
                stable_struct_pattern: Some("builtin.protocols.patterns.StableStructPatternView"),
                type_pattern: Some("meta.patterns.TypePatternView"),
                literal_into: Some("builtin.protocols.conversion.LiteralInto"),
                implies: Some("builtin.protocols.ops.Implies"),
                comptime_implies: Some("meta.ops_impl.ComptimeImplies"),
                handle_error: Some("builtin.protocols.capabilities.errors.HandleError"),
                deref: Some("builtin.protocols.ops.Deref"),
                deref_mut: Some("builtin.protocols.ops.DerefMut"),
                reference: Some("builtin.protocols.ops.Reference"),
                implicit_passing: Some("builtin.protocols.implicit_passing.ImplicitPassing"),
                call_context: Some("builtin.protocols.implicit_passing.Context"),
                call_description: Some("builtin.protocols.implicit_passing.CallDescription"),
                source_span: Some("meta.ast_impl.span.SourceSpan"),
                arithmetic: [
                    Some("builtin.protocols.ops.Add"),
                    Some("builtin.protocols.ops.Sub"),
                    Some("builtin.protocols.ops.Mul"),
                    Some("builtin.protocols.ops.Div"),
                    Some("builtin.protocols.ops.Rem"),
                    Some("builtin.protocols.ops.Neg"),
                    Some("builtin.protocols.ops.Not"),
                ],
                compound_arithmetic: [
                    Some("builtin.protocols.ops.AddAssign"),
                    Some("builtin.protocols.ops.SubAssign"),
                    Some("builtin.protocols.ops.MulAssign"),
                    Some("builtin.protocols.ops.DivAssign"),
                    Some("builtin.protocols.ops.RemAssign"),
                ],
                comptime_compound_arithmetic: [
                    Some("meta.ops_impl.ComptimeAddAssign"),
                    Some("meta.ops_impl.ComptimeSubAssign"),
                    Some("meta.ops_impl.ComptimeMulAssign"),
                    Some("meta.ops_impl.ComptimeDivAssign"),
                    Some("meta.ops_impl.ComptimeRemAssign"),
                ],
                comptime_arithmetic: [
                    Some("meta.ops_impl.ComptimeAdd"),
                    Some("meta.ops_impl.ComptimeSub"),
                    Some("meta.ops_impl.ComptimeMul"),
                    Some("meta.ops_impl.ComptimeDiv"),
                    Some("meta.ops_impl.ComptimeRem"),
                    Some("meta.ops_impl.ComptimeNeg"),
                    Some("meta.ops_impl.ComptimeNot"),
                ],
                splice: Some("builtin.protocols.staging.Splice"),
                meta_list: Some("meta.List"),
                tuple: Some("builtin.types.tuple.Tuple"),
                array: Some("builtin.mem_impl.array.Array"),
                maybe_uninit_storage: Some("builtin.mem_impl.maybe_uninit.MaybeUninitStorage"),
                manually_drop_storage: Some("builtin.mem_impl.manually_drop.ManuallyDropStorage"),
                ..Default::default()
            },
            Some(nir::target::TargetData::new(64).unwrap()),
            &[43, 44, 42],
            entry,
            &mut 1_000_000,
            1_000_000,
        )
    }
}

#[test]
fn public_struct_builder_copies_reflected_fields_through_mutating_methods() {
    let fixture = Fixture::new(
        "
        struct Source {first:bool, second:bool}
        comptime fn run() -> bool {
            let names = meta.struct_field_names(Source);
            let types = meta.struct_field_types(Source);
            let count = names.length();
            var index = count - count;
            var builder = meta.StructBuilder.new(.name = .Columns);
            while index < count {
                builder.add_field(names[index], types[index]);
                index = index + 1;
            }
            let generated = builder.Build();
            let observed = meta.struct_field_names(generated);
            let fields = meta.struct_field_types(generated);
            observed.length() == 2 and observed[0] == .first and observed[1] == .second
                and fields[0] == bool and fields[1] == bool
        }
    ",
    );
    let (Artifact::Nir(package), value, _) = fixture.invoke_meta("run").unwrap() else {
        panic!()
    };
    assert_eq!(value, Value::Bool(true));
    let generated = package
        .structs
        .iter()
        .find(|item| item.name == "Columns")
        .unwrap();
    assert!(
        package
            .formed_nullary_nominals
            .contains(nir::NominalKind::Struct, generated.declaration)
    );
    assert_eq!(generated.declaration.package, 900);
    assert_eq!(generated.fields.len(), 2);
}

#[test]
fn public_struct_builder_handles_empty_defaults_and_rejects_duplicate_fields() {
    let fixture = Fixture::new(
        "
        comptime fn empty() -> bool {
            let first = meta.StructBuilder.new().Build();
            let second = meta.StructBuilder.new().Build();
            (meta.struct_field_names(first)).length() == 0
                and (meta.struct_field_types(second)).length() == 0 and not (first == second)
        }
        comptime fn duplicate() -> bool {
            var builder = meta.StructBuilder.new();
            builder.add_field(.flag, bool);
            builder.add_field(.flag, bool);
            builder.Build(); true
        }
        fn runtime() -> bool {true}
    ",
    );
    assert_eq!(fixture.invoke_meta("empty").unwrap().1, Value::Bool(true));
    assert!(fixture.invoke_meta("duplicate").is_err());
    assert!(fixture.invoke_meta("runtime").is_err());
}

#[test]
fn public_struct_builder_cannot_escape_into_a_runtime_interface() {
    for source in [
        "fn bad() -> meta.StructBuilder {meta.StructBuilder.new()}",
        "fn bad(value: meta.StructBuilder) -> meta.StructBuilder {value}",
    ] {
        let fixture = Fixture::new(source);
        let error = fixture.invoke_meta("bad").err().unwrap();
        assert!(error.contains("elaboration failed"), "{error}");
    }
}

#[test]
fn package_cli_invokes_public_builders_with_observed_inputs() {
    let fixture = Fixture::new(
        "
        comptime fn run() -> bool {
            var builder = meta.StructBuilder.new(.name = .Visible);
            builder.add_field(.flag, bool);
            let generated = builder.Build();
            meta.struct_field_names(generated)[0] == .flag
                and meta.struct_field_types(generated)[0] == bool
        }
    ",
    );
    let conf = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library/language-items.conf"),
    )
    .expect("read language-items.conf");
    let mut cli_items = Vec::new();
    for line in conf.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if key == "version"
            || value.starts_with("std.")
            || matches!(
                key,
                "clone-protocol"
                    | "default-protocol"
                    | "handle-error-protocol"
                    | "iterator-protocol"
                    | "into-iterator-protocol"
                    | "variadic-collector-protocol"
                    | "try-variadic-collector-protocol"
                    | "extended-variadic-collector-protocol"
                    | "comptime-ord-protocol"
                    | "comptime-eq-protocol"
                    | "map-pattern-protocol"
                    | "stable-map-pattern-protocol"
                    | "struct-pattern-protocol"
                    | "stable-struct-pattern-protocol"
                    | "type-pattern-protocol"
                    | "array-type"
                    | "maybe-uninit-storage-type"
                    | "manually-drop-storage-type"
            )
        {
            continue;
        }
        if let Some(name) = key.strip_prefix("comptime-intrinsic.") {
            cli_items.push("--comptime-intrinsic".to_owned());
            cli_items.push(format!("{name}={value}"));
        } else if !key.starts_with("host-intrinsic.") {
            cli_items.push(format!("--{key}"));
            cli_items.push(value.to_owned());
        }
    }
    let builtin_cli = fixture.0.join("builtin_cli.fl");
    std::fs::write(
        &builtin_cli,
        concat!(
            "mod primitives {\n",
            include_str!("../../../library/builtin/primitives.fl"),
            "\n}\nmod bindings {\n",
            include_str!("../../../library/builtin/bindings.fl"),
            "\n}\nmod implicit_bindings {\n",
            include_str!("../../../library/builtin/implicit_bindings.fl"),
            "\n}\nmod numeric {\npub mod comparison {\n",
            include_str!("../../../library/builtin/numeric/comparison.fl"),
            "\n}\n}\n",
            "mod text_impl {\npub mod bytes {\n",
            include_str!("../../../library/builtin/text_impl/bytes.fl"),
            "\n}\n}\n",
            "mod types {\npub mod tuple {\n",
            include_str!("../../../library/builtin/types/tuple.fl"),
            "\n}\n}\n",
            "mod mem_impl {\npub mod raw {\n",
            "use ..primitives.usize;\n",
            "pub fn checked_add_usize(a: usize, b: usize) -> ?usize { null }\n",
            "}\n}\n",
            "mod range {\n",
            include_str!("../../../library/builtin/range.fl"),
            "\n}\n",
            "mod protocols {\n",
            "pub mod conversion {\n",
            include_str!("../../../library/builtin/protocols/conversion.fl"),
            "\n}\npub mod ops {\n",
            include_str!("../../../library/builtin/protocols/ops.fl"),
            "\n}\npub mod resources {\n",
            include_str!("../../../library/builtin/protocols/resources.fl"),
            "\n}\npub mod staging {\n",
            include_str!("../../../library/builtin/protocols/staging.fl"),
            "\n}\npub mod patterns {\n",
            include_str!("../../../library/builtin/protocols/patterns.fl"),
            "\n}\npub mod implicit_passing {\n",
            include_str!("../../../library/builtin/protocols/implicit_passing.fl"),
            "\n}\npub mod iterator {\n",
            include_str!("../../../library/builtin/protocols/iterator.fl"),
            "\n}\npub mod formatting {\n",
            "pub mod debug {\n",
            "use protocols.formatting.writer.ByteWriter;\n",
            "use primitives.void;\n",
            "pub trait Debug {\n",
            "    fn write_debug(*self, output: *W) -> !W.as(ByteWriter).Err void where W :- ByteWriter;\n",
            "}\n}\n",
            "pub mod writer {\n",
            "use bindings.{str_byte, str_byte_length}\n",
            "use primitives.{str, u64, u8, void}\n",
            "pub trait ByteWriter {\n",
            "    assoc Err: Type;\n",
            "    fn write_byte(*self, byte: u8) -> !Err void;\n",
            "    fn write_str(*self, s: str) -> !Err void {\n",
            "        let len = str_byte_length(s);\n",
            "        var i: u64 = 0;\n",
            "        while i < len {\n",
            "            let b = str_byte(s, i) match { v? => v, null => 0 };\n",
            "            self.write_byte(b)!;\n",
            "            i = i + 1;\n",
            "        }\n",
            "    }\n",
            "}\n}\npub mod options {\n",
            include_str!("../../../library/builtin/protocols/formatting/options.fl"),
            "\n}\n}\n}\n",
            "use numeric.comparison;\n",
            "use protocols.formatting.{options as formatting_options, writer};\n",
            "use protocols.{implicit_passing, ops, patterns, resources, staging};\n",
            "pub use comparison.{Eq, Ord, Order, TotalFloat, TotalOrd};\n",
            "pub use implicit_passing.{CallDescription, Context, ImplicitPassing};\n",
            "pub use ops.{Add, AddAssign, Concat, Deref, DerefMut, Div, DivAssign, ExtendedVariadicCollector, Implies, Index, IndexMut, Mul, MulAssign, Neg, Not, Reference, Rem, RemAssign, SpaceApply, Sub, SubAssign, TryVariadicCollector, VariadicCollector};\n",
            "pub use patterns.{ConcatPatternView, ListPatternView, ListPatternViewEndless, MapPatternView, RangeEnd, RangePatternView, StableConcatPatternView, StableListPatternView, StableListPatternViewEndless, StableMapPatternView, StableRangePatternView, StableStructPatternView, StructPatternView};\n",
            "pub use primitives.{Any, BitVec, Continuation, Float, Integer, NoReturn, Symbol, Type, bf16, bool, char, f16, f32, f64, i128, i16, i32, i64, i8, isize, str, u128, u16, u32, u64, u8, usize, void};\n",
            "pub use range.{Bound, Range, RangeBounds, RangeFrom, RangeFull, RangeInclusive, RangeTo, RangeToInclusive};\n",
            "pub use resources.{Clone, Copy, Drop, Once};\n",
            "pub use staging.{Splice, splice_auto};\n",
            "pub use text_impl.bytes.TextBytes;\n",
            "pub use types.tuple.Tuple;\n",
            "pub enum InfallibleErr {}\n",
            "pub enum ConversionErr { Overflow, Underflow, OutOfRange, InvalidFormat }\n",
            "pub mod compiler { pub use bindings.{bounded_stack_bytes, compile_error, emit_diagnostic, integer_to_i128, integer_to_i16, integer_to_i32, integer_to_i64, integer_to_i8, integer_to_isize, integer_to_u128, integer_to_u16, integer_to_u32, integer_to_u64, integer_to_u8, integer_to_usize, isize_representation, str_byte, str_byte_comptime, str_byte_length, str_byte_length_comptime, str_slice, str_slice_comptime, symbol_byte, symbol_byte_length, try_i128_to_i16, try_i128_to_i32, try_i128_to_i64, try_i128_to_i8, try_i128_to_isize, try_i128_to_u128, try_i128_to_u16, try_i128_to_u32, try_i128_to_u64, try_i128_to_u8, try_i128_to_usize, try_i16_to_i128, try_i16_to_i32, try_i16_to_i64, try_i16_to_i8, try_i16_to_isize, try_i16_to_u128, try_i16_to_u16, try_i16_to_u32, try_i16_to_u64, try_i16_to_u8, try_i16_to_usize, try_i32_to_i128, try_i32_to_i16, try_i32_to_i64, try_i32_to_i8, try_i32_to_isize, try_i32_to_u128, try_i32_to_u16, try_i32_to_u32, try_i32_to_u64, try_i32_to_u8, try_i32_to_usize, try_i64_to_i128, try_i64_to_i16, try_i64_to_i32, try_i64_to_i8, try_i64_to_isize, try_i64_to_u128, try_i64_to_u16, try_i64_to_u32, try_i64_to_u64, try_i64_to_u8, try_i64_to_usize, try_i8_to_i128, try_i8_to_i16, try_i8_to_i32, try_i8_to_i64, try_i8_to_isize, try_i8_to_u128, try_i8_to_u16, try_i8_to_u32, try_i8_to_u64, try_i8_to_u8, try_i8_to_usize, try_isize_to_i128, try_isize_to_i16, try_isize_to_i32, try_isize_to_i64, try_isize_to_i8, try_isize_to_u128, try_isize_to_u16, try_isize_to_u32, try_isize_to_u64, try_isize_to_u8, try_isize_to_usize, try_u128_to_i128, try_u128_to_i16, try_u128_to_i32, try_u128_to_i64, try_u128_to_i8, try_u128_to_isize, try_u128_to_u16, try_u128_to_u32, try_u128_to_u64, try_u128_to_u8, try_u128_to_usize, try_u16_to_i128, try_u16_to_i16, try_u16_to_i32, try_u16_to_i64, try_u16_to_i8, try_u16_to_isize, try_u16_to_u128, try_u16_to_u32, try_u16_to_u64, try_u16_to_u8, try_u16_to_usize, try_u32_to_char, try_u32_to_char_comptime, try_u32_to_i128, try_u32_to_i16, try_u32_to_i32, try_u32_to_i64, try_u32_to_i8, try_u32_to_isize, try_u32_to_u128, try_u32_to_u16, try_u32_to_u64, try_u32_to_u8, try_u32_to_usize, try_u64_to_i128, try_u64_to_i16, try_u64_to_i32, try_u64_to_i64, try_u64_to_i8, try_u64_to_isize, try_u64_to_u128, try_u64_to_u16, try_u64_to_u32, try_u64_to_u8, try_u64_to_usize, try_u8_to_i128, try_u8_to_i16, try_u8_to_i32, try_u8_to_i64, try_u8_to_i8, try_u8_to_isize, try_u8_to_u128, try_u8_to_u16, try_u8_to_u32, try_u8_to_u64, try_u8_to_usize, try_usize_to_i128, try_usize_to_i16, try_usize_to_i32, try_usize_to_i64, try_usize_to_i8, try_usize_to_isize, try_usize_to_u128, try_usize_to_u16, try_usize_to_u32, try_usize_to_u64, try_usize_to_u8, tuple_elem, tuple_len, usize_representation}; }\n",
            "pub mod convert { pub use ConversionErr; pub use InfallibleErr; }\n",
            "pub mod fmt {\n",
            "    pub use formatting_options.FormatOptions;\n",
            "    pub use writer.ByteWriter;\n",
            "    pub mod options { pub use formatting_options.{FormatOptions, PadCounts, compute_pad_counts, count_str_chars, default_format_options, is_ascii_ws, parse_comptime_int_options, parse_debug_options, parse_float_options, parse_int_options, parse_plain_options, parse_text_options, scan_braced_field, validate_property_list, write_char_repeat, write_char_utf8, write_padded_str, write_padded_str_truncated}; }\n",
            "}\n",
            "pub mod prelude {\n",
            "    pub use comparison.{Eq, Ord, Order, TotalFloat, TotalOrd};\n",
            "    pub use implicit_passing.{CallDescription, Context, ImplicitPassing};\n",
            "    pub use ops.{Add, AddAssign, Concat, Deref, DerefMut, Div, DivAssign, ExtendedVariadicCollector, Implies, Index, IndexMut, Mul, MulAssign, Neg, Not, Reference, Rem, RemAssign, SpaceApply, Sub, SubAssign, TryVariadicCollector, VariadicCollector};\n",
            "    pub use patterns.{ConcatPatternView, ListPatternView, ListPatternViewEndless, MapPatternView, RangeEnd, RangePatternView, StableConcatPatternView, StableListPatternView, StableListPatternViewEndless, StableMapPatternView, StableRangePatternView, StableStructPatternView, StructPatternView};\n",
            "    pub use primitives.{Any, BitVec, Continuation, Float, Integer, NoReturn, Symbol, Type, bf16, bool, char, f16, f32, f64, i128, i16, i32, i64, i8, isize, str, u128, u16, u32, u64, u8, usize, void};\n",
            "    pub use range.{Bound, Range, RangeBounds, RangeFrom, RangeFull, RangeInclusive, RangeTo, RangeToInclusive};\n",
            "    pub use resources.{Clone, Copy, Drop, Once};\n",
            "    pub use staging.{Splice, splice_auto};\n",
            "    pub use text_impl.bytes.TextBytes;\n",
            "    pub use types.tuple.Tuple;\n",
            "}\n",
        ),
    )
    .unwrap();
    let meta = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library/meta/lib.fl");
    for observed in [false, true] {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_luna"));
        command
            .args(["--packages-v1", "--package", "17", "900", "app"])
            .arg(fixture.0.join("lib.fl"))
            .args([
                "--builtin-impl-package",
                "42",
                "--builtin-impl-package",
                "43",
                "--builtin-impl-package",
                "44",
            ])
            .args(["--package", "42", "901", "meta"])
            .arg(&meta)
            .args(["--package", "43", "902", "builtin"])
            .arg(&builtin_cli)
            .args(["--builtin", "43"])
            .args(["--dependency", "42", "builtin", "43"])
            .args(["--dependency", "43", "meta", "42"])
            .args(["--dependency", "43", "attrs", "44"])
            .args(["--package", "44", "903", "attrs"])
            .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library/attrs/lib.fl"))
            .args(["--dependency", "42", "attrs", "44"])
            .args(["--dependency", "44", "builtin", "43"])
            .args(["--dependency", "44", "meta", "42"])
            .args(&cli_items)
            .args([
                "--dependency",
                "17",
                "meta",
                "42",
                "--primary",
                "17",
                "--build-target",
                "x86_64",
                "linux",
                "64",
                "--invoke-comptime",
                "run",
            ]);
        if observed {
            command.arg("--with-inputs");
        }
        let result = command.output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let stdout = String::from_utf8(result.stdout).unwrap();
        if observed {
            assert!(stdout.contains("(result (bool true))"), "{stdout}");
            assert!(
                stdout.contains("(source (resolution-id 42) (identity 901)"),
                "{stdout}"
            );
            assert!(stdout.contains("pub struct StructBuilder"), "{stdout}");
        } else {
            assert_eq!(stdout.trim(), "(bool true)");
        }
    }
}

#[test]
fn isolated_library_cli_executes_builders_and_preserves_source_output_protection() {
    let fixture = Fixture::new(&format!(
        "mod meta {{ {} }}
        comptime fn Generate() -> bool {{
            let generated = meta.StructBuilder.new().Build();
            (meta.struct_field_types(generated)).length() == 0
        }}",
        include!("support/meta_source.rs")
    ));
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_luna"))
        .args(["--packages-v1", "--package", "0", "0", "input"])
        .arg(fixture.0.join("lib.fl"))
        .args(["--primary", "0", "--builtin-impl-package", "0"])
        .args([
            "--meta-list-type",
            "input.meta.List",
            "--invoke-comptime",
            "Generate",
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&result.stdout).trim(),
        "(bool true)"
    );
    let source = fixture.0.join("lib.fl");
    let before = std::fs::read(&source).unwrap();
    let rejected = std::process::Command::new(env!("CARGO_BIN_EXE_luna"))
        .args(["--packages-v1", "--package", "0", "0", "input"])
        .arg(&source)
        .args(["--primary", "0", "--builtin-impl-package", "0"])
        .args([
            "--meta-list-type",
            "input.meta.List",
            "--invoke-comptime",
            "Generate",
            "-o",
        ])
        .arg(&source)
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert_eq!(std::fs::read(&source).unwrap(), before);
}

#[test]
fn sysroot_cli_installs_builder_service_after_loading_meta_bindings() {
    let fixture = Fixture::new(
        "
        comptime fn run() -> bool {
            var builder = meta.StructBuilder.new();
            builder.add_field(.flag, bool);
            meta.struct_field_types(builder.Build())[0] == bool
        }
    ",
    );
    let root = fixture.0.join("library");
    for name in ["builtin", "std", "meta", "build", "attrs", "verification"] {
        std::fs::create_dir_all(root.join(name)).unwrap();
    }
    std::fs::write(root.join("builtin/lib.fl"), "pub mod prelude {}").unwrap();
    std::fs::write(root.join("std/lib.fl"), "pub mod prelude {}").unwrap();
    std::fs::write(root.join("build/lib.fl"), "pub mod prelude {}").unwrap();
    std::fs::write(root.join("attrs/lib.fl"), "pub mod prelude {}").unwrap();
    std::fs::write(root.join("verification/lib.fl"), "pub mod prelude {}").unwrap();
    std::fs::write(root.join("meta/lib.fl"), include!("support/meta_source.rs")).unwrap();
    std::fs::write(
        root.join("language-items.conf"),
        "version = 1\nmeta-list-type = meta.List\n",
    )
    .unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_luna"))
        .arg(fixture.0.join("lib.fl"))
        .arg("--sysroot")
        .arg(&root)
        .args(["--invoke-comptime", "run"])
        .output()
        .unwrap();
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
fn unexecuted_builder_paths_do_not_fork_hir_or_spend_structural_budget() {
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        comptime fn ready(.build:bool = false) -> bool {{
            if build {{ .build_struct'builtin(.Skipped, [.flag], [bool]); }}
            true
        }}
    "
    ));
    let mut structural = 0;
    let (Artifact::Nir(package), value, _) =
        fixture.invoke("ready", &mut structural, 1_000_000).unwrap()
    else {
        panic!()
    };
    assert_eq!(value, Value::Bool(true));
    assert_eq!(structural, 0);
    assert_eq!(package.structs.len(), 1);
    let mut structural = 12345;
    assert_eq!(
        fixture
            .invoke("ready", &mut structural, 1_000_000)
            .unwrap()
            .1,
        Value::Bool(true)
    );
    assert_eq!(structural, 12345);
}

#[test]
fn invocation_keeps_source_bindings_without_runtime_resource_permissions() {
    let fixture = Fixture::new(&format!(
        "{PREFIX} trait Duplicate {{}} comptime fn ready()->bool {{true}}"
    ));
    for copy in ["input.Duplicate", "input.Missing"] {
        let mut structural = 12345;
        let result = compile_and_invoke_with_struct_builders(
            &fixture.packages(),
            &[],
            17,
            None,
            &Default::default(),
            luna::protocols::type_constructors::Selectors {
                meta_list: Some("input.List"),
                copy: Some(copy),
                ..Default::default()
            },
            None,
            &[],
            "ready",
            &mut structural,
            1_000_000,
        );
        if copy == "input.Duplicate" {
            assert_eq!(result.unwrap().1, Value::Bool(true));
        } else {
            let error = result.err().unwrap();
            assert!(
                error.contains("Copy protocol selector is missing or ambiguous"),
                "{error}"
            );
        }
        assert_eq!(structural, 12345);
    }
}

#[test]
fn type_computation_session_shares_generated_catalog_and_never_replays_publication() {
    use elaboration::{InferenceContext, InferenceTerm};
    use type_computations::{Input, Session, State};
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        comptime fn ready() -> bool {{true}}
        comptime fn Generate() -> Type {{.build_struct'builtin(.Generated, [.flag], [bool])}}
        comptime fn Wrap(ty:Type) -> Type {{.build_struct'builtin(.Wrapped, [.inner], [ty])}}
        comptime fn Field(ty:Type) -> Type {{.struct_field_types'builtin(ty)[0]}}
        "
    ));
    let (Artifact::Nir(package), _, _) = fixture.invoke("ready", &mut 100_000, 100_000).unwrap()
    else {
        panic!("expected NIR")
    };
    let entry = |name: &str| {
        package
            .functions
            .iter()
            .find(|f| f.name == name)
            .unwrap()
            .declaration
    };
    let arena = hir::HirArena::new();
    let publisher = elaboration::definitions::StructPublisher::new(
        &arena,
        hir::Package::new(),
        0,
        std::collections::BTreeMap::from([(0, 901)]),
        Default::default(),
        None,
        100_000,
    )
    .unwrap();
    let host = |request: &comptime_interpretor::StructBuildRequest, steps: &mut u64| {
        publisher.prepare(request, steps)
    };
    let mut context = InferenceContext::default();
    let mut session =
        Session::new_with_struct_builder(&package, &context, Default::default(), &host).unwrap();
    let first = session
        .enqueue(&mut context, entry("Generate"), vec![])
        .unwrap();
    let second = session
        .enqueue(
            &mut context,
            entry("Wrap"),
            vec![Input {
                ty: InferenceTerm::Stable(nir::Term::Primitive(nir::Primitive::Type)),
                value: InferenceTerm::Meta(first),
            }],
        )
        .unwrap();
    assert!(matches!(
        session.resume(&mut context, second).unwrap(),
        State::Waiting(_)
    ));
    assert_eq!(publisher.published_definition_count(), 0);
    let first_ty = match session.resume(&mut context, first).unwrap() {
        State::Complete(ty) => ty.clone(),
        state => panic!("first generation failed: {state}"),
    };
    assert_eq!(publisher.published_definition_count(), 1);
    let second_ty = match session.resume(&mut context, second).unwrap() {
        State::Complete(ty) => ty.clone(),
        state => panic!("dependent generation failed: {state}"),
    };
    assert_ne!(first_ty, second_ty);
    assert_eq!(publisher.published_definition_count(), 2);
    let fuel = session.remaining_steps();
    assert_eq!(
        session.resume(&mut context, first).unwrap(),
        &State::Complete(first_ty.clone())
    );
    assert_eq!(
        session.resume(&mut context, second).unwrap(),
        &State::Complete(second_ty)
    );
    assert_eq!(session.remaining_steps(), fuel);
    assert_eq!(publisher.published_definition_count(), 2);
    let reflected = session
        .enqueue(
            &mut context,
            entry("Field"),
            vec![Input {
                ty: InferenceTerm::Stable(nir::Term::Primitive(nir::Primitive::Type)),
                value: InferenceTerm::Meta(second),
            }],
        )
        .unwrap();
    assert_eq!(
        session.resume(&mut context, reflected).unwrap(),
        &State::Complete(first_ty)
    );
}

#[test]
fn failed_type_computation_does_not_replay_builder_or_poison_independent_calls() {
    use elaboration::{InferenceContext, InferenceTerm};
    use type_computations::{Input, Session, State};
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        comptime fn ready() -> bool {{true}}
        comptime fn Generate() -> Type {{.build_struct'builtin(.Generated, [.flag], [bool])}}
        comptime fn Wrap(ty:Type) -> Type {{.build_struct'builtin(.Wrapped, [.inner], [ty])}}
        "
    ));
    let (Artifact::Nir(package), _, _) = fixture.invoke("ready", &mut 100_000, 100_000).unwrap()
    else {
        panic!("expected NIR")
    };
    let entry = |name: &str| {
        package
            .functions
            .iter()
            .find(|f| f.name == name)
            .unwrap()
            .declaration
    };
    let arena = hir::HirArena::new();
    let publisher = elaboration::definitions::StructPublisher::new(
        &arena,
        hir::Package::new(),
        0,
        std::collections::BTreeMap::from([(0, 901)]),
        Default::default(),
        None,
        100_000,
    )
    .unwrap();
    let attempts = std::cell::Cell::new(0);
    let host = |request: &comptime_interpretor::StructBuildRequest, steps: &mut u64| {
        attempts.set(attempts.get() + 1);
        let mut prepared = publisher.prepare(request, steps)?;
        if attempts.get() == 1 {
            // Fail at the commit boundary, after VM admission. Both catalogs
            // must discard this candidate, and the failed waiter is terminal.
            prepared.commit = Box::new(|| {
                Err(comptime_interpretor::Error {
                    kind: comptime_interpretor::ErrorKind::InvalidCallPlan,
                    source: None,
                })
            });
        }
        Ok(prepared)
    };
    let mut context = InferenceContext::default();
    let mut session =
        Session::new_with_struct_builder(&package, &context, Default::default(), &host).unwrap();
    let first = session
        .enqueue(&mut context, entry("Generate"), vec![])
        .unwrap();
    assert!(matches!(
        session.resume(&mut context, first).unwrap(),
        State::Failed(_)
    ));
    assert_eq!(publisher.published_definition_count(), 0);
    let fuel = session.remaining_steps();
    assert!(matches!(
        session.resume(&mut context, first).unwrap(),
        State::Failed(_)
    ));
    assert_eq!(session.remaining_steps(), fuel);
    assert_eq!(attempts.get(), 1);
    let dependent = session
        .enqueue(
            &mut context,
            entry("Wrap"),
            vec![Input {
                ty: InferenceTerm::Stable(nir::Term::Primitive(nir::Primitive::Type)),
                value: InferenceTerm::Meta(first),
            }],
        )
        .unwrap();
    assert!(
        matches!(session.resume(&mut context, dependent).unwrap(), State::Failed(type_computations::Error::DependencyFailed(id)) if *id == first)
    );
    assert_eq!(attempts.get(), 1);
    let repaired = session
        .enqueue(&mut context, entry("Generate"), vec![])
        .unwrap();
    assert!(matches!(
        session.resume(&mut context, repaired).unwrap(),
        State::Complete(_)
    ));
    assert_eq!(attempts.get(), 2);
    assert_eq!(publisher.published_definition_count(), 1);
}

#[test]
fn checked_snapshot_publisher_generates_from_source_types_without_reelaboration() {
    use type_computations::{Session, State};
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        comptime fn ready() -> bool {{true}}
        comptime fn Generate() -> Type {{
            let first = .build_struct'builtin(.First, [.source], [Identity<Original>]);
            let second = .build_struct'builtin(.Second, [.nested], [first]);
            .struct_field_types'builtin(second)[0]
        }}"
    ));
    let (Artifact::Nir(package), _, _) = fixture.invoke("ready", &mut 100_000, 100_000).unwrap()
    else {
        panic!("expected NIR")
    };
    let entry = package
        .functions
        .iter()
        .find(|f| f.name == "Generate")
        .unwrap()
        .declaration;
    let publisher = elaboration::definitions::CheckedStructPublisher::new(&package);
    // This fixture reserves a separate declaration namespace explicitly. The
    // production caller must reserve identities from its full source world.
    let next = std::cell::Cell::new(0);
    let host = |request: &comptime_interpretor::StructBuildRequest, steps: &mut u64| {
        let local = next.get();
        next.set(local + 1);
        publisher.prepare(
            nir::DeclarationId {
                package: 901,
                local,
            },
            request,
            steps,
        )
    };
    let mut context = elaboration::InferenceContext::default();
    let mut session =
        Session::new_with_struct_builder(&package, &context, Default::default(), &host).unwrap();
    let result = session.enqueue(&mut context, entry, vec![]).unwrap();
    assert_eq!(
        session.resume(&mut context, result).unwrap(),
        &State::Complete(nir::Term::Nominal {
            declaration: nir::DeclarationId {
                package: 901,
                local: 0
            },
            arguments: vec![],
        })
    );
    assert_eq!(publisher.published_definition_count(), 2);
    assert_eq!(next.get(), 2);
    drop(session);
    let definitions = publisher.into_definitions();
    assert!(matches!(
        definitions[0][0].fields[0].1,
        nir::Term::NormalForm { .. }
    ));
    assert_eq!(
        definitions[1][0].fields[0].1,
        nir::Term::Nominal {
            declaration: definitions[0][0].declaration,
            arguments: vec![],
        }
    );
    assert_eq!(package.structs.len(), 1);
}

#[test]
fn required_builder_type_alias_can_be_constructed_and_extended_by_explicit_invocation() {
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        comptime fn Make() -> Type {{.build_struct'builtin(.Built, [.flag], [bool])}}
        typealias Built = Make();
        fn run() -> bool {{let value = Built {{flag:true}}; value.flag}}
        comptime fn More() -> Type {{.build_struct'builtin(.Outer, [.nested], [Built])}}"
    ));
    let (Artifact::Nir(package), Value::Type(outer), _) =
        fixture.invoke("More", &mut 100_000, 100_000).unwrap()
    else {
        panic!("expected generated Type and NIR")
    };
    assert_eq!(package.structs.len(), 3);
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
    let built = package
        .structs
        .iter()
        .find(|def| def.name == "Built")
        .unwrap();
    let mut vm = Interpreter::for_comptime(&package, Default::default()).unwrap();
    assert_eq!(
        vm.reflect_struct(&outer).unwrap().fields[0].ty,
        nir::Term::Nominal {
            declaration: built.declaration,
            arguments: vec![]
        }
    );
    let ids: std::collections::BTreeSet<_> =
        package.structs.iter().map(|def| def.declaration).collect();
    assert_eq!(ids.len(), 3);
    assert!(
        ids.iter()
            .all(|id| id.local < package.definition_identity_cursor)
    );
    assert!(package.to_string().contains("(definition-identity-cursor "));
}

#[test]
fn required_builder_constants_and_chained_aliases_keep_distinct_identities() {
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        comptime fn Make() -> Type {{.build_struct'builtin(.Built, [.flag], [bool])}}
        const FIRST = Make();
        typealias First = FIRST;
        typealias Second = Make();
        comptime fn Wrap(ty:Type) -> Type {{.build_struct'builtin(.Wrapped, [.item], [ty])}}
        typealias Wrapped = Wrap(First);
        comptime fn ready() -> bool {{true}}
        fn run() -> bool {{
            var value = Wrapped {{item: First {{flag:false}}}};
            value.item.flag = true;
            value.item.flag
        }}"
    ));
    let (Artifact::Nir(package), _, _) = fixture.invoke("ready", &mut 100_000, 100_000).unwrap()
    else {
        panic!("expected NIR")
    };
    assert_eq!(package.structs.len(), 4);
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
    let definitions: Vec<_> = package
        .structs
        .iter()
        .filter(|def| def.name == "Built")
        .collect();
    assert_eq!(definitions.len(), 2);
    assert_ne!(definitions[0].declaration, definitions[1].declaration);
}

#[test]
fn required_builder_field_errors_are_diagnostics_not_missing_owner_panics() {
    for body in ["Built {}", "Built {flag:'x'}", "Built {unknown:true}"] {
        let fixture = Fixture::new(&format!(
            "{PREFIX}
            comptime fn Make() -> Type {{.build_struct'builtin(.Built, [.flag], [bool])}}
            typealias Built = Make();
            fn bad() {{{body}}}
            comptime fn ready() -> bool {{true}}"
        ));
        let error = fixture
            .invoke("ready", &mut 100_000, 100_000)
            .err()
            .unwrap();
        assert!(
            error.contains("field") || error.contains("type mismatch"),
            "{error}"
        );
    }
}

#[test]
fn public_builder_can_define_a_type_alias_from_reflected_fields() {
    let fixture = Fixture::new(
        "typealias Type=.Type'builtin;
        struct Source {first:bool, second:bool}
        comptime fn Columns() -> Type {
            let names = meta.struct_field_names(Source);
            let types = meta.struct_field_types(Source);
            let count = names.length();
            var index = count - count;
            var builder = meta.StructBuilder.new(.name = .Columns);
            while index < count {
                builder.add_field(names[index], types[index]);
                index = index + 1;
            }
            builder.Build()
        }
        typealias Generated = Columns();
        trait ReadGenerated {fn first(self) -> bool;}
        impl ReadGenerated for Generated {fn first(self) -> bool {self.first}}
        comptime fn inspect() -> bool {
            let names=meta.struct_field_names(Generated);
            names.length()==2 and names[0]==.first and names[1]==.second
        }
        fn run() -> bool {let value=Generated {first:true,second:false};value.as(ReadGenerated).first()}",
    );
    let (Artifact::Nir(package), observed, _) = fixture.invoke_meta("inspect").unwrap() else {
        panic!("expected NIR")
    };
    assert_eq!(observed, Value::Bool(true));
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
    let generated: Vec<_> = package
        .structs
        .iter()
        .filter(|def| def.name == "Columns")
        .collect();
    assert_eq!(generated.len(), 1);
    assert_eq!(generated[0].declaration.package, 900);
}

#[test]
fn public_builder_operations_can_run_while_preparing_impl_subjects() {
    let bodies = [
        "meta.StructBuilder.new().Build()",
        "var builder = meta.StructBuilder.new(); builder.add_field(.flag, bool); builder.Build()",
        "let names = meta.struct_field_names(Source); Source",
        "let types = meta.struct_field_types(Source); Source",
        "var builder = meta.StructBuilder.new(); let names = meta.struct_field_names(Source); builder.add_field(names[0], bool); builder.Build()",
        "var builder = meta.StructBuilder.new(); let types = meta.struct_field_types(Source); builder.add_field(.flag, types[0]); builder.Build()",
    ];
    let mut failures = Vec::new();
    for body in bodies {
        let fixture = Fixture::new(&format!(
            "typealias Type = .Type'builtin;
            struct Source {{flag:bool}}
            comptime fn Generate() -> Type {{{body}}}
            typealias Generated = Generate();
            impl Generated {{fn ping(*self) -> bool {{true}}}}
            comptime fn inspect() -> bool {{true}}"
        ));
        if let Err(failure) = fixture.invoke_meta("inspect") {
            failures.push(format!("{body}: {failure}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn early_public_builder_reflects_nested_and_applied_source_types() {
    for source in ["Source", "Generic<Inner>"] {
        let fixture = Fixture::new(&format!(
            "typealias Type = .Type'builtin;
            struct Inner {{flag:bool}}
            struct Source {{inner:Inner}}
            struct Generic where T {{inner:T}}
            comptime fn Generate() -> Type {{
                let types = meta.struct_field_types({source});
                var builder = meta.StructBuilder.new();
                builder.add_field(.inner, types[0]);
                builder.Build()
            }}
            typealias Generated = Generate();
            impl Generated {{fn read(self) -> bool {{self.inner.flag}}}}
            fn run() -> bool {{Generated {{inner:Inner {{flag:true}}}}.read()}}
            comptime fn inspect() -> bool {{true}}"
        ));
        let (Artifact::Nir(package), _, _) = fixture
            .invoke_meta("inspect")
            .unwrap_or_else(|error| panic!("{source}: {error}"))
        else {
            panic!("expected NIR")
        };
        assert_eq!(
            luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
            Value::Bool(true)
        );
    }
}

#[test]
fn early_public_builder_reflects_computed_nominal_applications() {
    for (declaration, application, expected_calls) in [
        ("struct Source where T {inner:Inner}", "Source<ty>", 0),
        (
            "struct Source where T, value:T {inner:Inner}",
            "Source<ty, true>",
            0,
        ),
        (
            "struct Source where T {inner:Inner}",
            "Source<do {calls = calls + 1; ty}>",
            1,
        ),
        (
            "struct Source where T, value:T {inner:Inner}",
            "Source<do {calls = calls * 10 + 1; ty}, do {calls = calls * 10 + 2; true}>",
            12,
        ),
    ] {
        let fixture = Fixture::new(&format!(
            "typealias Type = .Type'builtin;
            struct Inner {{flag:bool}}
            {declaration}
            comptime fn Generate() -> Type {{
                let ty = bool;
                var calls: .u32'builtin = 0;
                let types = meta.struct_field_types({application});
                let builder = types.fold(meta.StructBuilder.new(), |draft, field| {{
                    var draft = draft;
                    draft.add_field(.inner, field);
                    draft
                }});
                if calls == {expected_calls} {{builder.Build()}} else {{bool}}
            }}
            typealias Generated = Generate();
            impl Generated {{fn read(self) -> bool {{self.inner.flag}}}}
            fn run() -> bool {{Generated {{inner:Inner {{flag:true}}}}.read()}}
            comptime fn inspect() -> bool {{true}}"
        ));
        let (Artifact::Nir(package), _, _) = fixture
            .invoke_meta("inspect")
            .unwrap_or_else(|error| panic!("{application}: {error}"))
        else {
            panic!("expected NIR")
        };
        assert_eq!(
            luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
            Value::Bool(true)
        );
    }
}

#[test]
fn effectful_reflection_indexing_preserves_order_and_bounds() {
    for position in ["0", "1", "-1"] {
        let fixture = Fixture::new(&format!(
            "typealias Type = .Type'builtin;
            struct Inner {{flag:bool}}
            struct Source where T {{inner:Inner}}
            comptime fn Generate() -> Type {{
                var calls: .u32'builtin = 0;
                let subject = Source<do {{calls = calls + 1; bool}}>;
                let types = meta.struct_field_types(subject);
                let names = meta.struct_field_names(subject);
                var builder = meta.StructBuilder.new();
                builder.add_field(
                    names[do {{calls = calls * 10 + 2; 0}}],
                    types[do {{calls = calls * 10 + 3; {position}}}]);
                if calls == 123 {{builder.Build()}} else {{bool}}
            }}
            typealias Generated = Generate();
            impl Generated {{fn read(self) -> bool {{self.inner.flag}}}}
            fn run() -> bool {{Generated {{inner:Inner {{flag:true}}}}.read()}}
            comptime fn inspect() -> bool {{true}}"
        ));
        let result = fixture.invoke_meta("inspect");
        if position != "0" {
            let failure = result.err().expect("out-of-range index must fail");
            assert!(failure.contains("index out of bounds"), "{failure}");
            continue;
        }
        let (Artifact::Nir(package), _, _) = result.unwrap() else {
            panic!("expected NIR")
        };
        assert_eq!(
            luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
            Value::Bool(true)
        );
    }
}

#[test]
fn comptime_list_index_early_return_preserves_prior_effects() {
    for (domain, value) in [
        ("Type", "bool"),
        (".Symbol'builtin", ".ready"),
        ("bool", "true"),
        (".u8'builtin", "7"),
    ] {
        let fixture = Fixture::new(&format!(
            "typealias Type = .Type'builtin;
            comptime fn inspect() -> bool {{
                let values:meta.List<{domain}> = [{value}];
                var calls: .u8'builtin = 0;
                let ignored = values[do {{calls = calls + 1; return calls == 1;}}];
                var unreachable: .u8'builtin = 255;
                unreachable = unreachable + 1;
                false
            }}"
        ));
        let (_, observed, _) = fixture.invoke_meta("inspect").unwrap();
        assert_eq!(observed, Value::Bool(true));
    }
    for (domain, value) in [("Type", "bool"), (".Symbol'builtin", ".ready")] {
        let fixture = Fixture::new(&format!(
            "typealias Type = .Type'builtin;
            comptime fn inspect() -> bool {{
                let values:meta.List<{domain}> = [{value}];
                var calls: .u8'builtin = 0;
                let ignored = (if calls == 0 {{
                    calls = calls + 1;
                    return calls == 1;
                }} else {{values}})[do {{
                    var unreachable: .u8'builtin = 255;
                    unreachable = unreachable + 1;
                    0
                }}];
                false
            }}"
        ));
        let (_, observed, _) = fixture.invoke_meta("inspect").unwrap();
        assert_eq!(observed, Value::Bool(true));
    }
}

#[test]
fn reflected_type_index_operands_still_require_machine_arithmetic_proofs() {
    for observation in [
        "types[do {calls = calls + 1; 0}]",
        "(do {calls = calls + 1; types})[0]",
    ] {
        let fixture = Fixture::new(&format!(
            "typealias Type = .Type'builtin;
            comptime fn inspect() -> bool {{
                let types:meta.List<Type> = [bool];
                var calls: .u8'builtin = 255;
                let observed = {observation};
                true
            }}"
        ));
        let failure = fixture
            .invoke_meta("inspect")
            .err()
            .expect("overflow must fail");
        assert!(failure.contains("range"), "{failure}");
    }
}

#[test]
fn early_public_builder_preserves_recursive_pointer_field_identity() {
    let fixture = Fixture::new(
        "typealias Type = .Type'builtin;
        struct Node {next:?*Node}
        struct Source {node:*Node}
        comptime fn Generate() -> Type {
            var builder = meta.StructBuilder.new();
            builder.add_field(.node, meta.struct_field_types(Source)[0]);
            builder.Build()
        }
        typealias Generated = Generate();
        impl Generated {fn marker(*self) -> bool {true}}
        comptime fn inspect() -> bool {
            meta.struct_field_types(Generated)[0] == *Node
        }",
    );
    let (_, observed, _) = fixture.invoke_meta("inspect").unwrap();
    assert_eq!(observed, Value::Bool(true));
}

#[test]
fn deferred_annotations_publish_once_per_formed_domain() {
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        comptime fn Domain(flag:bool)->Type {{
            let generated=.build_struct'builtin(if flag {{.TrueDomain}} else {{.FalseDomain}}, [.flag], [bool]);
            bool
        }}
        fn keep(comptime flag:bool,value:defer Domain(flag))->bool {{value}}
        fn yes()->bool {{keep(true,true)}}
        fn no()->bool {{keep(false,false)}}
        comptime fn ready()->bool {{true}}"
    ));
    let (Artifact::Nir(package), _, _) = fixture.invoke("ready", &mut 100_000, 100_000).unwrap()
    else {
        panic!("expected NIR")
    };
    for (entry, expected) in [("yes", true), ("no", false)] {
        assert_eq!(
            luna::execution::interpret(&package, entry, 100_000).unwrap(),
            Value::Bool(expected)
        );
    }
    for name in ["TrueDomain", "FalseDomain"] {
        assert_eq!(
            package
                .structs
                .iter()
                .filter(|def| def.name == name)
                .count(),
            1
        );
    }
}

#[test]
fn deferred_annotation_can_reflect_a_type_generated_after_its_snapshot() {
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        comptime fn Field(ty:Type)->Type {{.struct_field_types'builtin(ty)[0]}}
        fn keep(comptime T:Type,value:defer Field(T))->bool {{value}}
        comptime fn Make()->Type {{.build_struct'builtin(.Late, [.flag], [bool])}}
        fn run()->bool {{keep(Make(),true)}}
        comptime fn ready()->bool {{true}}"
    ));
    let (Artifact::Nir(package), _, _) = fixture.invoke("ready", &mut 100_000, 100_000).unwrap()
    else {
        panic!("expected NIR")
    };
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        package
            .structs
            .iter()
            .filter(|def| def.name == "Late")
            .count(),
        1
    );
}

#[test]
fn staged_default_generates_fresh_types_and_explicit_input_skips_it() {
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        comptime fn Make()->Type {{.build_struct'builtin(.DefaultType, [.flag], [bool])}}
        fn create(comptime flag:bool,comptime .T:Type=Make())->bool {{flag}}
        fn generated()->bool {{create(true)}}
        fn generated_again()->bool {{create(false)}}
        fn supplied()->bool {{create(false,.T=Original)}}
        comptime fn ready()->bool {{true}}"
    ));
    let (Artifact::Nir(package), _, _) = fixture.invoke("ready", &mut 100_000, 100_000).unwrap()
    else {
        panic!("expected NIR")
    };
    assert_eq!(
        luna::execution::interpret(&package, "generated", 100_000).unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        luna::execution::interpret(&package, "supplied", 100_000).unwrap(),
        Value::Bool(false)
    );
    assert_eq!(
        luna::execution::interpret(&package, "generated_again", 100_000).unwrap(),
        Value::Bool(false)
    );
    assert_eq!(
        package
            .structs
            .iter()
            .filter(|def| def.name == "DefaultType")
            .count(),
        2
    );
}

#[test]
fn computed_constructor_publishes_its_type_once() {
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        comptime fn Make()->Type {{.build_struct'builtin(.Computed, [.flag], [bool])}}
        fn run()->bool {{let value=Make() {{flag:true}};value.flag}}
        comptime fn ready()->bool {{true}}"
    ));
    let (Artifact::Nir(package), _, _) = fixture.invoke("ready", &mut 100_000, 100_000).unwrap()
    else {
        panic!("expected NIR")
    };
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        package
            .structs
            .iter()
            .filter(|def| def.name == "Computed")
            .count(),
        1
    );
}

#[test]
fn generated_nominals_remain_distinct_in_fresh_type_requirement_contexts() {
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        comptime fn Make()->Type {{.build_struct'builtin(.Fresh, [.flag], [bool])}}
        typealias First=Make();
        typealias Second=Make();
        fn distinct(comptime A:Type,comptime B:Type)->bool where requires A != B {{true}}
        fn run()->bool {{distinct(First,Original) and distinct(First,Second)}}
        comptime fn ready()->bool {{true}}"
    ));
    let (Artifact::Nir(package), _, _) = fixture.invoke("ready", &mut 100_000, 100_000).unwrap()
    else {
        panic!("expected NIR")
    };
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn generated_type_default_does_not_authorize_fields_on_an_unconstrained_type_parameter() {
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        comptime fn Make()->Type {{.build_struct'builtin(.Default, [.flag], [bool])}}
        fn invalid(comptime .T:Type=Make())->defer T {{T {{flag:true}}}}
        comptime fn ready()->bool {{true}}"
    ));
    let error = fixture
        .invoke("ready", &mut 100_000, 100_000)
        .err()
        .unwrap();
    assert!(
        error.contains("construction requires a supported struct type"),
        "{error}"
    );
}

#[test]
fn explicit_staged_type_input_skips_a_failing_builder_default() {
    let source = format!(
        "{PREFIX}
        comptime fn Bad()->Type {{.build_struct'builtin(.Duplicate, [.flag,.flag], [bool,bool])}}
        fn choose(comptime .T:Type=Bad())->bool {{true}}
        comptime fn ready()->bool {{true}}"
    );
    let explicit = Fixture::new(&format!("{source} fn run()->bool {{choose(.T=Original)}}"));
    let (Artifact::Nir(package), _, _) = explicit.invoke("ready", &mut 100_000, 100_000).unwrap()
    else {
        panic!("expected NIR")
    };
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
    assert_eq!(package.structs.len(), 1);
    let omitted = Fixture::new(&format!("{source} fn run()->bool {{choose()}}"));
    assert!(omitted.invoke("ready", &mut 100_000, 100_000).is_err());
}

#[test]
fn body_generated_types_are_available_during_quote_purity_validation() {
    let fixture = Fixture::new(&format!(
        "{PREFIX}
        trait Copy {{}} trait Drop {{fn drop(*self);}} impl Copy for bool {{}}
        comptime fn Make()->Type {{.build_struct'builtin(.BodyType, [.flag], [bool])}}
        pure quote fn identity(value:bool)->bool {{value}}
        pure fn run()->bool {{let value=Make() {{flag:true}};identity(value.flag)}}
        comptime fn ready()->bool {{true}}"
    ));
    let (Artifact::Nir(package), _, _) = compile_and_invoke_with_struct_builders(
        &fixture.packages(),
        &[],
        17,
        None,
        &Default::default(),
        luna::protocols::type_constructors::Selectors {
            meta_list: Some("input.List"),
            copy: Some("input.Copy"),
            drop: Some("input.Drop"),
            ..Default::default()
        },
        None,
        &[],
        "ready",
        &mut 100_000,
        100_000,
    )
    .unwrap() else {
        panic!("expected NIR")
    };
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        package
            .structs
            .iter()
            .filter(|def| def.name == "BodyType")
            .count(),
        1
    );
}

#[test]
fn public_enum_builder_publishes_payload_shapes_and_runtime_matching() {
    let fixture = Fixture::new("
        comptime fn EventType() -> .Type'builtin {
            var builder = meta.EnumBuilder.new(.name = .GeneratedEvent);
            builder.add_unit(.idle);
            builder.add_tuple(.data, [bool]);
            builder.add_named(.record, [.flag], [bool]);
            builder.Build()
        }
        typealias Event = EventType();
        fn read(value: Event) -> bool {
            value match {.idle => false, .data(flag) => flag, .record {flag: flag} => flag}
        }
        fn run() -> bool {read(Event.data(true)) and read(Event.record {flag: true}) and not read(Event.idle)}
        comptime fn ready() -> bool {true}
    ");
    let (Artifact::Nir(package), _, _) = fixture.invoke_meta("ready").unwrap() else {
        panic!()
    };
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
    let generated = package
        .enums
        .iter()
        .find(|item| item.name == "GeneratedEvent")
        .unwrap();
    assert_eq!(generated.declaration.package, 900);
    assert_eq!(generated.variants.len(), 3);
    assert_eq!(
        generated.variants[0].shape,
        nir::program::VariantShape::Unit
    );
    assert_eq!(
        generated.variants[1].shape,
        nir::program::VariantShape::Tuple
    );
    assert_eq!(
        generated.variants[2].shape,
        nir::program::VariantShape::Named(vec!["flag".into()])
    );
}

#[test]
fn explicit_invocation_returns_generated_enum_and_mixed_structs() {
    let fixture = Fixture::new(
        "
        comptime fn Generate() -> .Type'builtin {
            var inner = meta.StructBuilder.new(.name = .Inner);
            inner.add_field(.flag, bool);
            let payload = inner.Build();
            var builder = meta.EnumBuilder.new(.name = .GeneratedChoice);
            builder.add_tuple(.some, [payload]);
            builder.add_unit(.none);
            let choice = builder.Build();
            var outer = meta.StructBuilder.new(.name = .Outer);
            outer.add_field(.choice, choice);
            outer.Build()
        }
    ",
    );
    let (Artifact::Nir(package), Value::Type(result), _) = fixture.invoke_meta("Generate").unwrap()
    else {
        panic!()
    };
    let inner = package
        .structs
        .iter()
        .find(|item| item.name == "Inner")
        .unwrap();
    let choice = package
        .enums
        .iter()
        .find(|item| item.name == "GeneratedChoice")
        .unwrap();
    let outer = package
        .structs
        .iter()
        .find(|item| item.name == "Outer")
        .unwrap();
    assert_ne!(inner.declaration, choice.declaration);
    assert_ne!(outer.declaration, choice.declaration);
    assert_eq!(
        choice.variants[0].fields,
        [nir::Term::Nominal {
            declaration: inner.declaration,
            arguments: vec![]
        }]
    );
    assert_eq!(
        outer.fields[0].1,
        nir::Term::Nominal {
            declaration: choice.declaration,
            arguments: vec![]
        }
    );
    assert_eq!(
        result,
        nir::Term::Nominal {
            declaration: outer.declaration,
            arguments: vec![]
        }
    );
}

#[test]
fn enum_builder_rejects_malformed_drafts_and_runtime_use() {
    for body in [
        "builder.add_unit(.same); builder.add_unit(.same);",
        "builder.add_named(.item, [.flag], []);",
        "builder.add_named(.item, [.flag, .flag], [bool, bool]);",
        "builder.add_group(.same); builder.add_unit(.same);",
    ] {
        let fixture = Fixture::new(&format!(
            "comptime fn Generate() -> .Type'builtin {{var builder = meta.EnumBuilder.new(); {body} builder.Build()}}"
        ));
        assert!(fixture.invoke_meta("Generate").is_err(), "accepted {body}");
    }
    let fixture = Fixture::new(
        "fn bad() -> .Type'builtin {meta.EnumBuilder.new().Build()} comptime fn ready() -> bool {true}",
    );
    assert!(fixture.invoke_meta("ready").is_err());
}

#[test]
fn enum_builtin_preserves_early_return_and_requires_comptime() {
    let fixture = Fixture::new(&format!("{PREFIX}
        comptime fn early() -> bool {{.build_enum'builtin(do {{return true;}}, [], [], [], [], []); false}}
    "));
    assert_eq!(
        fixture.invoke("early", &mut 100_000, 100_000).unwrap().1,
        Value::Bool(true)
    );
    for source in [
        "fn bad() -> Type {.build_enum'builtin(.Generated, [], [], [], [], [])}",
        "comptime fn Bad() -> Type {.build_enum'builtin(.Generated, [])}",
        "comptime fn Bad() -> Type {.build_enum'builtin(.Generated, [], [.item], [.unit], [[]], [[true]])}",
    ] {
        let fixture = Fixture::new(&format!(
            "{PREFIX}{source} comptime fn ready() -> bool {{true}}"
        ));
        assert!(
            fixture.invoke("ready", &mut 100_000, 100_000).is_err(),
            "accepted {source}"
        );
    }
}

#[test]
fn generated_enum_missing_and_unknown_fields_are_diagnostics() {
    let prefix = "comptime fn Make() -> .Type'builtin {var builder = meta.EnumBuilder.new(); builder.add_named(.record, [.flag], [bool]); builder.Build()} typealias Event = Make();";
    for body in [
        "Event.record {}",
        "Event.record {other:true}",
        "Event.record {flag:true, flag:false}",
    ] {
        let fixture = Fixture::new(&format!(
            "{prefix} fn bad() -> Event {{{body}}} comptime fn ready() -> bool {{true}}"
        ));
        let failure = fixture.invoke_meta("ready").err().unwrap();
        assert!(failure.contains("field"), "{failure}");
    }
}

#[test]
fn public_enum_builder_preserves_nested_group_paths_and_prefix_boundaries() {
    let fixture = Fixture::new("
        comptime fn EventType() -> .Type'builtin {
            var builder = meta.EnumBuilder.new(.name = .GroupedEvent);
            builder.add_group(.net);
            builder.add_group(.nested, .parent = [.net]);
            builder.add_group(.network);
            builder.add_group(.empty);
            builder.add_unit(.ready, .group = [.net]);
            builder.add_tuple(.data, [bool], .group = [.net, .nested]);
            builder.add_named(.record, [.flag], [bool], .group = [.network]);
            builder.Build()
        }
        typealias Event = EventType();
        fn inside(value: Event) -> bool {value match {.net => true, .network => false, .empty => false}}
        fn read(value: Event) -> bool {value match {.net.ready => false, .net.nested.data(flag) => flag, .network.record {flag: flag} => flag}}
        fn run() -> bool {inside(Event.net.ready) and inside(.net.nested.data(true))
            and not inside(.network.record {flag:true}) and read(.net.nested.data(true)) and read(.network.record {flag:true})}
        comptime fn ready() -> bool {true}
    ");
    let (Artifact::Nir(package), _, _) = fixture.invoke_meta("ready").unwrap() else {
        panic!()
    };
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
    let generated = package
        .enums
        .iter()
        .find(|item| item.name == "GroupedEvent")
        .unwrap();
    assert_eq!(generated.groups, ["net", "net.nested", "network", "empty"]);
    assert_eq!(
        generated
            .variants
            .iter()
            .map(|variant| variant.name.as_str())
            .collect::<Vec<_>>(),
        ["net.ready", "net.nested.data", "network.record"]
    );
}

#[test]
fn grouped_enum_builder_rejects_missing_parents_and_name_collisions() {
    for body in [
        "builder.add_unit(.leaf, .group = [.missing]);",
        "builder.add_group(.nested, .parent = [.missing]); builder.add_unit(.leaf);",
        "builder.add_group(.group); builder.add_group(.group); builder.add_unit(.leaf);",
        "builder.add_group(.group); builder.add_unit(.group);",
        "builder.add_group(.group); builder.add_unit(.leaf, .group = [.group]); builder.add_tuple(.leaf, [bool], .group = [.group]);",
    ] {
        let fixture = Fixture::new(&format!(
            "comptime fn Generate() -> .Type'builtin {{var builder = meta.EnumBuilder.new(); {body} builder.Build()}}"
        ));
        assert!(fixture.invoke_meta("Generate").is_err(), "accepted {body}");
    }
}

#[test]
fn code_generator_reflects_its_published_struct_to_select_runtime_code() {
    let fixture = Fixture::new(
        "
        comptime fn generate() -> <|-bool> {
            var builder = meta.StructBuilder.new(.name = .QuoteLocal);
            builder.add_field(.flag, bool);
            let T = builder.Build();
            let fields = meta.struct_field_names(T);
            if fields.length() == 1 and fields[0] == .flag {
                return '(true);
            }
            '(false)
        }
        fn run() -> bool {~<generate()>}
        comptime fn ready() -> bool {true}
    ",
    );
    let (Artifact::Nir(package), _, _) = fixture.invoke_meta("ready").unwrap() else {
        panic!("expected NIR")
    };
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn struct_builder_copies_instantiated_fields_and_extends_the_draft() {
    let fixture = Fixture::new(
        "
        struct Source where T {first:T,second:bool}
        comptime fn Mirror() -> .Type'builtin {
            var builder = meta.StructBuilder.from_type(Source<bool>, .name = .Mirrored);
            builder.add_field(.extra, bool);
            builder.Build()
        }
        typealias Mirrored = Mirror();
        fn run() -> bool {
            let value = Mirrored {first:true,second:false,extra:true};
            value.first and not value.second and value.extra
        }
        comptime fn ready() -> bool {true}
    ",
    );
    let (Artifact::Nir(package), _, _) = fixture.invoke_meta("ready").unwrap() else {
        panic!("expected NIR")
    };
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
    let copied = package
        .structs
        .iter()
        .find(|item| item.name == "Mirrored")
        .unwrap();
    assert!(copied.type_parameters.is_empty());
    assert_eq!(copied.fields.len(), 3);
}

#[test]
fn struct_builder_copies_live_types_once_and_keeps_drafts_independent() {
    let fixture = Fixture::new(
        "
        use builtin.{Type, Integer};
        struct Counter { calls: Integer }
        impl Counter {
            comptime fn Subject(self) -> Type {
                self.calls = self.calls + 1;
                var builder = meta.StructBuilder.new(.name = .Source);
                builder.add_field(.first, bool);
                builder.Build()
            }
        }
        comptime fn run() -> bool {
            let counter = Counter { calls: 0 };
            var draft = meta.StructBuilder.from_type(counter.Subject());
            let saved = draft;
            draft.add_field(.second, bool);
            let extended = draft.Build();
            let original = saved.Build();
            let copied = meta.StructBuilder.from_type(original).Build();
            let names = meta.struct_field_names(extended);
            let types = meta.struct_field_types(copied);
            counter.calls == 1 and original != copied and original != extended
                and (meta.struct_field_names(original)).length() == 1
                and names.length() == 2 and names[0] == .first and names[1] == .second
                and types[0] == bool
        }
    ",
    );
    assert_eq!(fixture.invoke_meta("run").unwrap().1, Value::Bool(true));
}

#[test]
fn struct_builder_copy_rejects_invalid_subjects_and_duplicate_extensions() {
    for source in [
        "comptime fn bad() -> .Type'builtin {meta.StructBuilder.from_type(bool).Build()}",
        "enum E {one} comptime fn bad() -> .Type'builtin {meta.StructBuilder.from_type(E).Build()}",
        "struct S {flag:bool} comptime fn bad() -> .Type'builtin {var b = meta.StructBuilder.from_type(S); b.add_field(.flag,bool); b.Build()}",
        "struct S {} fn bad() -> meta.StructBuilder {meta.StructBuilder.from_type(S)}",
    ] {
        let fixture = Fixture::new(source);
        assert!(fixture.invoke_meta("bad").is_err(), "accepted {source}");
    }
}

#[test]
fn enum_builder_copies_instantiated_source_structure_and_extends_it() {
    let fixture = Fixture::new("
        enum Source where T {net.{idle,data(T),record {value:T}},stopped,empty.{}}
        comptime fn Mirror() -> .Type'builtin {
            var builder = meta.EnumBuilder.from_type(Source<bool>, .name = .Mirrored);
            builder.add_unit(.extra);
            builder.Build()
        }
        typealias Mirrored = Mirror();
        fn read(value:Mirrored) -> bool {value match {
            .net.idle => false, .net.data(value) => value, .net.record {value:value} => value,
            .stopped => false, .extra => true,
        }}
        fn run() -> bool {read(Mirrored.net.data(true)) and read(Mirrored.net.record {value:true}) and read(.extra) and not read(.stopped)}
        comptime fn ready() -> bool {true}
    ");
    let (Artifact::Nir(package), _, _) = fixture.invoke_meta("ready").unwrap() else {
        panic!()
    };
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
    let copied = package
        .enums
        .iter()
        .find(|item| item.name == "Mirrored")
        .unwrap();
    assert_eq!(copied.groups, ["net", "empty"]);
    assert_eq!(
        copied.variants[1].fields,
        [nir::Term::Primitive(nir::Primitive::Bool)]
    );
    assert!(copied.type_parameters.is_empty());
}

#[test]
fn enum_reflection_observes_live_generated_types_and_preserves_nominal_identity() {
    let fixture = Fixture::new("
        comptime fn run() -> bool {
            var builder = meta.EnumBuilder.new(.name = .First);
            builder.add_group(.net);
            builder.add_named(.data, [.flag], [bool], .group = [.net]);
            let first = builder.Build();
            let paths = meta.enum_variant_paths(first);
            let groups = meta.enum_group_paths(first);
            let shapes = meta.enum_variant_shapes(first);
            let names = meta.enum_variant_field_names(first);
            let types = meta.enum_variant_field_types(first);
            let copy = meta.EnumBuilder.from_type(first, .name = .Copied).Build();
            first != copy and paths[0][0] == .net and paths[0][1] == .data
                and groups[0][0] == .net and shapes[0] == .named and names[0][0] == .flag and types[0][0] == bool
        }
    ");
    assert_eq!(fixture.invoke_meta("run").unwrap().1, Value::Bool(true));
}

#[test]
fn enum_reflection_rejects_wrong_subjects_and_runtime_calls_but_propagates_return() {
    for call in [
        "meta.enum_group_paths",
        "meta.enum_variant_paths",
        "meta.enum_variant_shapes",
        "meta.enum_variant_field_names",
        "meta.enum_variant_field_types",
    ] {
        let fixture = Fixture::new(&format!(
            "comptime fn bad() -> bool {{let ignored = {call}(bool); true}}"
        ));
        assert!(fixture.invoke_meta("bad").is_err(), "accepted {call}(bool)");
        let fixture = Fixture::new(&format!(
            "enum E {{one}} fn bad() -> bool {{let ignored = {call}(E); true}} comptime fn ready() -> bool {{true}}"
        ));
        assert!(fixture.invoke_meta("ready").is_err(), "runtime {call}");
    }
    let fixture = Fixture::new(&format!(
        "{PREFIX} comptime fn early() -> bool {{.enum_group_paths'builtin(do {{return true;}}); false}}"
    ));
    assert_eq!(
        fixture.invoke("early", &mut 100_000, 100_000).unwrap().1,
        Value::Bool(true)
    );
}

#[test]
fn enum_reflection_evaluates_each_subject_once() {
    for call in [
        "meta.enum_group_paths",
        "meta.enum_variant_paths",
        "meta.enum_variant_shapes",
        "meta.enum_variant_field_names",
        "meta.enum_variant_field_types",
    ] {
        let fixture = Fixture::new(&format!(
            "
            use builtin.{{Type, Integer}};
            enum Source {{one}}
            struct Counter {{calls: Integer}}
            impl Counter {{
                comptime fn Subject(self) -> Type {{
                    self.calls = self.calls + 1;
                    Source
                }}
            }}
            comptime fn run() -> bool {{
                let counter = Counter {{calls: 0}};
                let observed = {call}(counter.Subject());
                counter.calls == 1
            }}
        "
        ));
        assert_eq!(
            fixture.invoke_meta("run").unwrap().1,
            Value::Bool(true),
            "{call}"
        );
    }
}

#[test]
fn public_builder_uses_invocation_ranges_for_distinct_reflected_subjects() {
    let fixture = Fixture::new(
        r#"
        typealias Type=.Type'builtin;
        struct First {flag:bool,letter:.char'builtin}
        struct Second {letter:.char'builtin}
        comptime fn Columns(subject:Type,name:.Symbol'builtin)->Type {
            let names=meta.struct_field_names(subject);
            let types=meta.struct_field_types(subject);
            var builder=meta.StructBuilder.new(.name=name);
            inline for index in 0..(names).length() {
                builder.add_field(names[index],types[index]);
            }
            builder.Build()
        }
        typealias FirstColumns=Columns(First,.FirstColumns);
        typealias SecondColumns=Columns(Second,.SecondColumns);
        comptime fn inspect()->bool {
            let first=meta.struct_field_types(FirstColumns);
            let second=meta.struct_field_types(SecondColumns);
            first.length()==2 and first[0]==bool and first[1]==.char'builtin
                and second.length()==1 and second[0]==.char'builtin
        }
        fn run()->bool {
            let first=FirstColumns {flag:true,letter:'x'};
            let second=SecondColumns {letter:'y'};
            first.flag and first.letter=='x' and second.letter=='y'
        }
    "#,
    );
    let (Artifact::Nir(package), observed, _) = fixture.invoke_meta("inspect").unwrap() else {
        panic!("expected NIR")
    };
    assert_eq!(observed, Value::Bool(true));
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
    let generated: Vec<_> = package
        .structs
        .iter()
        .filter(|item| item.name == "FirstColumns" || item.name == "SecondColumns")
        .collect();
    assert_eq!(generated.len(), 2);
    assert_ne!(generated[0].declaration, generated[1].declaration);
    assert!(generated.iter().all(|item| item.declaration.package == 900));
}

#[test]
fn struct_builder_batches_preserve_order_snapshots_and_type_identity() {
    let fixture = Fixture::new(
        "typealias Type = .Type'builtin;
        pure comptime fn Identity<T> -> Type { T }
        struct Source { first: bool, second: bool }
        comptime fn inspect() -> bool {
            var builder = meta.StructBuilder.new();
            let added = builder.add_fields(meta.struct_field_names(Source),
                meta.struct_field_types(Source));
            let snapshot = builder;
            let changed = builder.replace_fields(0, 1, [.head, .wrapped],
                [bool, Identity<bool>]);
            let appended = builder.add_fields([.tail], [bool]);
            let result = builder.Build();
            let names = meta.struct_field_names(result);
            let types = meta.struct_field_types(result);
            let original = meta.struct_field_names(snapshot.Build());
            added and changed and appended and names.length() == 4
                and names[0] == .head and names[1] == .wrapped
                and names[2] == .second and names[3] == .tail
                and types[1] == Identity<bool> and original.length() == 2
                and original[0] == .first and original[1] == .second
        }",
    );
    assert_eq!(fixture.invoke_meta("inspect").unwrap().1, Value::Bool(true));
}

#[test]
fn struct_builder_batches_reject_invalid_ranges_and_lengths_without_mutation() {
    let fixture = Fixture::new(
        "struct Source { first: bool, second: bool }
        comptime fn inspect() -> bool {
            var builder = meta.StructBuilder.from_type(Source);
            let short = builder.add_fields([.wrong], []);
            let long = builder.replace_fields(0, 2, [], [bool]);
            let negative = builder.replace_fields(-1, 1, [.wrong], [bool]);
            let reversed = builder.replace_fields(2, 1, [], []);
            let far = builder.replace_fields(0, 3, [], []);
            let unchanged = meta.struct_field_names(builder.Build());
            let empty_append = builder.add_fields([], []);
            let removed = builder.replace_fields(0, 2, [], []);
            let empty = meta.struct_field_names(builder.Build());
            let restored = builder.add_fields([.restored], [bool]);
            not short and not long and not negative and not reversed and not far
                and unchanged.length() == 2 and unchanged[0] == .first
                and unchanged[1] == .second and empty_append and removed
                and empty.length() == 0 and restored
                and meta.struct_field_names(builder.Build())[0] == .restored
        }",
    );
    assert_eq!(fixture.invoke_meta("inspect").unwrap().1, Value::Bool(true));
}

#[test]
fn struct_builder_edits_preserve_order_snapshots_and_failed_bounds() {
    let fixture = Fixture::new(
        "typealias Type=.Type'builtin;
        struct Source {old:bool,removed:bool}
        comptime fn inspect()->bool {
            var builder=meta.StructBuilder.from_type(Source);
            let snapshot=builder;
            let replaced=builder.replace_field(0,.value,.u8'builtin);
            let removed=builder.remove_field(1);
            let inserted=builder.insert_field(0,.first,bool);
            let appended=builder.insert_field(2,.last,bool);
            let negative=builder.insert_field(-1,.bad,bool);
            let far=builder.remove_field(99999999999999999999999999999999999999999999999);
            let past=builder.replace_field(3,.bad,bool);
            let result=builder.Build();
            let old=snapshot.Build();
            let names=meta.struct_field_names(result);
            let types=meta.struct_field_types(result);
            let old_names=meta.struct_field_names(old);
            replaced and removed and inserted and appended
                and not negative and not far and not past
                and names.length()==3 and names[0]==.first and names[1]==.value
                and names[2]==.last and types[0]==bool and types[1]==.u8'builtin
                and types[2]==bool and old_names.length()==2
                and old_names[0]==.old and old_names[1]==.removed
        }",
    );
    let (_, result, _) = fixture.invoke_meta("inspect").unwrap();
    assert_eq!(result, Value::Bool(true));
}

#[test]
fn struct_builder_can_edit_empty_drafts_and_remove_every_field() {
    let fixture = Fixture::new(
        "comptime fn inspect()->bool {
            var builder=meta.StructBuilder.new();
            let missing=builder.remove_field(0);
            let replacement=builder.replace_field(0,.bad,bool);
            let inserted=builder.insert_field(0,.only,bool);
            let removed=builder.remove_field(0);
            let empty=builder.Build();
            let reinserted=builder.insert_field(0,.new,bool);
            let filled=builder.Build();
            not missing and not replacement and inserted and removed and reinserted
                and (meta.struct_field_names(empty)).length()==0
                and meta.struct_field_names(filled)[0]==.new
        }",
    );
    let (_, result, _) = fixture.invoke_meta("inspect").unwrap();
    assert_eq!(result, Value::Bool(true));
}

#[test]
fn struct_builder_edits_do_not_bypass_duplicate_field_validation() {
    for edit in [
        "builder.insert_field(1,.first,bool)",
        "builder.replace_fields(0, 2, [.first, .first], [bool, bool])",
        "builder.replace_field(1,.first,bool)",
    ] {
        let fixture = Fixture::new(&format!(
            "struct Source {{first:bool,second:bool}}
            comptime fn draft()->meta.StructBuilder {{
                var builder=meta.StructBuilder.from_type(Source);
                let accepted={edit};
                assumes accepted;
                builder
            }}
            comptime fn Make()->.Type'builtin {{draft().Build()}}
            comptime fn repaired()->bool {{
                var builder=draft();
                let fixed=builder.replace_field(1,.unique,bool);
                let result=builder.Build();
                fixed and meta.struct_field_names(result)[1]==.unique
            }}"
        ));
        let error = fixture.invoke_meta("Make").err().unwrap();
        assert!(error.contains("duplicate field \"first\""), "{error}");
        assert_eq!(
            fixture.invoke_meta("repaired").unwrap().1,
            Value::Bool(true)
        );
    }
}

#[test]
fn builder_diagnostics_identify_malformed_source_drafts() {
    for (body, expected) in [
        (
            ".build_struct'builtin(.Bad,[.first,.second],[bool])",
            "struct definition has 2 field names but 1 field types",
        ),
        (
            "var b=meta.EnumBuilder.new();b.add_unit(.ready);b.add_unit(.ready);b.Build()",
            "duplicate enum variant \"ready\"",
        ),
        (
            "var b=meta.EnumBuilder.new();b.add_named(.data,[.flag,.flag],[bool,bool]);b.Build()",
            "duplicate field \"flag\" in definition \"data\"",
        ),
        (
            "var b=meta.EnumBuilder.new();b.add_named(.data,[.flag],[bool,bool]);b.Build()",
            "enum variant \"data\" with shape \"named\" has 1 field names and 2 field types",
        ),
    ] {
        let fixture = Fixture::new(&format!("comptime fn Bad()->.Type'builtin {{{body}}}"));
        let error = fixture.invoke_meta("Bad").err().unwrap();
        assert!(error.contains(expected), "expected {expected}: {error}");
        assert!(error.contains("at (source "), "{error}");
    }
}

#[test]
fn enum_builder_edits_payloads_groups_and_runtime_patterns() {
    let fixture = Fixture::new(&format!(
        "use builtin.Type; use builtin.u8; use builtin.Symbol; {}",
        include_str!("../../../development/examples/sysroot-edited-enum.fl")
    ));
    let (Artifact::Nir(package), result, _) = fixture.invoke_meta("inspect_enum").unwrap() else {
        panic!("expected NIR")
    };
    assert_eq!(result, Value::Bool(true));
    assert_eq!(
        luna::execution::interpret(&package, "exercise_enum", 2_000_000).unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn enum_builder_edits_preserve_snapshots_and_reject_out_of_bounds_indices() {
    let fixture = Fixture::new("enum Source {group.{old(bool)}}
        comptime fn inspect()->bool {
            var builder=meta.EnumBuilder.from_type(Source);
            let snapshot=builder;
            let published=builder.Build();
            let negative=builder.remove_variant(-1);
            let far=builder.insert_unit(99999999999999999999999999999999999999999999999,.bad);
            let past=builder.replace_tuple(1,.bad,[bool]);
            let group_negative=builder.insert_group(-1,.bad);
            let group_past=builder.replace_group(1,.bad);
            let group_far=builder.remove_group(99999999999999999999999999999999999999999999999);
            let changed=builder.replace_named(0,.new,[.flag],[bool],.group=[.group]);
            let newer=builder.Build();
            let saved=snapshot.Build();
            let unit_changed=builder.replace_unit(0,.empty,.group=[.group]);
            let unit=builder.Build();
            not negative and not far and not past and not group_negative and not group_past and not group_far
                and unit_changed and meta.enum_variant_shapes(unit)[0]==.unit
                and (meta.enum_variant_field_names(unit)[0]).length()==0
                and (meta.enum_variant_field_types(unit)[0]).length()==0
                and changed and published!=newer and saved!=published and saved!=newer
                and meta.enum_variant_paths(published)[0][1]==.old
                and meta.enum_variant_paths(saved)[0][1]==.old
                and meta.enum_variant_shapes(saved)[0]==.tuple
                and (meta.enum_variant_field_names(saved)[0]).length()==0
                and (meta.enum_variant_paths(newer)).length()==1
                and (meta.enum_group_paths(newer)).length()==1
                and meta.enum_variant_paths(newer)[0][1]==.new
                and meta.enum_variant_shapes(newer)[0]==.named
                and meta.enum_variant_field_names(newer)[0][0]==.flag
        }");
    assert_eq!(fixture.invoke_meta("inspect").unwrap().1, Value::Bool(true));
}

#[test]
fn enum_builder_can_remove_every_variant_and_repopulate_the_draft() {
    let fixture = Fixture::new("comptime fn inspect()->bool {
        var builder=meta.EnumBuilder.new();
        let missing=builder.remove_variant(0);
        let group_missing=builder.replace_group(0,.bad);
        let replacement=builder.replace_unit(0,.bad);
        let first=builder.insert_tuple(0,.only,[bool]);
        let removed=builder.remove_variant(0);
        let empty=builder.Build();
        let added=builder.insert_group(0,.group);
        let inserted=builder.insert_named(0,.value,[.flag],[bool],.group=[.group]);
        let filled=builder.Build();
        not missing and not group_missing and not replacement and first and removed and added and inserted
            and (meta.enum_variant_paths(empty)).length()==0
            and (meta.enum_group_paths(empty)).length()==0
            and meta.enum_variant_paths(filled)[0][0]==.group
            and meta.enum_variant_field_types(filled)[0][0]==bool
    }");
    assert_eq!(fixture.invoke_meta("inspect").unwrap().1, Value::Bool(true));
}

#[test]
fn enum_builder_edits_require_valid_payloads_and_explicit_group_repair() {
    for (edit, repair) in [
        (
            "builder.replace_unit(1,.one,.group=[.group])",
            "builder.replace_unit(1,.two)",
        ),
        (
            "builder.replace_named(0,.one,[.flag],[bool,bool],.group=[.group])",
            "builder.replace_named(0,.one,[.flag],[bool],.group=[.group])",
        ),
        (
            "builder.replace_group(0,.renamed)",
            "builder.replace_tuple(0,.one,[bool],.group=[.renamed])",
        ),
        (
            "builder.remove_group(0)",
            "builder.replace_tuple(0,.one,[bool])",
        ),
        ("builder.insert_group(1,.group)", "builder.remove_group(1)"),
    ] {
        let fixture = Fixture::new(&format!("enum Source {{group.{{one(bool)}},two}}
            comptime fn draft()->meta.EnumBuilder {{var builder=meta.EnumBuilder.from_type(Source); let edited={edit}; assumes edited; builder}}
            comptime fn Make()->.Type'builtin {{draft().Build()}}
            comptime fn repaired()->bool {{var builder=draft(); let fixed={repair}; assumes fixed; let result=builder.Build(); (meta.enum_variant_paths(result)).length()==2}}"));
        assert!(
            fixture.invoke_meta("Make").is_err(),
            "accepted invalid edit {edit}"
        );
        assert_eq!(
            fixture.invoke_meta("repaired").unwrap().1,
            Value::Bool(true),
            "{edit}"
        );
    }
}

#[test]
fn enum_builder_nested_group_edits_preserve_opaque_payload_types() {
    let fixture = Fixture::new(
        "pure comptime fn Identity<T> -> .Type'builtin {T}
        comptime fn inspect()->bool {
            var builder=meta.EnumBuilder.new();
            let root=builder.insert_group(0,.root);
            let child=builder.insert_group(1,.child,.parent=[.root]);
            let inserted=builder.insert_tuple(0,.data,[Identity<bool>],.group=[.root,.child]);
            let old=builder.Build();
            let renamed=builder.replace_group(1,.branch,.parent=[.root]);
            let moved=builder.replace_tuple(0,.data,[Identity<bool>],.group=[.root,.branch]);
            let edited=builder.Build();
            let groups=meta.enum_group_paths(edited);
            let paths=meta.enum_variant_paths(edited);
            let types=meta.enum_variant_field_types(edited);
            root and child and inserted and renamed and moved
                and groups[1][0]==.root and groups[1][1]==.branch
                and paths[0][0]==.root and paths[0][1]==.branch and paths[0][2]==.data
                and types[0][0]==Identity<bool>
                and meta.enum_variant_paths(old)[0][1]==.child
        }",
    );
    let (Artifact::Nir(package), result, _) = fixture.invoke_meta("inspect").unwrap() else {
        panic!("expected NIR")
    };
    assert_eq!(result, Value::Bool(true));
    let generated: Vec<_> = package
        .enums
        .iter()
        .filter(|item| item.name == "Generated")
        .collect();
    assert_eq!(generated.len(), 2);
    for item in generated {
        let nir::Term::NormalForm {
            head, arguments, ..
        } = &item.variants[0].fields[0]
        else {
            panic!("payload head must remain opaque")
        };
        assert!(
            package
                .normal_forms
                .iter()
                .any(|item| item.declaration == *head)
        );
        assert_eq!(arguments, &vec![nir::Term::Primitive(nir::Primitive::Bool)]);
    }
}

#[test]
fn symbol_enum_builder_preserves_requested_codes_and_fresh_identity() {
    let fixture = Fixture::new(
        "comptime fn inspect()->bool {
        var builder=meta.EnumBuilder.new(.name=.Wire);
        builder.add_group(.net);
        builder.add_unit(.ready,.group=[.net]); builder.add_unit(.closed);
        let first=builder.BuildSymbol([.wire_ready,.wire_closed]);
        let second=builder.BuildSymbol([.other_ready,.other_closed]);
        let ordinary=builder.Build();
        let paths=meta.enum_variant_paths(first);
        first != second and first != ordinary and paths[0][0]==.net and paths[0][1]==.ready
    }",
    );
    let (Artifact::Nir(package), value, _) = fixture.invoke_meta("inspect").unwrap() else {
        panic!("expected NIR")
    };
    assert_eq!(value, Value::Bool(true));
    let generated: Vec<_> = package
        .enums
        .iter()
        .filter(|item| item.name == "Wire")
        .collect();
    assert_eq!(generated.len(), 3);
    let codes: Vec<_> = generated
        .iter()
        .filter_map(|item| item.symbol_encoding.as_ref())
        .collect();
    assert_eq!(codes.len(), 2);
    assert!(
        codes
            .iter()
            .any(|item| item.encode(0) == Some("wire_ready")
                && item.encode(1) == Some("wire_closed"))
    );
    assert!(
        codes
            .iter()
            .any(|item| item.encode(0) == Some("other_ready"))
    );
    assert!(
        codes
            .iter()
            .all(|item| item.variants()[0].name == "net.ready")
    );
}

#[test]
fn symbol_enum_builder_rejects_mismatched_codes_duplicates_and_payloads() {
    for (members, codes) in [
        ("builder.add_unit(.one);", "[]"),
        ("builder.add_unit(.one);", "[.a,.b]"),
        (
            "builder.add_unit(.one);builder.add_unit(.two);",
            "[.same,.same]",
        ),
        ("builder.add_tuple(.one,[bool]);", "[.a]"),
        ("builder.add_named(.one,[.flag],[bool]);", "[.a]"),
        ("builder.add_tuple(.one,[]);", "[.a]"),
    ] {
        let fixture = Fixture::new(&format!(
            "comptime fn Make()->.Type'builtin {{var builder=meta.EnumBuilder.new();{members}builder.BuildSymbol({codes})}}"
        ));
        assert!(
            fixture.invoke_meta("Make").is_err(),
            "accepted {members} {codes}"
        );
    }
}

#[test]
fn symbol_enum_builder_accepts_empty_definition() {
    let fixture =
        Fixture::new("comptime fn Make()->.Type'builtin {meta.EnumBuilder.new().BuildSymbol([])}");
    let (Artifact::Nir(package), Value::Type(nir::Term::Nominal { declaration, .. }), _) =
        fixture.invoke_meta("Make").unwrap()
    else {
        panic!("expected generated Type")
    };
    let generated = package
        .enums
        .iter()
        .find(|item| item.declaration == declaration)
        .unwrap();
    assert!(
        generated
            .symbol_encoding
            .as_ref()
            .unwrap()
            .variants()
            .is_empty()
    );
}

#[test]
fn fixed_enum_builder_preserves_layout_base_and_field_order() {
    let fixture=Fixture::new("comptime fn Make()->.Type'builtin {
        var builder=meta.EnumBuilder.new(.name=.Instruction);
        builder.add_group(.arithmetic);
        builder.add_named(.add,[.rs2,.rs1,.rd],[.BitVec'builtin<5>,.BitVec'builtin<5>,.BitVec'builtin<5>],.group=[.arithmetic]);
        builder.add_named(.sub,[.rs2,.rs1,.rd],[.BitVec'builtin<5>,.BitVec'builtin<5>,.BitVec'builtin<5>],.group=[.arithmetic]);
        builder.BuildBits(32,[0xfe00707f,0xfe00707f],[0x33,0x40000033],[[20,15,7],[20,15,7]],.base_type=.u32'builtin)
    }");
    let (Artifact::Nir(package), Value::Type(nir::Term::Nominal { declaration, .. }), _) =
        fixture.invoke_meta("Make").unwrap()
    else {
        panic!("expected generated Type")
    };
    let generated = package
        .enums
        .iter()
        .find(|item| item.declaration == declaration)
        .unwrap();
    let encoding = generated.encoding.as_ref().unwrap();
    assert_eq!(encoding.base_type, Some(nir::Primitive::U32));
    assert_eq!(encoding.width(), 32);
    assert_eq!(encoding.variants()[0].name(), "arithmetic.add");
    assert_eq!(encoding.variants()[1].fixed_value().words(), &[0x40000033]);
    assert_eq!(
        encoding.variants()[0]
            .fields()
            .iter()
            .map(|field| (field.name.as_str(), field.start, field.width))
            .collect::<Vec<_>>(),
        vec![("rs2", 20, 5), ("rs1", 15, 5), ("rd", 7, 5)]
    );
}

#[test]
fn fixed_enum_builder_accepts_width_only_and_empty_representations() {
    for (members, masks, values, offsets, width) in [
        ("builder.add_unit(.one);", "[255]", "[42]", "[[]]", 8),
        ("", "[]", "[]", "[]", 256),
        (
            "builder.add_named(.pair,[.lo,.hi],[.u128'builtin,.u128'builtin]);",
            "[0]",
            "[0]",
            "[[0,128]]",
            256,
        ),
    ] {
        let fixture = Fixture::new(&format!(
            "comptime fn Make()->.Type'builtin {{var builder=meta.EnumBuilder.new();{members}builder.BuildBits({width},{masks},{values},{offsets})}}"
        ));
        let (Artifact::Nir(package), Value::Type(nir::Term::Nominal { declaration, .. }), _) =
            fixture.invoke_meta("Make").unwrap()
        else {
            panic!("expected generated Type")
        };
        let encoding = package
            .enums
            .iter()
            .find(|item| item.declaration == declaration)
            .unwrap()
            .encoding
            .as_ref()
            .unwrap();
        assert_eq!(encoding.base_type, None);
        assert_eq!(encoding.width(), width);
    }
}

#[test]
fn fixed_enum_builder_rejects_invalid_partitions_and_domains() {
    for (members, encoding) in [
        ("builder.add_unit(.one);", "0,[0],[0],[[]]"),
        ("builder.add_unit(.one);", "-1,[0],[0],[[]]"),
        (
            "builder.add_unit(.one);",
            "8,[255],[1],[[]],.base_type=.u16'builtin",
        ),
        (
            "builder.add_unit(.one);",
            "8,[255],[1],[[]],.base_type=.i8'builtin",
        ),
        (
            "builder.add_unit(.one);",
            "8,[255],[1],[[]],.base_type=bool",
        ),
        ("builder.add_unit(.one);", "8,[],[1],[[]]"),
        ("builder.add_unit(.one);", "8,[-1],[0],[[]]"),
        ("builder.add_unit(.one);", "8,[255],[256],[[]]"),
        ("builder.add_unit(.one);", "8,[254],[1],[[]]"),
        ("builder.add_unit(.one);", "8,[254],[0],[[]]"),
        (
            "builder.add_unit(.one);builder.add_unit(.two);",
            "8,[255,255],[1,1],[[],[]]",
        ),
        (
            "builder.add_named(.one,[.payload],[.BitVec'builtin<4>]);",
            "8,[240],[16],[[1]]",
        ),
        (
            "builder.add_named(.one,[.payload],[.BitVec'builtin<4>]);",
            "8,[240],[16],[[]]",
        ),
        (
            "builder.add_named(.one,[.payload],[.BitVec'builtin<4>]);",
            "8,[240],[16],[[-1]]",
        ),
        (
            "builder.add_named(.one,[.payload],[bool]);",
            "8,[254],[0],[[0]]",
        ),
        (
            "builder.add_named(.one,[.a,.b],[.BitVec'builtin<4>,.BitVec'builtin<4>]);",
            "8,[0],[0],[[0,0]]",
        ),
        ("builder.add_tuple(.one,[.u8'builtin]);", "8,[0],[0],[[0]]"),
    ] {
        let fixture = Fixture::new(&format!(
            "comptime fn Make()->.Type'builtin {{var builder=meta.EnumBuilder.new();{members}builder.BuildBits({encoding})}}"
        ));
        let error = fixture
            .invoke_meta("Make")
            .err()
            .expect("invalid encoding accepted");
        assert!(
            !error.contains("HIR lowering failed"),
            "fixture did not reach encoding checks: {error}"
        );
        assert!(
            error.contains("invalid fixed enum encoding"),
            "unexpected rejection for {members} {encoding}: {error}"
        );
    }
}

#[test]
fn enum_builder_batch_edits_keep_publication_validation_and_allow_repair() {
    for (paths, shapes, names, types) in [
        ("[[.one],[.one]]", "[.unit,.unit]", "[[],[]]", "[[],[]]"),
        ("[[.missing,.one]]", "[.unit]", "[[]]", "[[]]"),
        ("[[.one]]", "[.named]", "[[.flag]]", "[[bool,bool]]"),
        ("[[.one]]", "[.unknown]", "[[]]", "[[]]"),
    ] {
        let fixture = Fixture::new(&format!(
            "comptime fn draft()->meta.EnumBuilder {{
                let builder=meta.EnumBuilder.new();
                let added=builder.add_variants({paths},{shapes},{names},{types});
                assumes added; builder
            }}
            comptime fn Make()->.Type'builtin {{draft().Build()}}
            comptime fn repaired()->bool {{
                let builder=draft();
                let fixed=builder.replace_variants(0,{count},[[.ok]],[.unit],[[]],[[]]);
                assumes fixed;
                let result=builder.Build();
                meta.enum_variant_paths(result).length()==1
                    and meta.enum_variant_paths(result)[0][0]==.ok
            }}",
            count = if paths == "[[.one],[.one]]" { 2 } else { 1 },
        ));
        assert!(fixture.invoke_meta("Make").is_err(), "{paths} {shapes}");
        assert_eq!(
            fixture.invoke_meta("repaired").unwrap().1,
            Value::Bool(true)
        );
    }
}

#[test]
fn reflected_type_methods_reject_wrong_shapes_and_runtime_observation() {
    for body in [
        "bool.struct_field_names()",
        "Source.enum_variant_paths()",
        "Event.struct_field_types()",
    ] {
        let fixture = Fixture::new(&format!(
            "struct Source {{flag:bool}} enum Event {{ready}} comptime fn run()->bool {{{body};true}}"
        ));
        let failure = fixture
            .invoke_meta("run")
            .err()
            .expect("wrong reflected shape");
        assert!(!failure.contains("unknown member"), "{body}: {failure}");
    }
    let fixture = Fixture::new(
        "struct Source {flag:bool} fn bad()->bool {Source.struct_field_names();true} comptime fn run()->bool {true}",
    );
    let failure = fixture
        .invoke_meta("run")
        .err()
        .expect("runtime reflection");
    assert!(failure.contains("comptime"), "{failure}");
}

#[test]
fn contextual_data_consumer_publishes_structs_through_the_complete_sysroot() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_luna"))
        .arg(root.join("development/examples/sysroot-contextual-data.fl"))
        .arg("--sysroot")
        .arg(root.join("library"))
        .args([
            "--build-target",
            "x86_64",
            "linux",
            "64",
            "--invoke-comptime",
            "inspect",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        "(bool true)"
    );
}

#[test]
fn struct_builder_object_descriptions_preserve_order_and_normal_form_heads() {
    let fixture = Fixture::new(
        "typealias Type = .Type'builtin;
        pure comptime fn Identity<T> -> Type { T }
        comptime fn inspect() -> bool {
            let fields: meta.Object = {flag: bool, wrapped: Identity<bool>};
            let draft = meta.StructBuilder.from_object(fields, .name = .Record) match {
                value? => value, null => return false,
            };
            let snapshot = draft;
            let added = draft.add_fields_from_object({last: bool});
            let result = draft.Build();
            let names = result.struct_field_names();
            let types = result.struct_field_types();
            let old_names = snapshot.Build().struct_field_names();
            added and names.length() == 3 and names[0] == .flag
                and names[1] == .wrapped and names[2] == .last
                and types[0] == bool and types[1] == Identity<bool>
                and old_names.length() == 2 and fields.length() == 2
        }",
    );
    assert_eq!(fixture.invoke_meta("inspect").unwrap().1, Value::Bool(true));
}

#[test]
fn struct_builder_object_rejection_is_atomic_and_empty_input_is_valid() {
    let fixture = Fixture::new(
        "typealias Type = .Type'builtin;
        comptime fn inspect() -> bool {
            let draft = meta.StructBuilder.new();
            draft.add_field(.original, bool);
            let positional = draft.add_fields_from_object({accepted: bool, bool});
            let wrong = draft.add_fields_from_object({accepted: bool, invalid: true});
            let optional: ?Type = bool;
            let layered = draft.add_fields_from_object({accepted: bool, invalid: optional});
            let empty = draft.add_fields_from_object({});
            let unchanged = draft.Build().struct_field_names();
            let absent = meta.StructBuilder.from_object({accepted: bool, invalid: false});
            let empty_draft = meta.StructBuilder.from_object({}) match {
                value? => value, null => return false,
            };
            not positional and not wrong and not layered and empty
                and unchanged.length() == 1 and unchanged[0] == .original
                and (absent matches null)
                and empty_draft.Build().struct_field_names().length() == 0
                and draft.add_fields_from_object({recovered: bool})
                and draft.Build().struct_field_names().length() == 2
        }",
    );
    assert_eq!(fixture.invoke_meta("inspect").unwrap().1, Value::Bool(true));
}

#[test]
fn struct_builder_object_duplicates_reach_checked_publication() {
    let fixture = Fixture::new(
        "typealias Type = .Type'builtin;
        comptime fn Build() -> Type {
            let draft = meta.StructBuilder.from_object({flag: bool, flag: bool}) match {
                value? => value, null => return bool,
            };
            draft.Build()
        }",
    );
    let error = fixture
        .invoke_meta("Build")
        .err()
        .expect("duplicate fields must fail");
    assert!(error.contains("duplicate"), "{error}");
}

#[test]
fn enum_builder_object_payloads_preserve_order_groups_and_type_identity() {
    let fixture = Fixture::new(
        "typealias Type = .Type'builtin;
        pure comptime fn Identity<T> -> Type { T }
        comptime fn inspect() -> bool {
            let draft = meta.EnumBuilder.new();
            draft.add_group(.net);
            let added = draft.add_named_from_object(.packet,
                {flag: bool, wrapped: Identity<bool>}, .group = [.net]);
            let snapshot = draft;
            let inserted = draft.insert_named_from_object(0, .empty, {});
            let replaced = draft.replace_named_from_object(1, .data,
                {wrapped: Identity<bool>, ready: bool}, .group = [.net]);
            let result = draft.Build();
            let paths = result.enum_variant_paths();
            let names = result.enum_variant_field_names();
            let types = result.enum_variant_field_types();
            let old = snapshot.Build();
            added and inserted and replaced and paths.length() == 2
                and paths[0][0] == .empty and paths[1][0] == .net and paths[1][1] == .data
                and names[0].length() == 0 and names[1][0] == .wrapped and names[1][1] == .ready
                and types[1][0] == Identity<bool> and types[1][1] == bool
                and old.enum_variant_paths().length() == 1
                and old.enum_variant_field_names()[0][0] == .flag
        }",
    );
    assert_eq!(fixture.invoke_meta("inspect").unwrap().1, Value::Bool(true));
}

#[test]
fn enum_builder_object_payload_rejection_preserves_the_draft() {
    let fixture = Fixture::new(
        "typealias Type = .Type'builtin;
        comptime fn inspect() -> bool {
            let draft = meta.EnumBuilder.new();draft.add_unit(.original);
            let a = draft.add_named_from_object(.bad, {accepted: bool, true});
            let b = draft.replace_named_from_object(0, .bad, {accepted: bool, wrong: true});
            let optional: ?Type = bool;
            let c = draft.insert_named_from_object(0, .bad, {wrapped: optional});
            let d = draft.insert_named_from_object(-1, .bad, {});
            let e = draft.replace_named_from_object(1, .bad, {});
            let original = draft.Build();
            let recovered = draft.add_named_from_object(.empty, {});
            not a and not b and not c and not d and not e
                and original.enum_variant_paths().length() == 1
                and original.enum_variant_paths()[0][0] == .original
                and original.enum_variant_shapes()[0] == .unit
                and recovered and draft.Build().enum_variant_paths().length() == 2
        }",
    );
    assert_eq!(fixture.invoke_meta("inspect").unwrap().1, Value::Bool(true));
}

#[test]
fn enum_builder_object_payload_duplicates_reach_checked_publication() {
    let fixture = Fixture::new(
        "typealias Type = .Type'builtin;
        comptime fn Build() -> Type {
            let draft = meta.EnumBuilder.new();
            let accepted = draft.add_named_from_object(.packet, {flag: bool, flag: bool});
            if not accepted { return bool; };
            draft.Build()
        }",
    );
    let error = fixture
        .invoke_meta("Build")
        .err()
        .expect("duplicate fields must fail");
    assert!(error.contains("duplicate"), "{error}");
}

#[test]
fn public_newtype_builder_preserves_identity_and_runtime_conversions() {
    let fixture = Fixture::new(
        "
        use builtin.Type;
        comptime fn Flag() -> Type {
            let draft = meta.NewtypeBuilder.new(bool, .name = .GeneratedFlag);
            draft.Build()
        }
        typealias First = Flag();
        typealias Second = Flag();
        fn read(value: First) -> bool {value.as(bool)}
        fn run() -> bool {read(true.as(First)) and not false.as(Second).as(bool)}
        comptime fn ready() -> bool {true}
    ",
    );
    let (Artifact::Nir(package), _, _) = fixture.invoke_meta("ready").unwrap() else {
        panic!()
    };
    let generated: Vec<_> = package
        .newtypes
        .iter()
        .filter(|item| item.name == "GeneratedFlag")
        .collect();
    assert_eq!(generated.len(), 2);
    assert_ne!(generated[0].declaration, generated[1].declaration);
    for definition in generated {
        assert_eq!(
            definition.representation,
            nir::Term::Primitive(nir::Primitive::Bool)
        );
    }
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn public_newtype_builder_edits_use_value_references_and_preserve_snapshots() {
    let fixture = Fixture::new(
        "
        use builtin.Type;
        comptime fn Changed() -> Type {
            let draft = meta.NewtypeBuilder.new(bool, .name = .Edited);
            let saved = draft;
            draft.set_representation(Type);
            let changed = draft.Build();
            let original = saved.Build();
            if changed == original { return bool; }
            original
        }
        typealias Flag = Changed();
        fn run() -> bool {true.as(Flag).as(bool)}
        comptime fn ready() -> bool {true}
    ",
    );
    let (Artifact::Nir(package), _, _) = fixture.invoke_meta("ready").unwrap() else {
        panic!()
    };
    let generated: Vec<_> = package
        .newtypes
        .iter()
        .filter(|item| item.name == "Edited")
        .collect();
    assert_eq!(generated.len(), 2);
    assert_eq!(
        generated[0].representation,
        nir::Term::Primitive(nir::Primitive::Type)
    );
    assert_eq!(
        generated[1].representation,
        nir::Term::Primitive(nir::Primitive::Bool)
    );
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn public_newtype_builder_returns_types_from_explicit_invocation() {
    let fixture = Fixture::new(
        "
        use builtin.Type;
        comptime fn Build() -> Type {
            let inner = meta.NewtypeBuilder.new(bool, .name = .Inner).Build();
            meta.NewtypeBuilder.new(inner, .name = .Outer).Build()
        }
    ",
    );
    let (Artifact::Nir(package), value, _) = fixture.invoke_meta("Build").unwrap() else {
        panic!()
    };
    let inner = package
        .newtypes
        .iter()
        .find(|item| item.name == "Inner")
        .unwrap();
    let outer = package
        .newtypes
        .iter()
        .find(|item| item.name == "Outer")
        .unwrap();
    assert_eq!(
        outer.representation,
        nir::Term::Nominal {
            declaration: inner.declaration,
            arguments: vec![]
        }
    );
    assert_eq!(
        value,
        Value::Type(nir::Term::Nominal {
            declaration: outer.declaration,
            arguments: vec![]
        })
    );
}

#[test]
fn public_newtype_builder_does_not_grant_implicit_identity_conversion() {
    let fixture = Fixture::new(
        "
        use builtin.Type;
        comptime fn Flag() -> Type {meta.NewtypeBuilder.new(bool).Build()}
        typealias Flagged = Flag();
        fn read(value: Flagged) -> bool {value.as(bool)}
        fn invalid() -> bool {read(true)}
        comptime fn ready() -> bool {true}
    ",
    );
    assert!(fixture.invoke_meta("ready").is_err());
}

#[test]
fn public_newtype_builder_reflects_applied_representation_with_fresh_identity() {
    let fixture = Fixture::new(
        "
        use builtin.Type;
        newtype Wrapper<T> = T;
        comptime fn CloneRepresentation(subject: Type) -> Type {
            let draft = meta.NewtypeBuilder.from_type(subject, .name = .Reflected);
            draft.Build()
        }
        typealias First = CloneRepresentation(Wrapper<bool>);
        typealias Second = CloneRepresentation(First);
        typealias Nested = CloneRepresentation(Wrapper<First>);
        fn run() -> bool {
            let first = true.as(First);
            let second = false.as(Second);
            let nested = first.as(Nested);
            nested.as(First).as(bool) and not second.as(bool)
        }
        comptime fn ready() -> bool { true }
        ",
    );
    let (Artifact::Nir(package), _, _) = fixture.invoke_meta("ready").unwrap() else {
        panic!()
    };
    let generated: Vec<_> = package
        .newtypes
        .iter()
        .filter(|item| item.name == "Reflected")
        .collect();
    assert_eq!(generated.len(), 3);
    assert_ne!(generated[0].declaration, generated[1].declaration);
    assert_eq!(
        luna::execution::interpret(&package, "run", 2_000_000).unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn public_newtype_builder_reflection_rejects_other_type_kinds() {
    for subject in ["bool", "Record", "Identity<bool>"] {
        let fixture = Fixture::new(&format!(
            "
            use builtin.Type;
            struct Record {{ value: bool }}
            pure comptime fn Identity<T> -> Type {{ T }}
            comptime fn Invalid() -> Type {{
                meta.NewtypeBuilder.from_type({subject}).Build()
            }}
            typealias InvalidType = Invalid();
            comptime fn ready() -> bool {{ true }}
        "
        ));
        assert!(fixture.invoke_meta("ready").is_err(), "{subject}");
    }
}

#[test]
fn public_builders_publish_and_reflect_cross_kind_types_in_concrete_iir() {
    use comptime_interpretor::Budget;
    use elaboration::definitions::AllocatedDefinitionPublisher;
    let fixture = Fixture::new(
        "
        use builtin.Type;
        comptime fn Build() -> Type {
            let wrapper = meta.NewtypeBuilder.new(bool, .name=.Flag).Build();
            let record = meta.StructBuilder.new(.name=.Record);
            record.add_field(.flag, wrapper);
            let choice = meta.EnumBuilder.new(.name=.Choice);
            choice.add_tuple(.some, [record.Build()]);
            choice.Build()
        }
        comptime fn inspect(subject: Type) -> bool {
            let record = subject.enum_variant_field_types()[0][0];
            let wrapper = record.struct_field_types()[0];
            wrapper.NewtypeRepresentation() == bool
        }
        comptime fn ready() -> bool { true }
        ",
    );
    let (Artifact::Nir(package), _, _) = fixture.invoke_meta("ready").unwrap() else {
        panic!()
    };
    let root = |name| iir::InstanceKey {
        declaration: package
            .functions
            .iter()
            .find(|function| function.name == name)
            .unwrap()
            .declaration,
        arguments: vec![].into(),
    };
    let build = root("Build");
    let inspect = root("inspect");
    let graph = elaboration::materialization::instantiate(
        &package,
        &[build.clone(), inspect.clone()],
        Default::default(),
        elaboration::ptc::Budget {
            steps: 1_000_000,
            ..Default::default()
        },
    )
    .unwrap();
    let baseline = graph.clone();
    for compiled in [false, true] {
        // This fixture reserves a separate publication namespace.
        let publisher = AllocatedDefinitionPublisher::new(&package, 9900, 1, 10_000_000);
        let structs = |request: &comptime_interpretor::StructBuildRequest, steps: &mut u64| {
            publisher.prepare_struct(request, steps)
        };
        let enums = |request: &comptime_interpretor::EnumBuildRequest, steps: &mut u64| {
            publisher.prepare_enum(request, steps)
        };
        let newtypes = |request: &comptime_interpretor::NewtypeBuildRequest, steps: &mut u64| {
            publisher.prepare_newtype(request, steps)
        };
        let mut vm = if compiled {
            Interpreter::from_iir_for_comptime(
                &graph,
                Budget {
                    steps: 10_000_000,
                    ..Default::default()
                },
            )
        } else {
            Interpreter::from_iir_for_comptime_tree(
                &graph,
                Budget {
                    steps: 10_000_000,
                    ..Default::default()
                },
            )
        }
        .unwrap()
        .with_struct_builder(&structs)
        .with_enum_builder(&enums)
        .with_newtype_builder(&newtypes);
        let first = vm.invoke_instance(&build, vec![]).unwrap();
        let second = vm.invoke_instance(&build, vec![]).unwrap();
        assert_ne!(first, second);
        for subject in [first, second] {
            assert_eq!(
                vm.invoke_instance(&inspect, vec![subject]).unwrap(),
                Value::Bool(true)
            );
        }
        if compiled {
            assert!(vm.bytecode_invocations() > 0);
        }
        drop(vm);
        let (published, _) = publisher.finish();
        assert_eq!(published.structs.len(), 2);
        assert_eq!(published.enums.len(), 2);
        assert_eq!(published.newtypes.len(), 2);
    }
    assert_eq!(graph, baseline);
}

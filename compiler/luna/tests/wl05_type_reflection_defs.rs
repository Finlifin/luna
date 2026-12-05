//! Wishlist 05 (`WL-05-01..22`) end-to-end tests:
//! - `Type.*` layout / ABI / identity queries & negative `IllFormed`/bit-alignment guards
//! - `Type.vars.{Closure, EffectRow, ErrorRow, ReachSet, Any}` & canonical `Type.predicates.*`
//! - Anonymous record `Ps` (`is_anonymous_record`, `has_field`, `FieldType`, `reflect_record`)
//! - Structured `meta.reflection` (`StructInfo`, `RecordInfo`, `EnumInfo`, `NewtypeInfo`,
//!   `FunctionInfo`, `AttributeInfo`, `TypeRepr`, `has_padding`, `is_zst`, `explicit_align`,
//!   `stable_since`, cyclic `*Node` `type_id`)
//! - Transactional `meta.definitions` builders (`TryBuild -> !BuildErr Type`, rollback isolation,
//!   plus overlay validation of newly added builder & `meta.data.float` modules)
//! - `meta.data` container completeness (`List`, `Map`, `Set`, `Object`, `Integer`, `Float`) with
//!   strict comptime `self` value-ref semantics (zero comptime pointers).

#[path = "support/sysroot_execution.rs"]
#[allow(dead_code)]
mod sysroot;

use comptime_interpretor::Value;
use luna::{
    cli::{self, Command},
    frontend::{self, Artifact},
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

fn copy_dir_recursive(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target);
        } else {
            std::fs::copy(&path, &target).unwrap();
        }
    }
}

/// Compile and invoke `entry` against a temporary sysroot copy where `library/meta/lib.fl`
/// includes the pending WL-05 re-exports (since `library/meta/lib.fl` is owned by another track).
fn invoke_with_overlay_meta_exports(source: &str, entry: &str) -> Result<Value, String> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let base =
        std::env::temp_dir().join(format!("luna-wl05-overlay-{}-{}", std::process::id(), id));
    let sysroot_dir = base.join("library");
    let src_library = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library");
    copy_dir_recursive(&src_library, &sysroot_dir);

    let meta_lib_path = sysroot_dir.join("meta/lib.fl");
    let mut meta_lib = std::fs::read_to_string(&meta_lib_path).unwrap();
    meta_lib.push_str(
        r#"
use data.float as data_float;
use reflection_impl.items as reflection_items;
use definitions.{
    common as def_common,
    functions as def_functions,
    impls as def_impls,
    modules as def_modules,
    traits as def_traits,
    type_aliases as def_type_aliases,
    unions as def_unions,
}

pub use data_float.Float;
pub use integer.DataErr;
pub use list.{IndexedItem, ListPair};
pub use def_common.{AssocItemSpec, AttributeSpec, BuildErr, ClauseSpec, ItemHandle, ParamSpec};
pub use def_functions.FunctionBuilder;
pub use def_impls.ImplBuilder;
pub use def_modules.ModuleBuilder;
pub use def_traits.TraitBuilder;
pub use def_type_aliases.TypeAliasBuilder;
pub use def_unions.UnionBuilder;
pub use structure.{
    AttributeArg,
    AttributeInfo,
    LayoutErr,
    NewtypeInfo,
    TypeRepr,
    Visibility,
    attributes_of,
    get_attribute,
    reflect_bits_enum,
    reflect_newtype,
    reflect_symbol_enum,
};
pub use reflection_items.{
    AssocItemInfo,
    AssocItemKind,
    ClauseInfo,
    ClauseKind,
    ContractInfo,
    ExportInfo,
    ExportKind,
    FunctionInfo,
    FunctionStage,
    ImplInfo,
    ModuleInfo,
    ParamInfo,
    TraitInfo,
    TraitPhaseKind,
    TupleInfo,
    UnionFieldInfo,
    UnionInfo,
    reflect_function,
    reflect_impls_of,
    reflect_module,
    reflect_trait,
    reflect_tuple,
    reflect_union,
};
"#,
    );
    std::fs::write(&meta_lib_path, meta_lib).unwrap();

    let source_path = base.join("main.fl");
    std::fs::write(&source_path, source).unwrap();

    let Command::Check(options) = cli::parse([
        "check".into(),
        source_path.into_os_string(),
        "--sysroot".into(),
        sysroot_dir.into_os_string(),
        "--build-target".into(),
        "x86_64".into(),
        "linux".into(),
        "64".into(),
    ])
    .unwrap() else {
        panic!("check command")
    };
    let result = frontend::invoke_comptime(&options, entry, 10_000_000, None, None);
    let _ = std::fs::remove_dir_all(&base);
    result
}

fn compile_with_overlay_meta_exports(source: &str) -> Result<PathBuf, String> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let base =
        std::env::temp_dir().join(format!("luna-wl05-compile-{}-{}", std::process::id(), id));
    let sysroot_dir = base.join("library");
    let src_library = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library");
    copy_dir_recursive(&src_library, &sysroot_dir);
    let source_path = base.join("main.fl");
    std::fs::write(&source_path, source).unwrap();
    let Command::Check(options) = cli::parse([
        "check".into(),
        source_path.clone().into_os_string(),
        "--sysroot".into(),
        sysroot_dir.into_os_string(),
        "--build-target".into(),
        "x86_64".into(),
        "linux".into(),
        "64".into(),
    ])
    .unwrap() else {
        panic!("check command")
    };
    let compiled = frontend::compile(&options);
    let _ = std::fs::remove_dir_all(&base);
    match compiled {
        Ok(Artifact::Nir(_)) => Ok(source_path),
        Ok(_) => Err("expected NIR artifact".to_string()),
        Err(err) => Err(err.to_string()),
    }
}

#[test]
fn type_layout_abi_alignment_stability_and_cyclic_type_id_work_end_to_end() {
    let source = r#"
        struct Empty {}

        struct Padded {
            a: u8,
            b: u64,
            c: u8,
        }

        struct Tight {
            a: u32,
            b: u32,
        }

        ^attrs.packed.byte
        struct BytePacked {
            a: u8,
            b: u64,
        }

        ^attrs.packed.bit
        struct BitFlags {
            low: BitVec<5>,
            high: BitVec<3>,
        }

        ^attrs.layout.align(16)
        struct Aligned16 {
            x: u8,
        }

        ^attrs.stable_since("0.1.0")
        struct StablePair {
            left: u32,
            right: u32,
        }

        struct Node {
            value: u32,
            next: ?*Node,
        }

        newtype Meter = u64;

        comptime fn run() -> u64 {
            let empty_ok = Empty.is_zst()
                and not Empty.has_padding()
                and Type.size_of(Empty) == 0;
            let padded_ok = not Padded.is_zst()
                and Padded.has_padding()
                and Type.size_of(Padded) == 24
                and Type.align_of(Padded) == 8
                and Type.stride_of(Padded) == 24
                and Type.field_offset_of(Padded, .a) == 0
                and Type.field_offset_of(Padded, .b) == 8
                and Type.field_offset_of(Padded, .c) == 16;
            let tight_ok = not Tight.has_padding()
                and Type.size_of(Tight) == 8
                and Type.stride_of(Tight) == 8;
            let packed_ok = BytePacked.is_byte_packed()
                and not BytePacked.is_bit_packed()
                and not BytePacked.has_padding()
                and Type.size_of(BytePacked) == 9
                and Type.align_of(BytePacked) == 1
                and Type.field_offset_of(BytePacked, .b) == 1
                and (BytePacked.repr_of() matches .byte_packed);
            let bit_ok = BitFlags.is_bit_packed()
                and not BitFlags.is_byte_packed()
                and not BitFlags.has_padding()
                and Type.bit_width_of(BitFlags) == 8
                and (BitFlags.repr_of() match {
                    .bit_packed(w) => w == 8,
                    _ => false,
                });
            let align_ok = Type.align_of(Aligned16) == 16
                and Type.size_of(Aligned16) == 16
                and Aligned16.has_padding()
                and (Aligned16.explicit_align() match {
                    v? => v == 16,
                    null => false,
                })
                and (Aligned16.repr_of() match {
                    .custom_aligned(a) => a == 16,
                    _ => false,
                });
            let stable_ok = StablePair.stable_since() match {
                ver? => ver == "0.1.0",
                null => false,
            };
            let meter_ok = not Meter.has_padding()
                and (Meter.repr_of() match {
                    .transparent(inner) => inner == u64,
                    _ => false,
                });
            let id_node_a = Node.type_id();
            let id_node_b = meta.type_id(Node);
            let id_tight = Tight.type_id();
            let id_stable = StablePair.type_id();
            let id_ok = id_node_a == id_node_b
                and id_node_a != 0
                and id_node_a != id_tight
                and id_stable != 0
                and id_stable != id_tight;
            var code: u64 = 0;
            if not empty_ok { code = code + 1; }
            if not padded_ok { code = code + 2; }
            if not tight_ok { code = code + 4; }
            if not packed_ok { code = code + 8; }
            if not bit_ok { code = code + 16; }
            if not align_ok { code = code + 32; }
            if not stable_ok { code = code + 64; }
            if not meter_ok { code = code + 128; }
            if not id_ok { code = code + 256; }
            code
        }
    "#;
    assert_eq!(
        sysroot::invoke(source, "run"),
        Ok(Value::UnsignedInteger(0))
    );
}

#[test]
fn layout_queries_reject_comptime_only_types_and_unaligned_bit_fields() {
    for bad_ty in ["Integer", "Type", "meta.Object", "meta.List<u32>"] {
        for query in ["size_of", "align_of", "stride_of", "bit_width_of"] {
            let src = format!("comptime fn run() -> usize {{ Type.{query}({bad_ty}) }}");
            assert!(
                sysroot::invoke(&src, "run").is_err(),
                "Type.{query}({bad_ty}) must fail as IllFormed"
            );
        }
    }

    let unaligned_bit_field = r#"
        ^attrs.packed.bit
        struct Flags {
            valid: bool,
            mode: u8,
        }
        comptime fn run() -> usize {
            Type.field_offset_of(Flags, .mode)
        }
    "#;
    assert!(
        sysroot::invoke(unaligned_bit_field, "run").is_err(),
        "bit-aligned field at bit offset 1 must fail byte offset query"
    );

    let missing_field = r#"
        struct Pair { a: u8, b: u32 }
        comptime fn run() -> usize {
            Type.field_offset_of(Pair, .nope)
        }
    "#;
    assert!(sysroot::invoke(missing_field, "run").is_err());
}

#[test]
fn type_vars_all_five_slots_including_reach_set_and_ptc_boundary_isolation() {
    let source = r#"
        fn accept_all_five(x: T) -> T
        where
            T: Type,
            c: Type.vars.Closure,
            ef: Type.vars.EffectRow,
            er: Type.vars.ErrorRow,
            rs: Type.vars.ReachSet,
            a: Type.vars.Any
        {
            x
        }

        fn forward_all_five(x: T) -> T
        where
            T: Type,
            c: Type.vars.Closure,
            ef: Type.vars.EffectRow,
            er: Type.vars.ErrorRow,
            rs: Type.vars.ReachSet,
            a: Type.vars.Any
        {
            accept_all_five<T, c, ef, er, rs, a>(x)
        }

        const REACH_CANONICAL: Type = Type.vars.ReachSet;
        const REACH_ALIAS: Type = Type.vars.Reachability;

        comptime fn run() -> bool {
            let expr_val = Type.vars.ReachSet;
            let vars_match = Type.predicates.eq(REACH_CANONICAL, REACH_ALIAS)
                and expr_val == Type.vars.ReachSet
                and Type.predicates.eq(Type.vars.Closure, Type.vars.Closure)
                and not Type.predicates.eq(Type.vars.EffectRow, Type.vars.ErrorRow);
            let long_preds = Type.predicates.is_boolean(bool)
                and Type.predicates.is_integer(i32)
                and Type.predicates.is_signed_integer(i32)
                and not Type.predicates.is_unsigned_integer(i32)
                and Type.predicates.is_unsigned_integer(u64)
                and Type.predicates.is_floating_point(f64)
                and Type.predicates.is_char(char)
                and Type.predicates.is_symbol(Symbol)
                and Type.predicates.is_pointer(*u8)
                and Type.predicates.is_tuple(Tuple<u8, bool>)
                and Type.predicates.is_function(fn(u32) -> bool);
            vars_match and long_preds
        }
    "#;
    assert_eq!(sysroot::invoke(source, "run"), Ok(Value::Bool(true)));

    // Unknown Type.vars slot must fail cleanly.
    let bad_var = r#"
        const BAD: Type = Type.vars.HeapState;
        comptime fn run() -> bool { true }
    "#;
    assert!(sysroot::compile(bad_var).is_err());

    // Strict PTC vs program-verification boundary: heap/aliasing predicates are forbidden in Type.predicates.
    for forbidden in [
        "Type.predicates.is_valid_heap_ptr(*u8)",
        "Type.predicates.is_aliased(*u8)",
        "Type.predicates.live_allocations(u8)",
    ] {
        let bad_ptc = format!("comptime fn run() -> bool {{ {forbidden} }}");
        assert!(
            sysroot::compile(&bad_ptc).is_err(),
            "{forbidden} must be rejected at the PTC boundary"
        );
    }

    // Comptime pointer receiver `*self` / `.ref` must be rejected.
    let bad_comptime_ptr = r#"
        struct Boxed { x: Integer }
        impl Boxed {
            comptime fn bad(*self) -> Integer {
                self.x.*
            }
        }
        comptime fn run() -> Integer {
            let b = Boxed { x: 1 };
            b.bad()
        }
    "#;
    assert!(sysroot::compile(bad_comptime_ptr).is_err());
}

#[test]
fn anonymous_record_occurrence_typing_and_structured_reflection_work() {
    let source = r#"
        fn read_id_or_default(...row: Ps) -> u64
        where
            Ps: Type,
            requires Type.predicates.is_anonymous_record(Ps)
        {
            inline if Type.predicates.has_field(Ps, .id) {
                inline if Type.predicates.eq(meta.structs.FieldType(Ps, .id), u64) {
                    row.id
                } else {
                    0
                }
            } else {
                0
            }
        }

        fn run() -> u64 {
            let a = read_id_or_default { id: 42u64, active: true };
            let b = read_id_or_default { active: true };
            let c = read_id_or_default { id: true };
            a + b + c
        }

        comptime fn capture_record_type(...row: Ps) -> Type where Ps {
            let _ = row;
            Ps
        }

        comptime fn check_record_info() -> bool {
            let rec_ty = capture_record_type { id: 0u64, flag: true };
            let field_ty_ok = Type.predicates.FieldType(rec_ty, .id) match {
                ty? => ty == u64,
                null => false,
            };
            let is_rec = Type.predicates.is_anonymous_record(rec_ty)
                and Type.predicates.has_field(rec_ty, .id)
                and not Type.predicates.has_field(rec_ty, .missing)
                and field_ty_ok;
            let info_ok = meta.reflection.reflect_record(rec_ty) match {
                info! => {
                    let id_field_ok = info.field_by_name(.id) match {
                        f? => f.FieldType() == u64 and f.index() == 0,
                        null => false,
                    };
                    let missing_ok = info.field_by_name(.missing) match {
                        _? => false,
                        null => true,
                    };
                    info.Subject() == rec_ty
                        and info.field_count() == 2
                        and id_field_ok
                        and missing_ok
                        and info.field_offset_of(.id) == 0
                },
                error _ => false,
            };
            let reject_non_record = meta.reflection.reflect_record(u64) match {
                _! => false,
                error err => err matches .NotRecord,
            };
            is_rec and info_ok and reject_non_record
        }
    "#;
    assert_eq!(sysroot::run(source), Value::UnsignedInteger(42));
    assert_eq!(
        sysroot::invoke(source, "check_record_info"),
        Ok(Value::Bool(true))
    );
}

#[test]
fn structured_reflection_works_end_to_end() {
    let source = r#"
        ^attrs.stable_since("1.2.3")
        ^attrs.layout.align(8)
        struct User {
            id: u64,
            active: bool,
        }

        enum Status {
            idle,
            code(u8),
            failed { reason: u16 },
        }

        enum WireCmd {
            .base_type Symbol,
            .discrete_tag true,
            ping = .wire_ping,
            pong = .wire_pong,
        }

        newtype UserId = u64;

        comptime fn run() -> bool {
            let struct_ok = meta.reflection.reflect_struct(User) match {
                info! => {
                    let id_ok = info.field_by_name(.id) match {
                        f? => f.FieldType() == u64,
                        null => false,
                    };
                    let align_ok = info.explicit_align() match {
                        a? => a == 8,
                        null => false,
                    };
                    let attrs_ok = info.attributes().length() >= 2;
                    info.Subject() == User and info.field_count() == 2 and id_ok and align_ok and attrs_ok
                },
                error _ => false,
            };

            let enum_ok = meta.reflection.reflect_enum(Status) match {
                info! => {
                    let code_ok = info.variant_by_name(.code) match {
                        v? => (v.kind() matches .tuple) and v.field_count() == 1,
                        null => false,
                    };
                    info.Subject() == Status and info.variant_count() == 3 and code_ok
                },
                error _ => false,
            };

            let sym_enum_ok = meta.reflect_symbol_enum(WireCmd) match {
                info! => (info.encoding() matches .symbol_enum)
                    and (info.variants()[0].symbol_code() match {
                        c? => c == .wire_ping,
                        null => false,
                    }),
                error _ => false,
            };

            let newtype_ok = meta.reflect_newtype(UserId) match {
                info! => info.Subject() == UserId and info.UnderlyingType() == u64,
                error _ => false,
            };

            let fn_ok = meta.reflect_function(fn(u32) -> bool) match {
                info! => not info.is_comptime() and not info.is_unsafe(),
                error _ => false,
            };

            let attr_ok = meta.get_attribute(User, .__flurry_stable_since) match {
                attr? => attr.as_str() match {
                    s? => s == "1.2.3",
                    null => false,
                },
                null => false,
            };

            struct_ok and enum_ok and sym_enum_ok and newtype_ok and fn_ok and attr_ok
        }
    "#;
    assert_eq!(
        invoke_with_overlay_meta_exports(source, "run"),
        Ok(Value::Bool(true))
    );
}

#[test]
fn transactional_builders_validate_and_rollback_end_to_end() {
    let source = r#"
        struct User {
            id: u64,
            active: bool,
        }

        comptime fn run() -> bool {
            var bad_sb = meta.StructBuilder.new(.name = .DupTest);
            bad_sb.add_field(.id, u32);
            bad_sb.add_field(.id, u64);
            let dup_rejected = bad_sb.TryBuild() match {
                _! => false,
                error err => err matches .DuplicateField,
            };

            var reserved_sb = meta.StructBuilder.new(.name = .__flurry_reserved);
            reserved_sb.add_field(.x, u8);
            let reserved_rejected = reserved_sb.TryBuild() match {
                _! => false,
                error err => err matches .ReservedName,
            };

            -- After failed TryBuild, a clean TryBuild in the same invocation succeeds atomically
            var good_sb = meta.StructBuilder.new(.name = .CleanPoint);
            let snap = good_sb;
            good_sb.add_field(.x, u32);
            good_sb.add_field(.y, u32);
            let good_ok = good_sb.TryBuild() match {
                ty! => ty.struct_field_names().length() == 2,
                error _ => false,
            };
            let snap_ok = snap.TryBuild() match {
                ty! => ty.struct_field_names().length() == 0,
                error _ => false,
            };

            var bad_eb = meta.EnumBuilder.new(.name = .BadEnum);
            bad_eb.add_unit(.a);
            bad_eb.add_unit(.a);
            let enum_dup_rejected = bad_eb.TryBuild() match {
                _! => false,
                error err => err matches .DuplicateVariant,
            };

            var sym_eb = meta.EnumBuilder.new(.name = .SymEnum);
            sym_eb.add_unit(.open);
            sym_eb.add_unit(.closed);
            let sym_dup_code = sym_eb.TryBuildSymbol([.same, .same]) match {
                _! => false,
                error err => err matches .InvalidSymbolCode,
            };
            let sym_ok = sym_eb.TryBuildSymbol([.wire_open, .wire_closed]) match {
                ty! => ty.enum_symbol_values().length() == 2 and ty.enum_symbol_values()[0] == .wire_open,
                error _ => false,
            };

            var bad_ub = meta.UnionBuilder.new(.name = .EmptyU);
            let empty_union_rejected = bad_ub.Build() match {
                _! => false,
                error err => err matches .EmptyUnion,
            };

            var alias_b = meta.TypeAliasBuilder.new(.MyAlias);
            alias_b.set_target(User);
            let alias_ok = alias_b.EvalType() match {
                ty! => ty == User,
                error _ => false,
            };

            var tb = meta.TraitBuilder.new(.BadTrait);
            tb.add_method(meta.FunctionBuilder.new(.step, void));
            tb.add_method(meta.FunctionBuilder.new(.step, void));
            let trait_dup_rejected = tb.Build() match {
                _! => false,
                error err => err matches .DuplicateMethod,
            };

            var nt_ok_builder = meta.NewtypeBuilder.new(u32, .name = .Tag);
            let nt_ok = nt_ok_builder.TryBuild() match {
                ty! => ty.NewtypeRepresentation() == u32,
                error _ => false,
            };

            dup_rejected
                and reserved_rejected
                and good_ok
                and snap_ok
                and enum_dup_rejected
                and sym_dup_code
                and sym_ok
                and empty_union_rejected
                and alias_ok
                and trait_dup_rejected
                and nt_ok
        }
    "#;
    assert_eq!(
        invoke_with_overlay_meta_exports(source, "run"),
        Ok(Value::Bool(true))
    );
}

#[test]
fn meta_data_containers_integer_and_float_work_end_to_end() {
    let source = r#"
        comptime fn run() -> u64 {
            var xs = meta.List<Integer>.empty();
            let xs_empty_snap = xs;
            xs.append(3);
            xs.prepend(1);
            let inserted = xs.insert(1, 2);
            xs.reverse_in_place();
            let rev_first = xs.first() match { v? => v == 3, null => false };
            xs.sort_in_place();
            let sorted_ok = xs.length() == 3 and xs[0] == 1 and xs[1] == 2 and xs[2] == 3;
            let popped = xs.pop() match { v? => v == 3, null => false };
            xs.retain(|v| v == 2);
            let list_ok = xs_empty_snap.is_empty()
                and inserted
                and rev_first
                and sorted_ok
                and popped
                and xs.contains(2)
                and not xs.contains(1)
                and (xs.index_of(2) match { i? => i == 0, null => false })
                and xs.enumerate().length() == 1
                and xs.zip<bool>([true, false]).length() == 1;

            var m = meta.Map<Symbol, Integer>.empty();
            let v1 = m.get_or_insert(.k, 7);
            let v2 = m.get_or_insert(.k, 99);
            var seen_order: Integer = 0;
            m.foreach(|k, v| {
                seen_order = seen_order + v;
                assumes k == .k and seen_order == 7;
            });
            var m2 = meta.Map<Symbol, Integer>.empty();
            m2.insert(.other, 3);
            m.extend_with(m2);
            let map_ok = v1 == 7 and v2 == 7 and m.length() == 2
                and (m.get(.other) match { v? => v == 3, null => false });

            var s1 = meta.Set<Integer>.from_list([1, 2]);
            let s2 = meta.Set<Integer>.from_list([2, 3]);
            let sym_diff = s1.symmetric_difference(s2);
            let set_ok = sym_diff.contains(1)
                and not sym_diff.contains(2)
                and sym_diff.contains(3)
                and meta.Set<Integer>.from_list([1]).is_subset_of(s1);

            var obj = meta.Object.empty();
            let obj_snap = obj;
            obj.push(10, .key = .a);
            obj.push(20, .key = .b);
            let obj_replaced = obj.set_at(0, 99);
            let obj_removed = obj.remove_at(1);
            let obj_ok = obj_snap.is_empty()
                and obj_replaced
                and obj_removed
                and obj.length() == 1
                and (obj.key_at(0) match { k? => k == .a, null => false })
                and (obj.value_at<Integer>(0) match { v? => v == 99, null => false });

            let pow_ok = (2.pow(10) match { v! => v == 1024, error _ => false })
                and (0.pow(0) match { v! => v == 1, error _ => false })
                and (2.pow(-1) match { _! => false, error e => e matches .DomainOverflow });
            let int_ok = pow_ok
                and 3.min(9) == 3
                and 3.max(9) == 9
                and 0.bit_length() == 0
                and 255.bit_length() == 8
                and (10.checked_div_trunc(0) match { _! => false, error e => e matches .DivisionByZero });

            let float_ok = meta.Float.from_integer(42) match {
                f! => {
                    let doubled = f.add(f);
                    let div_zero = f.div(meta.Float.from_integer(0) match {
                        z! => z,
                        error _ => f,
                    }) match {
                        _! => false,
                        error e => e matches .DivisionByZero,
                    };
                    f.is_finite() and not f.is_nan() and doubled.is_finite() and div_zero
                },
                error _ => false,
            };

            var code: u64 = 0;
            if not list_ok { code = code + 1; }
            if not map_ok { code = code + 2; }
            if not set_ok { code = code + 4; }
            if not obj_ok { code = code + 8; }
            if not int_ok { code = code + 16; }
            if not float_ok { code = code + 32; }
            code
        }
    "#;
    assert_eq!(
        invoke_with_overlay_meta_exports(source, "run"),
        Ok(Value::UnsignedInteger(0))
    );
    // Also verify base sysroot without overlay still compiles and runs cleanly.
    let smoke = r#"
        comptime fn run() -> bool {
            var xs: meta.List<Integer> = [3, 1, 2];
            xs.sort_in_place();
            xs.contains(2) and 2.pow(8) match { v! => v == 256, error _ => false }
        }
    "#;
    assert!(compile_with_overlay_meta_exports(smoke).is_ok());
    assert_eq!(sysroot::invoke(smoke, "run"), Ok(Value::Bool(true)));
}

//! Stage 2 sysroot elaboration tests for memory views, `AsCell` target-guided
//! adaptation, atomic/variadic memory effects, conditional `outcomes`, `&r T`
//! reachability qualifiers, `spec fn` trait methods, and contract boundaries.
#[path = "support/sysroot_execution.rs"]
mod sysroot;

use nir::program::{ContractBoundary, ExprKind as K, OutcomeContract};

#[test]
fn memory_views_effects_outcomes_and_reachability_elaborate_with_real_sysroot() {
    let source = r#"
        struct Counters {
            left: i32,
            right: i32,

            pub fn clear_right(*self)
            where outcomes write(self.right)
            {
                self.right.* = 0;
            }
        }

        struct PointerBox {
            pointer: *i32,

            pub fn pointer_value(*self) -> &self.pointer.* *i32
            where outcomes read(self.pointer)
            {
                self.pointer.*
            }
        }

        pub fn set_if_zero(target: *i32, value: i32)
        where outcomes modify(target)
        {
            if target.* == 0 {
                target.* = value;
            }
        }

        static total: i32 = 0;

        pub fn bump_total()
        where outcomes read(total'cell) and write(total'cell)
        {
            total += 1;
        }

        pub fn write_through_ptr_slot(target_ptr: **i32)
        where outcomes read(target_ptr) and write(target_ptr.*)
        {
            target_ptr.*.* = 9;
        }

        pub fn multi_views(a: *i32, b: *i32, s: str, sl: Slice<i32>)
        where
            requires:disjoint separated(a, b),
            outcomes read(a, b, s, sl, .constant) and write(a) and system()
        {
            assumes:still_sep separated(a, b);
            let _ = a.* + b.*;
        }

        pub fn longer(a: str, b: str) -> &a &b str {
            if a.len() > b.len() { a } else { b }
        }

        pub fn longer_grouped(a: str, b: str) -> &(a, b) str {
            if a.len() > b.len() { a } else { b }
        }

        pub fn conditional_contract(target: *i32, flag: bool)
        where outcomes
            case:fast flag => read(target),
            case:slow else => modify(target) and kill(target)
        {
            if flag {
                let _ = target.*;
            } else {
                target.* = 1;
            }
        }

        pub fn local_reach_binding(a: *i32) -> &a *i32 {
            let p: &a *i32 = a;
            p
        }

        fn private_helper(a: *i32) -> i32 {
            a.*
        }

        pub trait Effectful {
            spec fn op_effect(self) -> MemoryEffect;
            fn run(*self);
        }

        struct UnitWorker {}
        impl Effectful for UnitWorker {
            spec fn op_effect(self) -> MemoryEffect {
                empty_effect()
            }
            fn run(*self) {}
        }

        fn run() -> i32 {
            0
        }
    "#;

    let pkg = sysroot::compile(source).expect("real-sysroot memory specs should elaborate");

    // 1. Visibility boundaries recorded accurately.
    let longer_id = sysroot::source_function(&pkg, "longer");
    assert_eq!(
        pkg.contract_boundaries.get(&longer_id),
        Some(&ContractBoundary::Public)
    );
    let private_id = sysroot::source_function(&pkg, "private_helper");
    assert!(!pkg.contract_boundaries.contains_key(&private_id));

    // 2. Return reachability targets elaborated for both `&a &b` and `&(a, b)`.
    let longer_fn = pkg
        .functions
        .iter()
        .find(|f| f.interface.declaration == longer_id)
        .unwrap();
    assert_eq!(longer_fn.interface.result_reachability.len(), 2);

    let grouped_id = sysroot::source_function(&pkg, "longer_grouped");
    let grouped_fn = pkg
        .functions
        .iter()
        .find(|f| f.interface.declaration == grouped_id)
        .unwrap();
    assert_eq!(grouped_fn.interface.result_reachability.len(), 2);

    // 3. Conditional outcomes preserve labels and arm count.
    let cond_id = sysroot::source_function(&pkg, "conditional_contract");
    let cond_fn = pkg
        .functions
        .iter()
        .find(|f| f.interface.declaration == cond_id)
        .unwrap();
    let Some(OutcomeContract::Conditional { cases, .. }) = &cond_fn.interface.outcomes else {
        panic!(
            "expected conditional outcomes, got {:?}",
            cond_fn.interface.outcomes
        );
    };
    assert_eq!(cases.len(), 2);
    assert_eq!(cases[0].label.as_deref(), Some("fast"));
    assert!(cases[0].condition.is_some());
    assert_eq!(cases[1].label.as_deref(), Some("slow"));
    assert!(cases[1].condition.is_none());

    // 4. Predicate labels preserved for `requires:disjoint` and `assumes:still_sep`.
    let labels: Vec<&str> = pkg
        .safety_contracts
        .predicate_labels
        .values()
        .map(String::as_str)
        .collect();
    assert!(labels.contains(&"disjoint"), "labels: {labels:?}");
    assert!(labels.contains(&"still_sep"), "labels: {labels:?}");

    // 5. Local `let p: &a *i32 = a;` lowers to `K::AssertReachability`.
    let reach_id = sysroot::source_function(&pkg, "local_reach_binding");
    let reach_fn = pkg
        .functions
        .iter()
        .find(|f| f.interface.declaration == reach_id)
        .unwrap();
    let mut saw_assert_reach = false;
    let mut fuel = 10_000usize;
    nir::visit::expression(&reach_fn.body, &mut fuel, |e, _| {
        if matches!(e.kind, K::AssertReachability { .. }) {
            saw_assert_reach = true;
        }
        Ok(())
    })
    .unwrap();
    assert!(
        saw_assert_reach,
        "expected K::AssertReachability in local_reach_binding"
    );

    // 6. Trait `spec fn` method recorded with `is_spec = true`.
    let effectful = pkg
        .traits
        .iter()
        .find(|t| t.declaration.package == 0 && t.name == "Effectful")
        .expect("Effectful trait");
    let op_effect = effectful
        .methods
        .iter()
        .find(|m| m.name == "op_effect")
        .expect("op_effect method");
    assert!(op_effect.is_spec);
}

#[test]
fn rejects_non_as_cell_scalar_without_cell_fallback() {
    let non_as_cell = r#"
        pub fn bad_scalar(x: i32)
        where outcomes read(x)
        {}
    "#;
    let err = sysroot::compile(non_as_cell).unwrap_err();
    assert!(
        err.contains("AsCell") || err.contains("'cell"),
        "expected AsCell rejection, got: {err}"
    );
}

#[test]
fn rejects_cell_on_rvalue_temporary() {
    let rvalue_cell = r#"
        pub fn bad_rvalue(x: i32)
        where outcomes read((x + 1)'cell)
        {}
    "#;
    let err = sysroot::compile(rvalue_cell).unwrap_err();
    assert!(
        err.contains("'cell") && err.contains("temporary"),
        "expected rvalue 'cell rejection, got: {err}"
    );
}

#[test]
fn rejects_refcell_on_non_pointer() {
    let non_ptr_refcell = r#"
        pub fn bad_refcell(x: i32)
        where outcomes read(x'refcell)
        {}
    "#;
    let err = sysroot::compile(non_ptr_refcell).unwrap_err();
    assert!(
        err.contains("'refcell") && err.contains("pointer"),
        "expected non-pointer 'refcell rejection, got: {err}"
    );
}

#[test]
fn rejects_unknown_memory_root_symbol() {
    let bad_root = r#"
        pub fn bad_root()
        where outcomes read(.bogus_root)
        {}
    "#;
    let err = sysroot::compile(bad_root).unwrap_err();
    assert!(
        err.contains("unknown memory root"),
        "expected unknown root rejection, got: {err}"
    );
}

#[test]
fn rejects_or_operator_on_memory_effects() {
    let bad_or = r#"
        pub fn bad_or(a: *i32, b: *i32)
        where outcomes read(a) or write(b)
        {}
    "#;
    let err = sysroot::compile(bad_or).unwrap_err();
    assert!(
        err.contains("MemoryEffect") || err.contains("and"),
        "expected MemoryEffect `or` rejection, got: {err}"
    );
}

#[test]
fn rejects_non_final_else_in_conditional_outcomes() {
    let bad_else = r#"
        pub fn bad_else(a: *i32, flag: bool)
        where outcomes
            case else => read(a),
            case flag => write(a)
        {}
    "#;
    let err = sysroot::compile(bad_else).unwrap_err();
    assert!(
        err.contains("else") && err.contains("final"),
        "expected non-final `else` rejection, got: {err}"
    );
}

#[test]
fn rejects_non_spec_impl_for_spec_trait_method() {
    let bad_trait_impl = r#"
        pub trait SpecOnly {
            spec fn eff(self) -> MemoryEffect;
        }
        struct S {}
        impl SpecOnly for S {
            fn eff(self) -> MemoryEffect {
                empty_effect()
            }
        }
    "#;
    let err = sysroot::compile(bad_trait_impl).unwrap_err();
    assert!(
        err.contains("spec fn"),
        "expected spec fn impl mismatch rejection, got: {err}"
    );
}

#[test]
fn rejects_spec_fn_call_in_runtime_code() {
    let runtime_spec_call = r#"
        fn bad_runtime(a: *i32) {
            let _ = read(a);
        }
    "#;
    let err = sysroot::compile(runtime_spec_call).unwrap_err();
    assert!(
        err.contains("spec"),
        "expected runtime spec call rejection, got: {err}"
    );
}

#[test]
fn open_trait_method_inherits_outcomes_and_auto_splice_stays_pure() {
    let source = r#"
        struct Addr {
            raw: Array<u16, 8>,
            pub const ZERO: Addr = Addr { raw: [0, 0, 0, 0, 0, 0, 0, 0] };
        }

        pub trait PureOpen {
            spec fn op_effect() -> MemoryEffect {
                empty_effect()
            }
            fn run(comptime tag: u8, x: i64) -> i64
            where
                outcomes Self.as(PureOpen).op_effect();
        }

        struct ImplA {}
        impl PureOpen for ImplA {
            fn run(comptime tag: u8, x: i64) -> i64 {
                x + tag.as(i64)
            }
        }

        pure fn use_const_and_open(flag: bool, x: i64) -> i64 {
            if flag {
                let a = Addr.ZERO;
                let _ = a;
                return 0;
            }
            ImplA.as(PureOpen).run(7u8, x)
        }

        pub fn main() -> i32 {
            let _ = use_const_and_open(false, 1);
            0i32
        }
    "#;
    sysroot::compile(source).expect("pure fn calling auto-splice and open trait method inheriting empty_effect should compile");

    let impure_override = r#"
        pub trait OpenEff {
            spec fn op_effect() -> MemoryEffect {
                empty_effect()
            }
            fn run(comptime tag: u8, x: i64) -> i64
            where
                outcomes Self.as(OpenEff).op_effect();
        }

        struct ImpureImpl {}
        impl OpenEff for ImpureImpl {
            spec fn op_effect() -> MemoryEffect {
                system()
            }
            fn run(comptime tag: u8, x: i64) -> i64 {
                x + tag.as(i64)
            }
        }

        pure fn bad_pure(x: i64) -> i64 {
            ImpureImpl.as(OpenEff).run(1u8, x)
        }
    "#;
    let err = sysroot::compile(impure_override).unwrap_err();
    assert!(
        err.contains("E7301") || err.contains("system()"),
        "expected E7301 when open trait impl overrides op_effect() to system(), got: {err}"
    );
}

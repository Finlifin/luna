//! Regression tests for Wave 5 frontend soundness fixes in `fcu` and `fcu_elab`:
//! - Issue 0091: Conditional `Copy`/`Linear`/`Drop` trait impl lookups verify generic type
//!   arguments and `where` constraints (`Fcu::type_satisfies_trait_impl`, `sigs::is_type_linear`).
//! - Issue 0092: `OptionCase` impl lookup (`resolve_option_case_impl`, `has_option_case_impl`,
//!   `has_option_case_impl_with_env`) verifies `hdr.clauses` constraints.
//! - Issue 0096: Pattern destructuring through `*PackedStruct` (`^attrs.packed.byte` and
//!   `^attrs.packed.bit`) enforces `E2211`.
//! - Issue 0099: Trait-impl method conformance enforces safety (`unsafe fn` cannot implement safe
//!   trait `fn`), purity (`pure fn` trait method requires `pure`), and forbids extra stronger
//!   `requires` bounds.
//! - Issue 0106: Postfix `.*` rejects concrete non-pointer operands (`i32`, `usize`, `struct`,
//!   `str`) on both rvalue deref and assignment LHS (`E2224`).
//! - Issue 0108: Pre-existing closure mutating an outer local marks it `ADDRESS_TAKEN`,
//!   invalidating occurrence narrowing across closure calls and match guards (`E2224`).

use ast_lowering::lower_to_hir;
use fcu::{DeclKind, Fcu, PackageId, ThreadId};
use fcu_elab::{collect_package_check_roots, elaborate_and_check_fcu, ingest_single_hir_package};
use hir::{HirArena, Package};
use resolve::{Resolver, build_module_tree};
use rustc_span::{FileName, SourceMap, source_map::FilePathMapping};
use semantic_pool::{DeclId, Sort, TermId, TermKey};

const PRELUDE: &str = r#"
pub typealias Any = .Any'builtin;
pub typealias Type = .Type'builtin;
pub typealias void = .void'builtin;
pub typealias bool = .bool'builtin;
pub typealias i32 = .i32'builtin;
pub typealias u8 = .u8'builtin;
pub typealias u32 = .u32'builtin;
pub typealias u64 = .u64'builtin;
pub typealias usize = .usize'builtin;
pub typealias str = .str'builtin;
pub typealias BitVec = .BitVec'builtin;
"#;

fn lower_source<'hir>(arena: &'hir HirArena, src: &str) -> Package<'hir> {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut vfs = vfs::Vfs::new("app", "/app".into());
    let sf = map.new_source_file(FileName::Custom("app/lib.fl".into()), src.into());
    let id = vfs.add_file("lib.fl".into(), sf);
    vfs.selected_root = Some(id);

    let module_tree = build_module_tree(&map, &diagnostics, &mut vfs);
    assert!(
        !diagnostics.has_errors(),
        "parse errors: {:?}",
        diagnostics.diagnostics()
    );
    assert!(
        module_tree.errors.is_empty(),
        "resolve errors: {:?}",
        module_tree.errors
    );

    let mut package = Package::new();
    let mut resolver = Resolver::new(&module_tree);
    let ast = vfs.get_ast(id).expect("parsed AST");
    let file_scope = module_tree.file_scopes[&id];
    lower_to_hir(
        ast,
        id,
        arena,
        &map,
        &diagnostics,
        &mut package,
        &mut resolver,
        file_scope,
    );
    assert!(
        !diagnostics.has_errors(),
        "lowering errors: {:?}",
        diagnostics.diagnostics()
    );
    package
}

fn elaborate_fcu(src: &str, register_protocols: bool) -> (Fcu, fcu_elab::ElabReport) {
    let full = format!("{PRELUDE}\n{src}");
    let arena = HirArena::new();
    let pkg = lower_source(&arena, &full);
    let mut fcu = Fcu::new(1);
    ingest_single_hir_package(&mut fcu, "app", "lib.fl", &pkg);
    if register_protocols {
        for raw in 0..fcu.decls.decl_count() {
            let d = DeclId(raw);
            if let Some(m) = fcu.decls.meta(d)
                && m.kind == DeclKind::Trait
            {
                match fcu.pool.sym_str(m.name) {
                    "Copy" => fcu.protocols.copy_trait = Some(d),
                    "Linear" => fcu.protocols.linear_trait = Some(d),
                    "Drop" => fcu.protocols.drop_trait = Some(d),
                    "OptionCase" => fcu.protocols.option_case_trait = Some(d),
                    _ => {}
                }
            }
        }
    }
    let roots = collect_package_check_roots(&fcu, PackageId(0));
    let report = elaborate_and_check_fcu(&fcu, &roots, false, 1);
    (fcu, report)
}

fn find_decl(fcu: &Fcu, kind: DeclKind, name: &str) -> DeclId {
    (0..fcu.decls.decl_count())
        .map(DeclId)
        .find(|&d| {
            fcu.decls
                .meta(d)
                .is_some_and(|m| m.kind == kind && fcu.pool.sym_str(m.name) == name)
        })
        .unwrap_or_else(|| panic!("missing {kind:?} `{name}`"))
}

fn assert_rejected(src: &str, expected_code: Option<u32>, expected_substr: &str, protocols: bool) {
    let (_, report) = elaborate_fcu(src, protocols);
    assert!(
        report.has_errors(),
        "expected elaboration error ({expected_code:?}, `{expected_substr}`), but succeeded"
    );
    let matched = report.diagnostics.iter().any(|d| {
        expected_code.is_none_or(|c| d.code == Some(c)) && d.message.contains(expected_substr)
    });
    assert!(
        matched,
        "expected diagnostic with code={expected_code:?} containing `{expected_substr}`, got: {:?}",
        report
            .diagnostics
            .iter()
            .map(|d| (d.code, d.message.as_str()))
            .collect::<Vec<_>>()
    );
}

fn assert_accepted(src: &str, protocols: bool) {
    let (_, report) = elaborate_fcu(src, protocols);
    assert!(
        !report.has_errors(),
        "expected elaboration success, got errors: {:?}",
        report
            .diagnostics
            .iter()
            .map(|d| (d.code, d.message.as_str()))
            .collect::<Vec<_>>()
    );
}

// ============================================================================
// Issue 0091: Conditional Copy / Linear / Drop impl lookup honors args & where
// ============================================================================

#[test]
fn issue_0091_conditional_copy_linear_drop_honors_args_and_where_bounds() {
    let (fcu, report) = elaborate_fcu(
        r#"
pub trait Copy {}
pub trait Linear {}
pub trait Drop {
    fn drop(*self);
}
pub trait MustConsume {}
pub trait Marker {}

pub struct NonCopy {
    val: i32,
}

pub struct Tok {
    id: i32,
}
impl MustConsume for Tok {}

pub struct Marked {
    id: i32,
}
impl Marker for Marked {}

pub struct Reverse where T {
    inner: T,
}
impl Copy for Reverse<T> where T, requires T :- Copy {}

pub struct SpecWrap where T {
    inner: T,
}
impl Copy for SpecWrap<i32> {}

pub struct Boxy where T {
    val: T,
}
impl Linear for Boxy<T> where T, requires T :- MustConsume {}

pub struct Holder where T {
    val: T,
}
impl Drop for Holder<T> where T, requires T :- Marker {
    fn drop(*self) {}
}

pub fn touch() -> i32 {
    let r1 = Reverse<i32> { inner: 1 };
    let r2 = Reverse<NonCopy> { inner: NonCopy { val: 2 } };
    let s1 = SpecWrap<i32> { inner: 3 };
    let s2 = SpecWrap<NonCopy> { inner: NonCopy { val: 4 } };
    let b1 = Boxy<i32> { val: 5 };
    let b2 = Boxy<Tok> { val: Tok { id: 6 } };
    let h1 = Holder<i32> { val: 7 };
    let h2 = Holder<Marked> { val: Marked { id: 8 } };
    -- b1 (Boxy<i32>) is NOT Linear and can be discarded; b2 (Boxy<Tok>) IS Linear
    -- and must be consumed via destructuring.
    let Boxy { val: tok } = b2;
    let _ = (r1, r2, s1, s2, b1, tok, h1, h2);
    0
}
"#,
        true,
    );
    assert!(
        !report.has_errors(),
        "unexpected errors: {:?}",
        report
            .diagnostics
            .iter()
            .map(|d| (d.code, d.message.as_str()))
            .collect::<Vec<_>>()
    );

    let tid = ThreadId::MAIN;
    let copy_tr = fcu.protocols.copy_trait.unwrap();
    let linear_tr = fcu.protocols.linear_trait.unwrap();
    let drop_tr = fcu.protocols.drop_trait.unwrap();

    let non_copy_decl = find_decl(&fcu, DeclKind::Struct, "NonCopy");
    let tok_decl = find_decl(&fcu, DeclKind::Struct, "Tok");
    let marked_decl = find_decl(&fcu, DeclKind::Struct, "Marked");
    let rev_decl = find_decl(&fcu, DeclKind::Struct, "Reverse");
    let spec_decl = find_decl(&fcu, DeclKind::Struct, "SpecWrap");
    let boxy_decl = find_decl(&fcu, DeclKind::Struct, "Boxy");
    let holder_decl = find_decl(&fcu, DeclKind::Struct, "Holder");

    let non_copy_ty = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: non_copy_decl,
            args: &[],
        },
    );
    let tok_ty = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: tok_decl,
            args: &[],
        },
    );
    let marked_ty = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: marked_decl,
            args: &[],
        },
    );

    let rev_i32 = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: rev_decl,
            args: &[TermId::I32],
        },
    );
    let rev_non_copy = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: rev_decl,
            args: &[non_copy_ty],
        },
    );
    let spec_i32 = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: spec_decl,
            args: &[TermId::I32],
        },
    );
    let spec_non_copy = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: spec_decl,
            args: &[non_copy_ty],
        },
    );
    let boxy_i32 = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: boxy_decl,
            args: &[TermId::I32],
        },
    );
    let boxy_tok = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: boxy_decl,
            args: &[tok_ty],
        },
    );
    let holder_i32 = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: holder_decl,
            args: &[TermId::I32],
        },
    );
    let holder_marked = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: holder_decl,
            args: &[marked_ty],
        },
    );

    // Conditional Copy: Reverse<i32> is Copy, Reverse<NonCopy> is NOT Copy!
    assert!(fcu.type_satisfies_trait_impl(copy_tr, rev_i32));
    assert!(!fcu.type_satisfies_trait_impl(copy_tr, rev_non_copy));

    // Specialized Copy: SpecWrap<i32> is Copy, SpecWrap<NonCopy> is NOT Copy!
    assert!(fcu.type_satisfies_trait_impl(copy_tr, spec_i32));
    assert!(!fcu.type_satisfies_trait_impl(copy_tr, spec_non_copy));

    // Conditional Linear: Boxy<i32> is NOT Linear, Boxy<Tok> IS Linear!
    assert!(!fcu.type_satisfies_trait_impl(linear_tr, boxy_i32));
    assert!(fcu.type_satisfies_trait_impl(linear_tr, boxy_tok));
    assert!(!fcu_elab::sigs::is_type_linear(&fcu, boxy_i32, 0));
    assert!(fcu_elab::sigs::is_type_linear(&fcu, boxy_tok, 0));

    // Conditional Drop: Holder<i32> does NOT implement Drop, Holder<Marked> DOES!
    assert!(!fcu.type_satisfies_trait_impl(drop_tr, holder_i32));
    assert!(fcu.type_satisfies_trait_impl(drop_tr, holder_marked));

    // Comptime-predicate-gated Copy (`impl Copy for Gate<N> where N: usize, requires is_allowed(N)`):
    // Gate<16> evaluates `is_allowed(16) == true` (Copy -> double use allowed);
    // Gate<3> evaluates `is_allowed(3) == false` (NOT Copy -> double use rejected with E7402).
    assert_accepted(
        r#"
pub trait Copy {}

pub pure comptime fn is_allowed(n: usize) -> bool {
    n == 4usize or n == 16usize
}

pub struct Gate where N: usize {
    raw: i32,
}

impl Copy for Gate<N> where N: usize, requires is_allowed(N) {}

pub fn use_twice(g: Gate<16usize>) -> i32 {
    let a = g;
    let b = g;
    a.raw + b.raw
}
"#,
        true,
    );
    assert_rejected(
        r#"
pub trait Copy {}

pub pure comptime fn is_allowed(n: usize) -> bool {
    n == 4usize or n == 16usize
}

pub struct Gate where N: usize {
    raw: i32,
}

impl Copy for Gate<N> where N: usize, requires is_allowed(N) {}

pub fn use_twice_bad(g: Gate<3usize>) -> i32 {
    let a = g;
    let b = g;
    a.raw + b.raw
}
"#,
        Some(7402),
        "moved",
        true,
    );
}

// ============================================================================
// Issue 0092: OptionCase impl lookup verifies `where` constraints
// ============================================================================

#[test]
fn issue_0092_option_case_lookup_checks_where_constraints() {
    let (fcu, report) = elaborate_fcu(
        r#"
pub trait OptionCase {
    fn option_case_is_some(*self) -> bool;
    unsafe fn option_case_null() -> Self;
}

pub trait Marker {}

pub struct Marked {
    id: i32,
}
impl Marker for Marked {}

pub struct Wrap where T {
    val: T,
}

impl OptionCase for Wrap<T>
where
    T: Type,
    requires T :- Marker,
{
    fn option_case_is_some(*self) -> bool {
        true
    }
    unsafe fn option_case_null() -> Self {
        Wrap<T> { val: undefined }
    }
}

pub fn touch() -> i32 {
    let a: ?Wrap<i32> = Wrap<i32> { val: 42 };
    let b: ?Wrap<Marked> = Wrap<Marked> { val: Marked { id: 1 } };
    let _ = (a, b);
    0
}
"#,
        true,
    );
    assert!(
        !report.has_errors(),
        "unexpected errors: {:?}",
        report
            .diagnostics
            .iter()
            .map(|d| (d.code, d.message.as_str()))
            .collect::<Vec<_>>()
    );

    let tid = ThreadId::MAIN;
    let wrap_decl = find_decl(&fcu, DeclKind::Struct, "Wrap");
    let marked_decl = find_decl(&fcu, DeclKind::Struct, "Marked");
    let marked_ty = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: marked_decl,
            args: &[],
        },
    );
    let wrap_i32 = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: wrap_decl,
            args: &[TermId::I32],
        },
    );
    let wrap_marked = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: wrap_decl,
            args: &[marked_ty],
        },
    );
    let bound0 = fcu.pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );
    let wrap_bound0 = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: wrap_decl,
            args: &[bound0],
        },
    );

    // `i32` does NOT implement `Marker` -> `?Wrap<i32>` MUST NOT use OptionCase niche!
    assert!(!fcu.has_option_case_impl(wrap_i32));
    assert!(fcu.resolve_option_case_impl(wrap_i32).is_none());
    assert!(!fcu.has_option_case_impl_with_env(wrap_bound0, &[TermId::I32]));

    // `Marked` DOES implement `Marker` -> `?Wrap<Marked>` DOES resolve OptionCase!
    assert!(fcu.has_option_case_impl(wrap_marked));
    assert!(fcu.resolve_option_case_impl(wrap_marked).is_some());
    assert!(fcu.has_option_case_impl_with_env(wrap_bound0, &[marked_ty]));
}

// ============================================================================
// Issue 0096: `*PackedStruct` pattern destructuring enforces `E2211`
// ============================================================================

#[test]
fn issue_0096_rejects_packed_struct_pointer_pattern_destructuring() {
    // 1. `^attrs.packed.byte` via `match` on `p.ref`
    assert_rejected(
        r#"
pub const PACKED_BYTE = { __flurry_packed_mode: .byte }

^PACKED_BYTE
pub struct PackedU64 {
    pad: u8,
    val: u64,
}

fn bad_match() -> u64 {
    var p = PackedU64 { pad: 1u8, val: 42u64 };
    p.ref match {
        PackedU64 { pad: _, val } => val.*,
    }
}
"#,
        Some(2211),
        "cannot take an aligned pointer to a field of a packed struct",
        false,
    );

    // 2. `^attrs.packed.byte` via `let` destructuring on `p.ref`
    assert_rejected(
        r#"
pub const PACKED_BYTE = { __flurry_packed_mode: .byte }

^PACKED_BYTE
pub struct PackedU64 {
    pad: u8,
    val: u64,
}

fn bad_let() -> u64 {
    var p = PackedU64 { pad: 1u8, val: 42u64 };
    let PackedU64 { pad: _, val } = p.ref;
    val.*
}
"#,
        Some(2211),
        "cannot take an aligned pointer to a field of a packed struct",
        false,
    );

    // 3. `^attrs.packed.bit` via `match` on `s.ref`
    assert_rejected(
        r#"
pub const PACKED_BIT = { __flurry_packed_mode: .bit }

^PACKED_BIT
pub struct Bits {
    a: BitVec<3>,
    b: BitVec<5>,
}

fn bad_bit(s: *Bits) -> i32 {
    s match {
        Bits { a: _, b: _ } => 0,
    }
}
"#,
        Some(2211),
        "cannot take an aligned pointer to a field of a packed struct",
        false,
    );

    // Positive: by-value destructuring of `^attrs.packed.byte` (no pointer taken) succeeds.
    assert_accepted(
        r#"
pub const PACKED_BYTE = { __flurry_packed_mode: .byte }

^PACKED_BYTE
pub struct PackedU64 {
    pad: u8,
    val: u64,
}

fn good_by_value() -> u64 {
    let p = PackedU64 { pad: 1u8, val: 42u64 };
    let PackedU64 { pad: _, val } = p;
    val
}
"#,
        false,
    );
}

// ============================================================================
// Issue 0099: Trait-impl method conformance (`unsafe`, `pure`, extra bounds)
// ============================================================================

#[test]
fn issue_0099_enforces_trait_impl_safety_purity_and_bounds() {
    // 1. `unsafe fn` implementing safe trait `fn` must fail with E2262.
    assert_rejected(
        r#"
pub trait SafeOp {
    fn run(*self, addr: usize) -> i32;
}

pub struct Evil {}

impl SafeOp for Evil {
    unsafe fn run(*self, addr: usize) -> i32 {
        0
    }
}
"#,
        Some(2262),
        "is declared `unsafe`, but trait `SafeOp` declares it as safe",
        false,
    );

    // 2. Non-`pure` `fn` implementing `pure fn` trait method must fail with E2202.
    assert_rejected(
        r#"
pub trait PureOp {
    pure fn tick(self, x: i32) -> i32;
}

pub struct Impure {}

impl PureOp for Impure {
    fn tick(self, x: i32) -> i32 {
        x + 1
    }
}
"#,
        Some(2202),
        "must be declared `pure` to satisfy trait `PureOp`",
        false,
    );

    // 3. Impl method adding extra unsatisfied `requires` bound must fail with E2202.
    assert_rejected(
        r#"
pub trait Extra {}

pub trait GenericOp {
    fn apply(self, x: U) -> i32 where U;
}

pub struct Strict {}

impl GenericOp for Strict {
    fn apply(self, x: U) -> i32 where U, requires U :- Extra {
        let _ = x;
        0
    }
}
"#,
        Some(2202),
        "has stricter `where`/`requires` constraints",
        false,
    );

    // 4. Safe `fn` implementing `unsafe fn` trait method must preserve the `unsafe fn` boundary (DR-0004).
    assert_rejected(
        r#"
pub trait UnsafeOp {
    unsafe fn run(*self) -> i32;
}

pub struct MissingUnsafe {}

impl UnsafeOp for MissingUnsafe {
    fn run(*self) -> i32 {
        1
    }
}
"#,
        Some(2262),
        "must preserve the trait's `unsafe fn` boundary",
        false,
    );

    // Positive: `unsafe fn` implementing `unsafe fn` trait method, `pure fn` implementing `pure fn`,
    // and matching impl/trait bounds all succeed.
    assert_accepted(
        r#"
pub trait Marker {}

pub trait UnsafeOp {
    unsafe fn run(*self) -> i32;
}

pub trait PureOp {
    pure fn tick(self, x: i32) -> i32;
}

pub trait GenericOp {
    fn apply(self, x: U) -> i32 where U, requires U :- Marker;
}

pub struct Good {}

impl UnsafeOp for Good {
    unsafe fn run(*self) -> i32 {
        1
    }
}

impl PureOp for Good {
    pure fn tick(self, x: i32) -> i32 {
        x + 1
    }
}

impl GenericOp for Good {
    fn apply(self, x: U) -> i32 where U, requires U :- Marker {
        let _ = x;
        0
    }
}

pub trait MyIter {
    assoc Item: Type;
}

pub trait MySum where .A: Type = Self {
    fn sum(iter: I) -> Self where I :- MyIter, requires I.Item == A;
}

impl MySum for u8 {
    fn sum(iter: I) -> Self where I :- MyIter, requires I.Item == u8 {
        let _ = iter;
        0u8
    }
}

impl MySum<.A = i32> for u32 {
    fn sum(iter: I) -> Self where I :- MyIter, requires I.Item == i32 {
        let _ = iter;
        0u32
    }
}
"#,
        false,
    );

    // Extra bound on top of substituted `Sum`-style `requires I.Item == u8` MUST still fail!
    assert_rejected(
        r#"
pub trait Extra {}

pub trait MyIter {
    assoc Item: Type;
}

pub trait MySum where .A: Type = Self {
    fn sum(iter: I) -> Self where I :- MyIter, requires I.Item == A;
}

impl MySum for u8 {
    fn sum(iter: I) -> Self where I :- MyIter, requires I.Item == u8, requires I :- Extra {
        let _ = iter;
        0u8
    }
}
"#,
        Some(2202),
        "has stricter `where`/`requires` constraints",
        false,
    );
}

// ============================================================================
// Issue 0106: Postfix `.*` rejects concrete non-pointer operands (rvalue & LHS)
// ============================================================================

#[test]
fn issue_0106_rejects_non_pointer_deref_rvalue_and_assignment_lhs() {
    // 1. Rvalue deref of `i32`
    assert_rejected(
        r#"
fn bad_i32() -> i32 {
    var x: i32 = 42;
    x.*
}
"#,
        Some(2224),
        "cannot dereference value of non-pointer type",
        false,
    );

    // 2. Assignment LHS deref of `i32`
    assert_rejected(
        r#"
fn bad_assign() -> i32 {
    var x: i32 = 42;
    x.* = 99;
    x
}
"#,
        Some(2224),
        "cannot dereference value of non-pointer type",
        false,
    );

    // 3. Rvalue deref of `usize`, `struct`, `str`
    assert_rejected(
        r#"
fn bad_usize() -> i32 {
    let a: usize = 4096usize;
    let _v = a.*;
    0
}
"#,
        Some(2224),
        "cannot dereference value of non-pointer type",
        false,
    );

    assert_rejected(
        r#"
struct S { x: i32 }
fn bad_struct() -> i32 {
    let s = S { x: 1 };
    let _v = s.*;
    0
}
"#,
        Some(2224),
        "cannot dereference value of non-pointer type",
        false,
    );

    assert_rejected(
        r#"
fn bad_str() -> i32 {
    let s: str = "hello";
    let _v = s.*;
    0
}
"#,
        Some(2224),
        "cannot dereference value of non-pointer type",
        false,
    );

    // Positive: deref of `*i32` (rvalue & assignment LHS) succeeds.
    assert_accepted(
        r#"
fn good_ptr() -> i32 {
    var x: i32 = 1;
    let p: *i32 = x.ref;
    p.* = 42;
    p.*
}
"#,
        false,
    );
}

// ============================================================================
// Issue 0108: Pre-existing closure mutating outer local invalidates narrowing
// ============================================================================

#[test]
fn issue_0108_rejects_closure_mutation_bypass_of_occurrence_narrowing() {
    // 1. Direct call to pre-existing mutating closure inside `if x != null`
    assert_rejected(
        r#"
fn bad_closure_call() -> i32 {
    var v: i32 = 42;
    var x: ?*i32 = v.ref;
    let kill = || { x = null; };
    if x != null {
        kill();
        return x.*;
    }
    0
}
"#,
        Some(2224),
        "cannot dereference value of non-pointer type",
        false,
    );

    // 2. Match guard calling pre-existing mutating closure inside `if x != null`
    assert_rejected(
        r#"
fn bad_guard_call() -> i32 {
    var v: i32 = 42;
    var x: ?*i32 = v.ref;
    let kill = || -> bool {
        x = null;
        true
    };
    if x != null {
        return 1 match {
            1 if kill() => x.*,
            _ => 0,
        };
    }
    0
}
"#,
        Some(2224),
        "cannot dereference value of non-pointer type",
        false,
    );
}

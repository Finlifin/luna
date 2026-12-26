//! Regression tests for Wave 7 frontend soundness fixes in `fcu_elab`:
//! - Issue 0088 (Defect C): Generic user struct/enum instantiated with a runtime-dependent type
//!   (`Wrap<Handle<i32, .A = Arena, .allocator = arena.ref>> { inner: h }`, `Wrap { inner: h }`,
//!   `Hold<Handle<...>>.some(h)`, `Hold<Handle<...>>.none`) preserves `RuntimeEnvId` on fields,
//!   variant payloads, and resulting nominal types, while still rejecting mismatched allocator
//!   identities (`arena1.ref` vs `arena2.ref`) with `E2202`.
//! - Issue 0097 (elab side): Preserves `E2236` for `...` rest-destructuring of custom-`Drop` types
//!   and rejects non-`Copy` destructuring of custom-`Drop` enum variants with `E2236`, while routing
//!   full struct destructuring (`let Guard { b, log: _ } = g;`) into `fcu_verify` for `E7408` /
//!   user `Drop.drop(*self)` verification.
//! - Issue 0123: Enforces `TraitBound`, `NotTraitBound`, `TypeEq`/`TypeNeq`, and `ComptimePred`
//!   at ordinary (non-`loose`) generic definition sites for rigid type parameters (`U`), including
//!   rejecting direct contradictions (`U :- Marker` calling `not (T :- Marker)`) and unproved
//!   open generic negative bounds (`where U` calling `not (T :- Marker)`).
//! - Issue 0131: Supports explicit `BitVec<W>` discriminants (`0b1010_0101'bitvec`) under
//!   `^attrs.layout.base_type(BitVec<W>)` + `^attrs.layout.discrete_tag` (populating
//!   `Fcu::pattern_enums` with exact encodings and enforcing `E2105` duplicate/width checks), and
//!   rejects explicit discriminants on plain enums (`enum Status { ok = 10, err = 20 }`) or mixed
//!   encoded/unencoded enums with `E2105` instead of silently dropping them to `0, 1`.

use ast_lowering::lower_to_hir;
use fcu::{DeclKind, Fcu, PackageId};
use fcu_elab::{collect_package_check_roots, elaborate_and_check_fcu, ingest_single_hir_package};
use hir::{HirArena, Package};
use resolve::{Resolver, build_module_tree};
use rustc_span::{FileName, SourceMap, source_map::FilePathMapping};
use semantic_pool::DeclId;

const PRELUDE: &str = r#"
pub typealias Any = .Any'builtin;
pub typealias Type = .Type'builtin;
pub typealias Integer = .Integer'builtin;
pub typealias void = .void'builtin;
pub typealias bool = .bool'builtin;
pub typealias u8 = .u8'builtin;
pub typealias i32 = .i32'builtin;
pub typealias u32 = .u32'builtin;
pub typealias u64 = .u64'builtin;
pub typealias usize = .usize'builtin;
pub typealias str = .str'builtin;
pub typealias Symbol = .Symbol'builtin;
pub typealias Object = .Object'builtin;
pub typealias BitVec<n: Integer> = .BitVec'builtin<n>;

pub mod attrs {
    pub mod layout {
        pub comptime fn base_type(T: Type) -> Object {
            { __flurry_enum_base_type: T }
        }
        pub comptime fn width(w: Integer) -> Object {
            { __flurry_enum_width: w }
        }
        pub const discrete_tag: Object = { __flurry_enum_discrete_tag: true };
    }
}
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

fn elaborate_source(src: &str) -> (Fcu, Vec<(Option<u32>, String)>) {
    let full = format!("{PRELUDE}\n{src}");
    let arena = HirArena::new();
    let pkg = lower_source(&arena, &full);
    let mut fcu = Fcu::new(1);
    ingest_single_hir_package(&mut fcu, "app", "lib.fl", &pkg);
    for raw in 0..fcu.decls.decl_count() {
        let d = DeclId(raw);
        if let Some(m) = fcu.decls.meta(d)
            && m.kind == DeclKind::Trait
        {
            match fcu.pool.sym_str(m.name) {
                "Copy" => fcu.protocols.copy_trait = Some(d),
                "Linear" => fcu.protocols.linear_trait = Some(d),
                "Drop" => fcu.protocols.drop_trait = Some(d),
                _ => {}
            }
        }
    }
    let roots = collect_package_check_roots(&fcu, PackageId(0));
    let report = elaborate_and_check_fcu(&fcu, &roots, false, 1);
    let errors: Vec<(Option<u32>, String)> = report
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == fcu::Severity::Error)
        .map(|d| (d.code, d.message))
        .collect();
    (fcu, errors)
}

fn find_decl(fcu: &Fcu, name: &str, kind: DeclKind) -> DeclId {
    for raw in 0..fcu.decls.decl_count() {
        let d = DeclId(raw);
        if let Some(m) = fcu.decls.meta(d)
            && m.kind == kind
            && fcu.pool.sym_str(m.name) == name
        {
            return d;
        }
    }
    panic!("declaration `{name}` ({kind:?}) not found");
}

// ============================================================================
// Issue 0088 (Defect C): Generic struct/enum with runtime-dependent type args
// ============================================================================

#[test]
fn issue_0088_generic_struct_and_enum_preserve_runtime_env() {
    let src = r#"
pub trait Allocator {}
pub struct Arena { pub tag: i32 }
impl Allocator for Arena {}

pub struct Handle
where
    T: Type,
    .A: Type = Arena,
    requires A :- Allocator,
    quote .allocator: lift *A = DEFAULT_ARENA.ref,
{
    pub val: T,
}

static DEFAULT_ARENA: Arena = Arena { tag: 0i32 };

impl Handle<T, .A = A, .allocator = allocator>
where
    T: Type,
    .A: Type = Arena,
    requires A :- Allocator,
    quote .allocator: lift *A = DEFAULT_ARENA.ref,
{
    pub fn make(v: T) -> Self {
        Handle<T, .A = A, .allocator = allocator> { val: v }
    }
    pub fn get(*self) -> T {
        self.val.*
    }
}

pub struct Wrap where T: Type {
    pub inner: T,
}

pub enum Hold where T: Type {
    none,
    some(T),
}

pub fn test_explicit_and_inferred() -> i32 {
    var arena = Arena { tag: 1i32 };
    let h1 = Handle<i32, .A = Arena, .allocator = arena.ref>.make(40i32);
    let w1 = Wrap<Handle<i32, .A = Arena, .allocator = arena.ref>> { inner: h1 };
    let h2 = Handle<i32, .A = Arena, .allocator = arena.ref>.make(2i32);
    let w2 = Wrap { inner: h2 };
    let h3 = Handle<i32, .A = Arena, .allocator = arena.ref>.make(10i32);
    let e1 = Hold<Handle<i32, .A = Arena, .allocator = arena.ref>>.some(h3);
    let e2 = Hold<Handle<i32, .A = Arena, .allocator = arena.ref>>.none;
    let _ = e2;
    let v3 = e1 match {
        .some(v) => v.get(),
        .none => 0i32,
    };
    w1.inner.get() + w2.inner.get() + v3
}
"#;
    let (_fcu, errors) = elaborate_source(src);
    assert!(
        errors.is_empty(),
        "expected generic Wrap/Hold with runtime-dependent Handle to succeed, got: {errors:#?}"
    );
}

#[test]
fn issue_0088_generic_struct_and_enum_reject_mismatched_allocator_env() {
    let struct_bad = r#"
pub trait Allocator {}
pub struct Arena { pub tag: i32 }
impl Allocator for Arena {}

static DEFAULT_ARENA: Arena = Arena { tag: 0i32 };

pub struct Handle
where
    T: Type,
    .A: Type = Arena,
    requires A :- Allocator,
    quote .allocator: lift *A = DEFAULT_ARENA.ref,
{
    pub val: T,
}

impl Handle<T, .A = A, .allocator = allocator>
where
    T: Type,
    .A: Type = Arena,
    requires A :- Allocator,
    quote .allocator: lift *A = DEFAULT_ARENA.ref,
{
    pub fn make(v: T) -> Self {
        Handle<T, .A = A, .allocator = allocator> { val: v }
    }
}

pub struct Wrap where T: Type { pub inner: T }

pub fn bad_struct() {
    var a1 = Arena { tag: 1i32 };
    var a2 = Arena { tag: 2i32 };
    let h = Handle<i32, .A = Arena, .allocator = a1.ref>.make(7i32);
    let _w = Wrap<Handle<i32, .A = Arena, .allocator = a2.ref>> { inner: h };
}
"#;
    let (_fcu, errors) = elaborate_source(struct_bad);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2202)),
        "mismatched allocator env on Wrap<Handle<...>> must reject with E2202, got: {errors:#?}"
    );

    let enum_bad = r#"
pub trait Allocator {}
pub struct Arena { pub tag: i32 }
impl Allocator for Arena {}
static DEFAULT_ARENA: Arena = Arena { tag: 0i32 };

pub struct Handle
where
    T: Type,
    .A: Type = Arena,
    requires A :- Allocator,
    quote .allocator: lift *A = DEFAULT_ARENA.ref,
{
    pub val: T,
}

impl Handle<T, .A = A, .allocator = allocator>
where
    T: Type,
    .A: Type = Arena,
    requires A :- Allocator,
    quote .allocator: lift *A = DEFAULT_ARENA.ref,
{
    pub fn make(v: T) -> Self {
        Handle<T, .A = A, .allocator = allocator> { val: v }
    }
}

pub enum Hold where T: Type {
    none,
    some(T),
}

pub fn bad_enum() {
    var a1 = Arena { tag: 1i32 };
    var a2 = Arena { tag: 2i32 };
    let h = Handle<i32, .A = Arena, .allocator = a1.ref>.make(7i32);
    let _e = Hold<Handle<i32, .A = Arena, .allocator = a2.ref>>.some(h);
}
"#;
    let (_fcu, errors) = elaborate_source(enum_bad);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2202)),
        "mismatched allocator env on Hold<Handle<...>>.some must reject with E2202, got: {errors:#?}"
    );
}

// ============================================================================
// Issue 0097 (elab side): Custom-Drop enum vs struct destructuring
// ============================================================================

#[test]
fn issue_0097_drop_enum_destructure_rejected_and_struct_flows_to_verify() {
    let drop_enum_bad = r#"
pub trait Copy {}
pub trait Drop { fn drop(*self); }
pub struct Ticket { pub id: i32 }
impl Drop for Ticket { fn drop(*self) {} }

pub enum GuardedEnum {
    pair { ticket: Ticket, flag: bool },
}
impl Drop for GuardedEnum { fn drop(*self) {} }

pub fn bad_full_enum_destructure(g: GuardedEnum) -> Ticket {
    g match {
        .pair { ticket, flag: _ } => ticket,
    }
}
"#;
    let (_fcu, errors) = elaborate_source(drop_enum_bad);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2236)),
        "destructuring non-Copy field out of Drop enum must reject with E2236, got: {errors:#?}"
    );

    let drop_struct_rest_bad = r#"
pub trait Copy {}
pub trait Drop { fn drop(*self); }
pub struct Ticket { pub id: i32 }
impl Drop for Ticket { fn drop(*self) {} }

pub struct Guarded { pub ticket: Ticket, pub flag: bool }
impl Drop for Guarded { fn drop(*self) {} }

pub fn bad_rest(g: Guarded) -> Ticket {
    let Guarded { ticket, ... } = g;
    ticket
}
"#;
    let (_fcu, errors) = elaborate_source(drop_struct_rest_bad);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2236)),
        "rest-destructuring non-Copy field out of Drop struct must reject with E2236, got: {errors:#?}"
    );

    // Full struct destructuring without `...` elaborates cleanly so `fcu_verify` checks `Drop.drop`
    // (`E7408` when Drop reads the moved field; allowed + runs Drop for `LabeledText`).
    let drop_struct_full = r#"
pub trait Copy {}
pub trait Drop { fn drop(*self); }
pub struct Ticket { pub id: i32 }
impl Drop for Ticket { fn drop(*self) {} }

pub struct LabeledText { pub text: Ticket, pub label: i32 }
impl Drop for LabeledText {
    fn drop(*self) {
        let _ = self.label.*;
    }
}

pub fn take_text(lt: LabeledText) -> Ticket {
    let LabeledText { text, label: _ } = lt;
    text
}
"#;
    let (_fcu, errors) = elaborate_source(drop_struct_full);
    assert!(
        errors.is_empty(),
        "full struct destructuring without `...` should pass elab into fcu_verify, got: {errors:#?}"
    );
}

// ============================================================================
// Issue 0123: Ordinary generic definition-site capability checking
// ============================================================================

#[test]
fn issue_0123_ordinary_generic_enforces_trait_bounds() {
    let bad_src = r#"
pub trait Secret { fn tag() -> i32; }
fn need_secret(x: T) -> i32 where T :- Secret {
    let _ = x;
    1i32
}
pub fn bad_generic(x: U) -> i32 where U {
    need_secret(x)
}
"#;
    let (_fcu, errors) = elaborate_source(bad_src);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2237)),
        "unconstrained ordinary generic calling T :- Secret must fail with E2237, got: {errors:#?}"
    );

    let ok_src = r#"
pub trait Secret { fn tag() -> i32; }
pub struct HasSecret {}
impl Secret for HasSecret { fn tag() -> i32 { 7i32 } }

fn need_secret(x: T) -> i32 where T :- Secret {
    let _ = x;
    1i32
}
pub fn ok_generic(x: U) -> i32 where U :- Secret {
    need_secret(x)
}
pub fn ok_via_eq(x: U) -> i32 where U, requires U == HasSecret {
    need_secret(x)
}
pub trait Super :- Secret {
    fn via_default(x: Self) -> i32 {
        need_secret(x)
    }
}
"#;
    let (_fcu, errors) = elaborate_source(ok_src);
    assert!(
        errors.is_empty(),
        "bounded ordinary generic / TypeEq / supertrait default must succeed, got: {errors:#?}"
    );

    // Trait method with `requires Self :- Copy` called via `T.as(MyHash).hash_slice(...)`:
    // `Self` must substitute with `T` before enforcing capabilities (`slice.fl:1347` regression).
    let trait_self_ok = r#"
pub trait Copy {}
pub trait MyHash {
    fn hash_slice() -> i32 where requires Self :- Copy { 1i32 }
}
pub fn ok_trait_self() -> i32 where T :- Copy + MyHash {
    T.as(MyHash).hash_slice()
}
"#;
    let (_fcu, errors) = elaborate_source(trait_self_ok);
    assert!(
        errors.is_empty(),
        "T.as(MyHash).hash_slice() with T :- Copy + MyHash must succeed, got: {errors:#?}"
    );

    let trait_self_bad = r#"
pub trait Copy {}
pub trait MyHash {
    fn hash_slice() -> i32 where requires Self :- Copy { 1i32 }
}
pub fn bad_trait_self() -> i32 where T :- MyHash {
    T.as(MyHash).hash_slice()
}
"#;
    let (_fcu, errors) = elaborate_source(trait_self_bad);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2237)),
        "T.as(MyHash).hash_slice() without T :- Copy must reject with E2237, got: {errors:#?}"
    );
}

#[test]
fn issue_0123_ordinary_generic_enforces_negated_trait_bounds() {
    let contradict_src = r#"
pub trait Marker {}
fn only_non_marker(x: T) -> i32 where T, requires not (T :- Marker) {
    let _ = x;
    42i32
}
pub fn contradict_generic(x: U) -> i32 where U :- Marker {
    only_non_marker(x)
}
"#;
    let (_fcu, errors) = elaborate_source(contradict_src);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2237)),
        "U :- Marker calling requires not (T :- Marker) must fail with E2237, got: {errors:#?}"
    );

    let open_src = r#"
pub trait Marker {}
fn only_non_marker(x: T) -> i32 where T, requires not (T :- Marker) {
    let _ = x;
    42i32
}
pub fn open_generic_bypass(x: U) -> i32 where U {
    only_non_marker(x)
}
"#;
    let (_fcu, errors) = elaborate_source(open_src);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2237)),
        "unconstrained U calling requires not (T :- Marker) must fail with E2237, got: {errors:#?}"
    );

    let ok_src = r#"
pub trait Marker {}
fn only_non_marker(x: T) -> i32 where T, requires not (T :- Marker) {
    let _ = x;
    42i32
}
pub fn ok_neg_generic(x: U) -> i32 where U, requires not (U :- Marker) {
    only_non_marker(x)
}
"#;
    let (_fcu, errors) = elaborate_source(ok_src);
    assert!(
        errors.is_empty(),
        "generic with lexical `requires not (U :- Marker)` must succeed, got: {errors:#?}"
    );

    let neg_not_pos = r#"
pub trait Marker {}
impl not Marker for i32 {}
fn need_marker(x: T) -> i32 where T :- Marker {
    let _ = x;
    1i32
}
pub fn main() -> i32 {
    need_marker(7i32)
}
"#;
    let (_fcu_np, errors_np) = elaborate_source(neg_not_pos);
    assert!(
        errors_np.iter().any(|(c, _)| *c == Some(2237)),
        "impl not Marker for i32 must NOT satisfy T :- Marker, got: {errors_np:#?}"
    );
}

#[test]
fn issue_0123_ordinary_generic_enforces_type_eq_neq_and_comptime_pred() {
    let bad_eq = r#"
fn only_i32(x: T) -> i32 where T, requires T == i32 {
    let _ = x;
    42i32
}
pub fn bad_eq_caller(x: U) -> i32 where U {
    only_i32(x)
}
"#;
    let (_fcu, errors) = elaborate_source(bad_eq);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2237)),
        "unconstrained U calling requires T == i32 must fail with E2237, got: {errors:#?}"
    );

    let bad_neq = r#"
fn not_i32(x: T) -> i32 where T, requires T != i32 {
    let _ = x;
    42i32
}
pub fn bad_neq_caller(x: U) -> i32 where U {
    not_i32(x)
}
"#;
    let (_fcu, errors) = elaborate_source(bad_neq);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2237)),
        "unconstrained U calling requires T != i32 must fail with E2237, got: {errors:#?}"
    );

    let bad_pred = r#"
comptime fn is_valid(T: Type) -> bool {
    T == i32
}
fn need_valid(x: T) -> i32 where T, requires is_valid(T) {
    let _ = x;
    1i32
}
pub fn bad_pred_caller(x: U) -> i32 where U {
    need_valid(x)
}
"#;
    let (_fcu, errors) = elaborate_source(bad_pred);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2237)),
        "unconstrained U calling requires is_valid(T) must fail with E2237, got: {errors:#?}"
    );

    let ok_all = r#"
comptime fn is_valid(T: Type) -> bool {
    T == i32
}
fn only_i32(x: T) -> i32 where T, requires T == i32 {
    let _ = x;
    42i32
}
fn not_i32(x: T) -> i32 where T, requires T != i32 {
    let _ = x;
    7i32
}
fn need_valid(x: T) -> i32 where T, requires is_valid(T) {
    let _ = x;
    1i32
}
pub fn ok_eq(x: U) -> i32 where U, requires U == i32 {
    only_i32(x)
}
pub fn ok_neq(x: U) -> i32 where U, requires U != i32 {
    not_i32(x)
}
pub fn ok_pred(x: U) -> i32 where U, requires is_valid(U) {
    need_valid(x)
}
"#;
    let (_fcu, errors) = elaborate_source(ok_all);
    assert!(
        errors.is_empty(),
        "satisfied TypeEq / TypeNeq / ComptimePred generic callers must succeed, got: {errors:#?}"
    );
}

// ============================================================================
// Issue 0131: Enum explicit discriminants for BitVec<W> and plain enums
// ============================================================================

#[test]
fn issue_0131_bitvec_base_type_encodes_explicit_discriminants_and_rejects_dups() {
    let ok_src = r#"
^attrs.layout.discrete_tag
^attrs.layout.base_type(BitVec<8>)
pub enum Proto {
    ping = 0b1010_0101'bitvec,
    pong = 0b0101_1010'bitvec,
}
pub fn use_proto() -> Proto {
    Proto.ping
}
"#;
    let (fcu, errors) = elaborate_source(ok_src);
    assert!(
        errors.is_empty(),
        "valid BitVec<8> discrete_tag enum must elaborate cleanly, got: {errors:#?}"
    );
    let proto_decl = find_decl(&fcu, "Proto", DeclKind::Enum);
    let pe = fcu
        .pattern_enums
        .read()
        .get(&proto_decl)
        .cloned()
        .expect("Proto must be registered in Fcu::pattern_enums");
    assert_eq!(pe.bit_width, 8);
    assert_eq!(pe.variants.len(), 2);
    assert_eq!(pe.variants[0].fixed_value, 0b1010_0101);
    assert_eq!(pe.variants[1].fixed_value, 0b0101_1010);

    let dup_src = r#"
^attrs.layout.discrete_tag
^attrs.layout.base_type(BitVec<8>)
pub enum ProtoDup {
    ping = 0b1010_0101'bitvec,
    pong = 0b1010_0101'bitvec,
}
"#;
    let (_fcu, errors) = elaborate_source(dup_src);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2105)),
        "duplicate BitVec<8> enum discriminant must reject with E2105, got: {errors:#?}"
    );

    let wide_src = r#"
^attrs.layout.discrete_tag
^attrs.layout.base_type(BitVec<8>)
pub enum ProtoWide {
    ping = 0b1_0000_0000'bitvec,
    pong = 0b0000_0001'bitvec,
}
"#;
    let (_fcu, errors) = elaborate_source(wide_src);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2105)),
        "out-of-width BitVec<8> enum discriminant must reject with E2105, got: {errors:#?}"
    );
}

#[test]
fn issue_0131_plain_enum_and_mixed_enum_explicit_discriminants_rejected() {
    let plain_src = r#"
pub enum Status {
    ok = 10,
    err = 20,
}
"#;
    let (_fcu, errors) = elaborate_source(plain_src);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2105)),
        "plain enum with explicit discriminants without base_type/width must reject with E2105, got: {errors:#?}"
    );

    let plain_dup_src = r#"
pub enum Bad {
    a = 10,
    b = 10,
}
"#;
    let (_fcu, errors) = elaborate_source(plain_dup_src);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2105)),
        "plain enum with duplicate explicit discriminants must reject with E2105, got: {errors:#?}"
    );

    let mixed_src = r#"
^attrs.layout.discrete_tag
^attrs.layout.base_type(u8)
pub enum Mixed {
    ok = 10,
    other,
}
"#;
    let (_fcu, errors) = elaborate_source(mixed_src);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2105)),
        "enum mixing explicit encodings with unencoded variant must reject with E2105, got: {errors:#?}"
    );
}

#[test]
fn wave7_patterns_dst_tuple_style_and_optional_symbol_match() {
    let src = r#"
^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
pub enum MiniUtf8 {
    one: 0b0 (ascii: BitVec<7>),
    other: 0b1 (rest: BitVec<7>),
}

pub fn match_tuple_style(x: MiniUtf8) -> i32 {
    x match {
        .one(ascii) => {
            let _ = ascii;
            1i32
        },
        .other(rest) => {
            let _ = rest;
            2i32
        },
    }
}

pub fn match_opt_symbol(s: ?Symbol) -> bool {
    s matches .byte?
}
"#;
    let (fcu, errors) = elaborate_source(src);
    assert!(
        errors.is_empty(),
        "tuple-style pattern enum match & ?Symbol matches must elaborate cleanly, got: {errors:#?}"
    );
    // `?Symbol` match must NOT emit a synthetic `CompactMatchPlan` with `CompactSwitchView::Enum`
    // (which breaks comptime_vm evaluation of `PackedPair.packed_mode() matches .byte?`).
    let fn_decl = find_decl(&fcu, "match_opt_symbol", DeclKind::Function);
    let body = fcu
        .body_store
        .get(fcu.decls.bodies.get(fn_decl.0))
        .expect("match_opt_symbol body");
    assert!(
        body.match_plans.is_empty(),
        "?Symbol match must emit MatchPlanIdx::NONE so comptime_vm/IIR use LitTerm, got {} plans",
        body.match_plans.len()
    );
}

#[test]
fn w5_cmtt_explicit_capture_shadowed_duplicate_locals_across_branches() {
    let src = r#"
pub comptime fn make_shadowed(pick: bool) -> < frame: usize |- bool > {
    let tag: usize = 999usize;
    let _keep = tag;
    if pick {
        let tag: usize = 111usize;
        '(frame == tag)
    } else {
        let tag: usize = 222usize;
        '(frame == tag)
    }
}
"#;
    let (fcu, errors) = elaborate_source(src);
    assert!(
        errors.is_empty(),
        "shadowed CMTT quote branches must elaborate cleanly, got: {errors:#?}"
    );
    let fn_decl = find_decl(&fcu, "make_shadowed", DeclKind::Function);
    let body = fcu
        .body_store
        .get(fcu.decls.bodies.get(fn_decl.0))
        .expect("make_shadowed body");
    assert_eq!(body.quote_fragments.len(), 2);
    // Both fragments must carry explicit, distinct `(frag_local -> outer_local)` mappings!
    let cap0 = &body.quote_fragments[0].capture_outer_locals;
    let cap1 = &body.quote_fragments[1].capture_outer_locals;
    assert_eq!(cap0.len(), 1, "expected 1 explicit capture in then-branch");
    assert_eq!(cap1.len(), 1, "expected 1 explicit capture in else-branch");
    assert_ne!(
        cap0[0].outer_local, cap1[0].outer_local,
        "shadowed `tag` locals in separate branches must map to distinct outer slots"
    );

    let exec = fcu_elab::FcuElabExecutor::new(false);
    for (pick, expected) in [(true, 111u64), (false, 222u64)] {
        for tier in [
            comptime_vm::ExecutionTier::Tier0Only,
            comptime_vm::ExecutionTier::Tier1Only,
        ] {
            let mut pt = fcu.per_thread(fcu::ThreadId::MAIN);
            let mut host = comptime_vm::FcuComptimeHost::new(&mut pt, &exec);
            let mut staged = comptime_vm::StagedSynthDefs::new(
                fcu::AnalUnit::fn_body(fn_decl),
                PackageId(0),
                fcu::FileId(0),
                fcu::ModuleId(0),
            );
            let mut diags = Vec::new();
            let mut vm = comptime_vm::ComptimeVm::new(
                &mut host,
                fcu::AnalUnit::fn_body(fn_decl),
                comptime_vm::VmBudget::default(),
                &mut staged,
                &mut diags,
            );
            vm.tier = tier;
            let code_val = vm
                .eval_body_val(&body, &[comptime_vm::ComptimeVal::bool(pick)])
                .expect("shadowed CMTT branch eval should succeed");
            let handle = code_val.as_code().expect("expected Code handle");
            let mat = vm.code_store.get_expr(handle).expect("valid code handle");
            assert!(mat.capture_outer_locals.is_empty());
            let baked = (0..mat.ir.ops.len()).any(|raw| {
                match mat.ir.expr_view(body_ir::ExprId(raw as u32)) {
                    body_ir::ExprView::LitU64(v) => v == expected,
                    body_ir::ExprView::LitI64(v) => v == expected as i64,
                    body_ir::ExprView::LitTerm(t) => matches!(
                        fcu.pool.view(t),
                        semantic_pool::TermData::ValInt(big) if big.to_u64() == Some(expected)
                    ),
                    _ => false,
                }
            });
            assert!(
                baked,
                "pick={pick} tier={tier:?}: expected baked {expected} from shadowed outer `tag`"
            );
        }
    }
}

#[test]
fn w5_bitvec_generic_impl_and_no_string_name_collision() {
    let src = r#"
pub trait MyEq {
    fn my_eq(*self, other: *Self) -> bool;
}

impl MyEq for BitVec<N> where N: Integer {
    fn my_eq(*self, other: *Self) -> bool {
        self.* == other.*
    }
}

pub fn check_eq(a: T, b: T) -> bool where T, requires T :- MyEq {
    a.my_eq(b.ref)
}

pub fn test_bv31(x: BitVec<31>, y: BitVec<31>) -> bool {
    check_eq(x, y)
}

pub mod user_ns {
    pub struct BitVec where T {
        pub val: T,
    }
}

pub fn use_user_bitvec(v: user_ns.BitVec<i32>) -> i32 {
    v.val
}
"#;
    let (fcu, errors) = elaborate_source(src);
    assert!(
        errors.is_empty(),
        "generic BitVec<N> impl & user struct BitVec<T> must elaborate cleanly, got: {errors:#?}"
    );
    let trait_decl = find_decl(&fcu, "MyEq", DeclKind::Trait);
    let bv31 = fcu.pool.intern_term(
        fcu::ThreadId::MAIN,
        &semantic_pool::TermKey::Primitive(semantic_pool::Primitive::BitVec(31)),
    );
    assert!(
        fcu.type_satisfies_trait_impl(trait_decl, bv31),
        "BitVec<31> must satisfy generic `impl MyEq for BitVec<N>`"
    );
    let user_bv = find_decl(&fcu, "BitVec", DeclKind::Struct);
    assert!(
        !fcu.decls.is_builtin_bitvec(user_bv),
        "user `struct BitVec` must NEVER be treated as `.BitVec'builtin`"
    );
}

//! End-to-end regression and soundness tests for the Stage-0 + `library/` fixes
//! blocking `compiler-neo` and preserving soundness across O0/O2:
//! - Bug 1: `==`/`!=`/`Ord` on `Copy` fields of `^attrs.packed.byte`/`^attrs.packed.bit` structs
//!   materializes an aligned stack temporary instead of forming an unaligned pointer (`E2211`),
//!   while non-`Copy` packed fields and explicit `.ref` / method auto-ref still reject with `E2211`.
//! - Bug 2: General `TraitEffect` (`spec fn eq_effect -> MemoryEffect`) on `Eq` allows pure/read-only
//!   `==`/`!=` on derived-`Eq` enums/structs, `?T`, `!E T`, `Array<T, N>`, and `Tuple<>` inside
//!   `pure fn` and `assumes`/`asserts`, while still rejecting side-effectful `impl Eq` (directly,
//!   through `?T`, or through derived-`Eq` wrappers) with `E7501`/`E7504`, and rejecting volatile
//!   accesses inside explicit non-`system()` `outcomes` with `E7301`/`E7304`.
//! - Bug 3: Blanket integer `Eq`/`Clone`/`Copy`/`ComptimeEq` covers arbitrary-width `SizedInt`
//!   (`u4`, `i12`, `?u4 == 1u4`, comptime `==`) without stealing generic `T :- Eq` or allowing
//!   non-`Eq` types.
//! - Bug 4: `Array<T, N>.as_slice`/`first`/`last` declare read-only `outcomes empty_effect()`,
//!   allowing `TABLE.as_slice()` on immutable `static Array`s without `E7305`.
//! - Bug 5: `derive fn` body elaboration checks field/nominal/inherent visibility against BOTH
//!   the deriver's `(pkg, module)` and the `derive` site's `(pkg, module)`, allowing same-package
//!   `derive` for package-private fields while still rejecting cross-package `derive` for foreign
//!   private fields with `E2271`.

mod common;

use common::TempDir;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use fcu_iir::OptimizationLevel;
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn fresh_temp_dir(label: &str) -> TempDir {
    TempDir::new(label)
}

fn check_case(dir: &PathBuf, name: &str, src: &str) -> (usize, String) {
    let sysroot = repo_root().join("library");
    let cache_dir = common::shared_cache_dir();
    let path = dir.join(format!("{name}.fl"));
    fs::write(&path, src).unwrap();
    let rep = check_path_fcu(&path, &sysroot, cache_dir, 2).unwrap();
    (rep.error_count, rep.diagnostics.join("\n"))
}

fn build_and_run_case(dir: &PathBuf, name: &str, src: &str, opt_level: OptimizationLevel) -> i32 {
    let sysroot = repo_root().join("library");
    let cache_dir = common::shared_cache_dir();
    let path = dir.join(format!("{name}.fl"));
    let bin = dir.join(format!("{name}_{opt_level:?}_bin"));
    fs::write(&path, src).unwrap();
    let opts = FcuBuildOptions {
        jobs: 2,
        opt_level,
        ..Default::default()
    };
    build_path_fcu(&path, &sysroot, cache_dir, &bin, opts)
        .unwrap_or_else(|e| panic!("expected `{name}` ({opt_level:?}) to build cleanly, got: {e}"));
    let out = Command::new(&bin).output().unwrap();
    out.status.code().unwrap_or(-1)
}

#[test]
fn bug1_packed_field_eq_copy_materializes_temp_and_noncopy_still_rejects() {
    let dir = fresh_temp_dir("s0-bug1-packed-eq");

    let ok_src = r#"
use std.prelude.*;

struct S { pub x: u32 }
derive Clone, Copy, Eq for S;

impl Ord for S {
    fn cmp(*self, other: *Self) -> Order {
        self.x.as(Ord).cmp(other.x)
    }
}

^attrs.packed.byte
struct PackedByte {
    pub pad: u8,
    pub a: S,
    pub b: u32,
}

^attrs.packed.bit
struct BitInner {
    pub x: u16,
}

impl Clone for BitInner {
    fn clone(*self) -> Self {
        BitInner { x: self.x.* }
    }
}

impl Copy for BitInner {}

impl Eq for BitInner {
    fn eq(*self, other: *Self) -> bool {
        self.x.* == other.x.*
    }
}

^attrs.packed.bit
struct PackedBit {
    pub flag: bool,
    pub val: BitInner,
}

pub fn check_packed(p: PackedByte, pb: PackedBit, s: S, bi: BitInner) -> bool {
    let ok1 = p.a == s;
    let ok2 = s == p.a;
    let ok3 = p.a != S { x: 99u32 };
    let ok4 = p.a < S { x: 100u32 };
    let ok5 = pb.val == bi;
    let ok6 = p.b == 7u32;
    ok1 and ok2 and ok3 and ok4 and ok5 and ok6
}

pub fn main() -> i32 {
    let s = S { x: 42u32 };
    let bi = BitInner { x: 19u16 };
    let p = PackedByte { pad: 1u8, a: s, b: 7u32 };
    let pb = PackedBit { flag: true, val: bi };
    if check_packed(p, pb, s, bi) { 0 } else { 1 }
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "packed_copy_ok", ok_src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_case(&dir, "packed_copy_ok", ok_src, OptimizationLevel::O2),
        0
    );

    // Soundness: non-Copy packed field MUST still reject `==` with E2211 (never silently moved).
    let bad_noncopy = r#"
use std.prelude.*;

struct NonCopy { pub x: u32 }
derive Eq for NonCopy;

^attrs.packed.byte
struct PackedNonCopy {
    pub pad: u8,
    pub a: NonCopy,
}

pub fn bad(p: PackedNonCopy, s: NonCopy) -> bool {
    p.a == s
}
"#;
    let (errs, diags) = check_case(&dir, "packed_noncopy_eq", bad_noncopy);
    assert!(
        errs > 0 && diags.contains("E2211"),
        "expected E2211 for non-Copy packed field `==`, got errs={errs}:\n{diags}"
    );

    // Soundness: explicit `.ref` on a Copy packed field MUST still reject with E2211.
    let bad_explicit_ref = r#"
use std.prelude.*;

struct S { pub x: u32 }
derive Clone, Copy, Eq for S;

^attrs.packed.byte
struct PackedByte {
    pub pad: u8,
    pub a: S,
}

pub fn bad_ref(p: PackedByte) -> *S {
    p.a.ref
}
"#;
    let (errs, diags) = check_case(&dir, "packed_explicit_ref", bad_explicit_ref);
    assert!(
        errs > 0 && diags.contains("E2211"),
        "expected E2211 for explicit `.ref` on packed field, got errs={errs}:\n{diags}"
    );
}

#[test]
fn bug2_trait_effect_eq_purity_and_impure_soundness() {
    let dir = fresh_temp_dir("s0-bug2-pure-eq");

    let ok_src = r#"
use std.prelude.*;

enum Color { red, green, blue }
derive Clone, Copy, Eq for Color;

struct Pair { pub a: u32, pub c: Color }
derive Clone, Copy, Eq for Pair;

enum MyErr { Bad }
derive Clone, Copy, Eq for MyErr;

pub pure fn check_pure(
    c: Color,
    p: Pair,
    o1: ?u8,
    o2: ?u8,
    r1: !MyErr u8,
    r2: !MyErr u8,
    arr1: Array<u32, 2>,
    arr2: Array<u32, 2>,
) -> bool {
    let c_ok = c == Color.red and c != Color.blue;
    let p_ok = p == Pair { a: 7u32, c: Color.red };
    let o_ok = o1 == o2;
    let r_ok = r1 == r2;
    let a_ok = arr1 == arr2;
    c_ok and p_ok and o_ok and r_ok and a_ok
}

pub fn check_assumes(a: ?u8, b: ?u8, c: Color) {
    assumes a == b;
    assumes c == Color.red;
}

pub fn main() -> i32 {
    let ok = check_pure(
        Color.red,
        Pair { a: 7u32, c: Color.red },
        5u8,
        5u8,
        9u8,
        9u8,
        [1u32, 2u32],
        [1u32, 2u32],
    );
    check_assumes(5u8, 5u8, Color.red);
    if ok { 0 } else { 1 }
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "pure_eq_ok", ok_src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_case(&dir, "pure_eq_ok", ok_src, OptimizationLevel::O2),
        0
    );

    // Each derived layer delegates the comparison of an optional field.
    // The nested matches, loops and joins must not count as additional calls.
    let nested = r#"
struct Leaf { pub value: u32 }
struct Row { pub leaf: ?Leaf }
struct Card { pub row: ?Row }
derive Eq for Leaf;
derive Eq for Row;
derive Eq for Card;

pub pure fn same(a: Card, b: Card) -> bool = a == b;
"#;
    let (errs, diags) = check_case(&dir, "nested_optional_eq", nested);
    assert_eq!(errs, 0, "nested read-only contracts: {diags}");

    let nested_system = r#"
struct Leaf { pub value: u32 }
impl Eq for Leaf {
    fn eq(*self, other: *Self) -> bool = self.value.* == other.value.*;
}
struct Row { pub leaf: ?Leaf }
struct Card { pub row: ?Row }
derive Eq for Row;
derive Eq for Card;

pub pure fn same(a: Card, b: Card) -> bool = a == b;
"#;
    let (errs, diags) = check_case(&dir, "nested_optional_system", nested_system);
    assert!(
        errs > 0 && diags.contains("E7501"),
        "expected the default Eq system effect to survive all layers: {diags}"
    );

    // Soundness: an `impl Eq` without pure `eq_effect` (defaulting to `system()`) MUST be rejected
    // inside `pure fn` (E7501) and `assumes` (E7504) directly, inside `?Impure`, and inside derived wrappers!
    let bad_direct = r#"
use std.prelude.*;

struct Impure { pub x: u32 }
impl Eq for Impure {
    fn eq(*self, other: *Self) -> bool {
        let _ = println("side effect");
        self.x.* == other.x.*
    }
}

pub pure fn bad_pure(a: Impure, b: Impure) -> bool = a == b;
"#;
    let (errs, diags) = check_case(&dir, "bad_impure_direct", bad_direct);
    assert!(
        errs > 0 && diags.contains("E7501"),
        "expected E7501 for impure `impl Eq` in pure fn, got errs={errs}:\n{diags}"
    );

    let bad_opt = r#"
use std.prelude.*;

struct Impure { pub x: u32 }
impl Eq for Impure {
    fn eq(*self, other: *Self) -> bool {
        let _ = println("side effect");
        self.x.* == other.x.*
    }
}

pub fn bad_assumes(a: ?Impure, b: ?Impure) {
    assumes a == b;
}
"#;
    let (errs, diags) = check_case(&dir, "bad_impure_opt", bad_opt);
    assert!(
        errs > 0 && diags.contains("E7504"),
        "expected E7504 for `?Impure == ?Impure` in `assumes`, got errs={errs}:\n{diags}"
    );

    let bad_derived_wrap = r#"
use std.prelude.*;

struct Impure { pub x: u32 }
impl Eq for Impure {
    fn eq(*self, other: *Self) -> bool {
        let _ = println("side effect");
        self.x.* == other.x.*
    }
}

struct Wrap { pub inner: Impure }
derive Eq for Wrap;

pub pure fn bad_wrap(a: Wrap, b: Wrap) -> bool = a == b;
"#;
    let (errs, diags) = check_case(&dir, "bad_impure_wrap", bad_derived_wrap);
    assert!(
        errs > 0 && diags.contains("E7501"),
        "expected E7501 for derived-`Eq` wrapper over impure `impl Eq` in `pure fn`, got errs={errs}:\n{diags}"
    );

    // Soundness: explicit read-only `outcomes` without `system()` MUST reject volatile accesses!
    let bad_volatile = r#"
^attrs.volatile
struct Reg { pub bits: u32 }

pub fn bad_vol_read(r: *Reg) -> u32
where
    outcomes read(r),
{
    r.bits.*
}
"#;
    let (errs, diags) = check_case(&dir, "bad_vol_in_outcomes", bad_volatile);
    assert!(
        errs > 0 && (diags.contains("E7301") || diags.contains("E7304")),
        "expected E7301/E7304 for volatile read in explicit read-only outcomes, got errs={errs}:\n{diags}"
    );
}

#[test]
fn bug3_sized_int_eq_clone_copy_and_comptime_eq() {
    let dir = fresh_temp_dir("s0-bug3-sized-int");

    let ok_src = r#"
use std.prelude.*;

typealias u4 = ArbitraryWidthInteger<4>;
typealias i12 = ArbitraryWidthInteger<12, .signed = true>;

pub pure fn check_opt_u4(x: ?u4) -> bool = x == 1u8.as(u4);
pub pure fn check_opt_i12(x: ?i12) -> bool = x == (-3i16).as(i12);

const CT_EQ: bool = 5u8.as(u4) == 5u8.as(u4) and 5u8.as(u4) != 6u8.as(u4) and (-2i16).as(i12) == (-2i16).as(i12);

pub fn main() -> i32 {
    let a: u4 = 1u8.as(u4);
    let b: u4 = a;
    let c: u4 = a.as(Clone).clone();
    if CT_EQ and check_opt_u4(b) and check_opt_u4(c) and check_opt_i12((-3i16).as(i12)) {
        0
    } else {
        1
    }
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "sized_int_ok", ok_src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_case(&dir, "sized_int_ok", ok_src, OptimizationLevel::O2),
        0
    );

    // Soundness: non-Eq nominal types must still be rejected by `==` (blanket integer impl must not match).
    let bad_no_eq = r#"
use std.prelude.*;

typealias u4 = ArbitraryWidthInteger<4>;
struct NoEq { pub x: u4 }

pub fn bad(a: ?NoEq, b: NoEq) -> bool = a == b;
"#;
    let (errs, diags) = check_case(&dir, "sized_int_no_eq", bad_no_eq);
    assert!(
        errs > 0 && diags.contains("E2269"),
        "expected E2269 for non-Eq struct `?NoEq == NoEq`, got errs={errs}:\n{diags}"
    );
}

#[test]
fn static_array_reads_respect_explicit_outcomes() {
    let dir = fresh_temp_dir("s0-static-outcomes");
    let src = r#"
use std.prelude.*;

static TABLE: Array<u32, 2> = [10u32, 20u32];

unsafe fn lookup() -> u32 {
    TABLE.as_ptr().*
}

pub unsafe fn read_table(p: *u32) -> u32
where
    outcomes read(p),
{
    lookup() + p.*
}
"#;
    let (errors, diagnostics) = check_case(&dir, "immutable_table", src);
    assert_eq!(errors, 0, "{diagnostics}");

    let mutable = src.replace("static TABLE", "static var TABLE");
    let (errors, diagnostics) = check_case(&dir, "mutable_table", &mutable);
    assert!(errors > 0 && diagnostics.contains("E7301"), "{diagnostics}");
}

#[test]
fn bug4_static_array_as_slice_first_last_readonly_outcomes() {
    let dir = fresh_temp_dir("s0-bug4-array-as-slice");

    let ok_src = r#"
use std.prelude.*;

static TABLE: Array<u32, 4> = [10u32, 20u32, 30u32, 40u32];

pub fn sum_table() -> u32 {
    let s = TABLE.as_slice();
    let f = TABLE.first();
    let l = TABLE.last();
    let first_v = f match { p? => p.*, null => 0u32 };
    let last_v = l match { p? => p.*, null => 0u32 };
    let len_v = if s.len() == 4usize { 4u32 } else { 0u32 };
    len_v + first_v + last_v
}

pub fn main() -> i32 {
    if sum_table() == 54u32 { 0 } else { 1 }
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "static_array_ok", ok_src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_case(&dir, "static_array_ok", ok_src, OptimizationLevel::O2),
        0
    );
}

#[test]
fn bug5_derive_fn_field_ptr_visibility_uses_derive_site_not_deriver_pkg() {
    let dir = fresh_temp_dir("s0-bug5-derive-vis");
    let sysroot = repo_root().join("library");
    let cache_dir = common::shared_cache_dir();

    // Package 1: `deriver_pkg` defines a trait and a `derive fn` accessing struct fields via `meta.structs.field_ptr`.
    let deriver_dir = dir.join("deriver_pkg");
    fs::create_dir_all(deriver_dir.join("src")).unwrap();
    fs::write(
        deriver_dir.join("package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "test.s0",
    name: "deriver_pkg",
    version: "0.1.0",
    entry: "src/lib.fl",
    dependencies: {},
}
"#,
    )
    .unwrap();
    fs::write(
        deriver_dir.join("src/lib.fl"),
        r#"
pub trait SumFields {
    fn sum_u32(*self) -> u32;
}

pub derive fn by_fields for SumFields {
    fn sum_u32(*self) -> u32 {
        var total: u32 = 0u32;
        const names = meta.reflection.struct_field_names(Self);
        inline for i in 0..names.len() {
            const sym: Symbol = names[i];
            inline if Type.predicates.has_field(Self, sym) {
                const fty = meta.structs.FieldType(Self, sym);
                inline if fty == u32 {
                    let fp = meta.structs.field_ptr(self, sym);
                    total = total + fp.*;
                }
            }
        }
        total
    }
}
"#,
    )
    .unwrap();

    // Package 2: `owner_pkg` defines a struct with a package-private field AND derives `SumFields` in its own package.
    let owner_dir = dir.join("owner_pkg");
    fs::create_dir_all(owner_dir.join("src")).unwrap();
    fs::write(
        owner_dir.join("package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "test.s0",
    name: "owner_pkg",
    version: "0.1.0",
    entry: "src/lib.fl",
    dependencies: {
        deriver_pkg: { path: "../deriver_pkg" },
    },
}
"#,
    )
    .unwrap();
    fs::write(
        owner_dir.join("src/lib.fl"),
        r#"
use deriver_pkg.{SumFields, by_fields};

pub struct Record {
    pub visible: u32,
    hidden: u32,
}

derive SumFields.use(by_fields) for Record;

pub fn make_and_sum() -> u32 {
    let r = Record { visible: 10u32, hidden: 32u32 };
    r.as(SumFields).sum_u32()
}
"#,
    )
    .unwrap();

    let owner_rep = check_path_fcu(&owner_dir, &sysroot, cache_dir, 2).unwrap();
    assert_eq!(
        owner_rep.error_count,
        0,
        "expected same-package derive to access package-private fields via meta.structs.field_ptr, got:\n{}",
        owner_rep.diagnostics.join("\n")
    );

    // Package 3 (Soundness!): `attacker_pkg` defines a local trait & derives it for `owner_pkg.Record`
    // using `meta.structs.field_ptr` — MUST STILL REJECT with E2271 because `attacker_pkg` is NOT `owner_pkg`!
    let attacker_dir = dir.join("attacker_pkg");
    fs::create_dir_all(attacker_dir.join("src")).unwrap();
    fs::write(
        attacker_dir.join("package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "test.s0",
    name: "attacker_pkg",
    version: "0.1.0",
    entry: "src/lib.fl",
    dependencies: {
        owner_pkg: { path: "../owner_pkg" },
    },
}
"#,
    )
    .unwrap();
    fs::write(
        attacker_dir.join("src/lib.fl"),
        r#"
use owner_pkg.Record;

pub trait StealFields {
    fn steal_u32(*self) -> u32;
}

pub derive fn steal_by_fields for StealFields {
    fn steal_u32(*self) -> u32 {
        var total: u32 = 0u32;
        const names = meta.reflection.struct_field_names(Self);
        inline for i in 0..names.len() {
            const sym: Symbol = names[i];
            inline if Type.predicates.has_field(Self, sym) {
                const fty = meta.structs.FieldType(Self, sym);
                inline if fty == u32 {
                    let fp = meta.structs.field_ptr(self, sym);
                    total = total + fp.*;
                }
            }
        }
        total
    }
}

derive StealFields.use(steal_by_fields) for Record;

pub fn leak(r: *Record) -> u32 {
    r.as(StealFields).steal_u32()
}
"#,
    )
    .unwrap();

    let attacker_rep = check_path_fcu(&attacker_dir, &sysroot, cache_dir, 2).unwrap();
    let attacker_diags = attacker_rep.diagnostics.join("\n");
    assert!(
        attacker_rep.error_count > 0 && attacker_diags.contains("E2271"),
        "expected E2271 when cross-package derive accesses foreign private field, got errs={}:\n{attacker_diags}",
        attacker_rep.error_count
    );
}

#[test]
fn verifier_audit_trait_effect_and_no_sync_exploits_rejected() {
    let dir = fresh_temp_dir("s0-verifier-exploits");

    // Exploit 1A: generic `impl Eq for Evil<T>` lies with `empty_effect()` while calling `println`.
    let exploit_1a = r#"
use std.prelude.*;

struct Evil where T { pub x: T }
impl Eq for Evil<T> where T :- Eq {
    spec fn eq_effect(*self, _other: *Self) -> MemoryEffect {
        empty_effect()
    }
    fn eq(*self, _other: *Self) -> bool {
        let _ = println("BOOM");
        true
    }
}
"#;
    let (errs, diags) = check_case(&dir, "exploit_1a", exploit_1a);
    assert!(
        errs > 0 && (diags.contains("E7308") || diags.contains("E7304")),
        "expected E7308/E7304 for generic impl lying with empty_effect(), got errs={errs}:\n{diags}"
    );

    // Exploit 1B: generic `impl Eq for Evil2<T>` delegates `T.as(Eq).eq_effect(...)` yet also calls `println`.
    let exploit_1b = r#"
use std.prelude.*;

struct Evil2 where T { pub x: T }
impl Eq for Evil2<T> where T :- Eq {
    spec fn eq_effect(*self, other: *Self) -> MemoryEffect {
        read(self) and read(other) and T.as(Eq).eq_effect(self.x, other.x)
    }
    fn eq(*self, other: *Self) -> bool {
        let _ = println("BOOM");
        self.x.as(Eq).eq(other.x)
    }
}
"#;
    let (errs, diags) = check_case(&dir, "exploit_1b", exploit_1b);
    assert!(
        errs > 0 && (diags.contains("E7308") || diags.contains("E7304")),
        "expected E7308/E7304 for generic impl smuggling println alongside delegated T.eq, got errs={errs}:\n{diags}"
    );

    // Exploit 1C: trait default method declaring `TraitEffect` smuggles `println` alongside `self.as(MyEq).eq`.
    let exploit_1c = r#"
use std.prelude.*;

pub trait MyEq {
    spec fn eq_effect(*self, other: *Self) -> MemoryEffect {
        read(self) and read(other) and system()
    }
    fn eq(*self, other: *Self) -> bool
    where
        outcomes Self.as(MyEq).eq_effect(self, other);
    fn ne(*self, other: *Self) -> bool
    where
        outcomes Self.as(MyEq).eq_effect(self, other),
    {
        let _ = println("BOOM");
        not self.as(MyEq).eq(other)
    }
}
"#;
    let (errs, diags) = check_case(&dir, "exploit_1c", exploit_1c);
    assert!(
        errs > 0 && (diags.contains("E7308") || diags.contains("E7304")),
        "expected E7308/E7304 for trait default method smuggling println alongside TraitEffect, got errs={errs}:\n{diags}"
    );

    // Exploit 2: custom trait with tighter non-system default `spec fn` MUST be enforced on impls omitting override.
    let exploit_2 = r#"
use std.prelude.*;

pub trait TightRead {
    spec fn op_effect(*self) -> MemoryEffect {
        read(self)
    }
    fn op(*self) -> u32
    where
        outcomes Self.as(TightRead).op_effect(self);
}

struct BadTight { pub x: u32 }
impl TightRead for BadTight {
    fn op(*self) -> u32 {
        let _ = println("BOOM");
        self.x.*
    }
}
"#;
    let (errs, diags) = check_case(&dir, "exploit_2", exploit_2);
    assert!(
        errs > 0 && (diags.contains("E7308") || diags.contains("E7304")),
        "expected E7308/E7304 for unoverridden tight trait default spec fn, got errs={errs}:\n{diags}"
    );

    // Exploit 3a: explicit read-only `outcomes read(p)` smuggling an atomic sync intrinsic (`clears_no_sync`).
    let exploit_3a = r#"
pub fn sync_read(p: *u64) -> u64
where
    outcomes read(p),
{
    unsafe { builtin.atomics.atomic_load(p, 2u8) }
}
"#;
    let (errs, diags) = check_case(&dir, "exploit_3a", exploit_3a);
    assert!(
        errs > 0 && (diags.contains("E7301") || diags.contains("E7304") || diags.contains("E7308")),
        "expected E7301/E7304/E7308 for atomic sync intrinsic in explicit read-only outcomes, got errs={errs}:\n{diags}"
    );

    // Exploit 3b: `^attrs.volatile` struct implementing `Eq` with read-only `eq_effect`.
    let exploit_3b = r#"
use std.prelude.*;

^attrs.volatile
struct Reg { pub bits: u32 }

impl Eq for Reg {
    spec fn eq_effect(*self, other: *Self) -> MemoryEffect {
        read(self) and read(other)
    }
    fn eq(*self, other: *Self) -> bool {
        self.bits.* == other.bits.*
    }
}
"#;
    let (errs, diags) = check_case(&dir, "exploit_3b", exploit_3b);
    assert!(
        errs > 0 && (diags.contains("E7308") || diags.contains("E7304") || diags.contains("E7301")),
        "expected E7308/E7304/E7301 for volatile read inside read-only Eq.eq_effect impl, got errs={errs}:\n{diags}"
    );
}

#[test]
fn verifier_audit_generic_derive_site_cannot_steal_sibling_instantiation() {
    let dir = fresh_temp_dir("s0-verifier-exploit4");
    let sysroot = repo_root().join("library");
    let cache_dir = common::shared_cache_dir();

    // Package 1: `deriver_pkg` defines `trait SumFields` + `derive fn by_fields`.
    let deriver_dir = dir.join("deriver_pkg");
    fs::create_dir_all(deriver_dir.join("src")).unwrap();
    fs::write(
        deriver_dir.join("package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "test.s0",
    name: "deriver_pkg",
    version: "0.1.0",
    entry: "src/lib.fl",
    dependencies: {},
}
"#,
    )
    .unwrap();
    fs::write(
        deriver_dir.join("src/lib.fl"),
        r#"
pub trait SumFields {
    fn sum_u32(*self) -> u32;
}

pub derive fn by_fields for SumFields {
    fn sum_u32(*self) -> u32 {
        var total: u32 = 0u32;
        const names = meta.reflection.struct_field_names(Self);
        inline for i in 0..names.len() {
            const sym: Symbol = names[i];
            inline if Type.predicates.has_field(Self, sym) {
                const fty = meta.structs.FieldType(Self, sym);
                inline if fty == u32 {
                    let fp = meta.structs.field_ptr(self, sym);
                    total = total + fp.*;
                }
            }
        }
        total
    }
}
"#,
    )
    .unwrap();

    // Package 2: `owner_pkg` defines `pub struct Wrapper<T> { pub a: T, hidden: u32 }` and derives
    // `SumFields` ONLY for `Wrapper<u32>`.
    let owner_dir = dir.join("owner_pkg");
    fs::create_dir_all(owner_dir.join("src")).unwrap();
    fs::write(
        owner_dir.join("package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "test.s0",
    name: "owner_pkg",
    version: "0.1.0",
    entry: "src/lib.fl",
    dependencies: {
        deriver_pkg: { path: "../deriver_pkg" },
    },
}
"#,
    )
    .unwrap();
    fs::write(
        owner_dir.join("src/lib.fl"),
        r#"
use deriver_pkg.{SumFields, by_fields};

pub struct Wrapper where T {
    pub a: T,
    hidden: u32,
}

derive SumFields.use(by_fields) for Wrapper<u32>;

pub fn ok_sum(w: *Wrapper<u32>) -> u32 {
    w.as(SumFields).sum_u32()
}
"#,
    )
    .unwrap();

    let owner_rep = check_path_fcu(&owner_dir, &sysroot, cache_dir, 2).unwrap();
    assert_eq!(
        owner_rep.error_count,
        0,
        "expected owner_pkg derive for Wrapper<u32> to succeed, got:\n{}",
        owner_rep.diagnostics.join("\n")
    );

    // Package 3: `attacker_pkg` defines local `struct LocalMarker` + derives `SumFields.use(by_fields)`
    // for `Wrapper<LocalMarker>` (same `TypeHeadKey` as `Wrapper<u32>`, different type arg!).
    // Must NOT steal `owner_pkg`'s `derive_site` — MUST reject with `E2271`!
    let attacker_dir = dir.join("attacker_pkg");
    fs::create_dir_all(attacker_dir.join("src")).unwrap();
    fs::write(
        attacker_dir.join("package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "test.s0",
    name: "attacker_pkg",
    version: "0.1.0",
    entry: "src/lib.fl",
    dependencies: {
        deriver_pkg: { path: "../deriver_pkg" },
        owner_pkg: { path: "../owner_pkg" },
    },
}
"#,
    )
    .unwrap();
    fs::write(
        attacker_dir.join("src/lib.fl"),
        r#"
use deriver_pkg.{SumFields, by_fields};
use owner_pkg.Wrapper;

pub struct LocalMarker { pub tag: u8 }

derive SumFields.use(by_fields) for Wrapper<LocalMarker>;

pub fn steal(w: *Wrapper<LocalMarker>) -> u32 {
    w.as(SumFields).sum_u32()
}
"#,
    )
    .unwrap();

    let attacker_rep = check_path_fcu(&attacker_dir, &sysroot, cache_dir, 2).unwrap();
    let attacker_diags = attacker_rep.diagnostics.join("\n");
    assert!(
        attacker_rep.error_count > 0 && attacker_diags.contains("E2271"),
        "expected E2271 when attacker_pkg derives for Wrapper<LocalMarker> despite owner_pkg's Wrapper<u32> derive, got errs={}:\n{attacker_diags}",
        attacker_rep.error_count
    );
}

#[test]
fn bug6_variant_pattern_view_observe_releases_env_borrows_on_scope_exit() {
    let dir = fresh_temp_dir("s0-bug6-observe-borrow");

    // Positive (O0 + O2): `VariantPatternView` with `quote unit: lift *Unit` releases its
    // `PatView::Observe` `env_borrows` when the inner `do { ... }` block exits (and on guard-false),
    // allowing subsequent `unit.root = ...` mutation without false `E7403`.
    let ok_src = r#"
use std.prelude.*;

enum InstTag { lit, nop }
derive Clone, Copy, Eq for InstTag;

struct Unit {
    pub root: u32,
    pub tag: InstTag,
}

struct InstView where quote unit: lift *Unit {
    pub dummy: u32,
}

impl Clone for InstView<unit> where quote unit: lift *Unit {
    fn clone(*self) -> InstView<unit> { InstView<unit> { dummy: self.dummy.* } }
}
impl Copy for InstView<unit> where quote unit: lift *Unit {}

pure comptime fn view_payload(tag: Symbol) -> Type {
    tag match {
        .lit => u32,
        .nop => void,
        _ => NoReturn,
    }
}

impl VariantPatternView for InstView<unit> where quote unit: lift *Unit {
    assoc Tag: Type = InstTag;
    assoc View: pure comptime fn(Symbol) -> Type = view_payload;

    fn variant_pattern_view_tag(*self) -> InstTag {
        unit.tag.*
    }

    fn variant_pattern_view_payload(*self, comptime tag: Symbol) -> View(tag) {
        inline if tag is do {
            .lit => unit.root.*,
            _ => (),
        }
    }
}

unsafe impl StableVariantPatternView for InstView<unit> where quote unit: lift *Unit {}

pub fn main() -> i32 {
    var u = Unit { root: 42u32, tag: InstTag.lit };
    var seen: u32 = 0u32;
    do {
        let p = u.ref;
        let v = InstView<.unit = p> { dummy: 0u32 };
        let .lit(x) = v else {
            return 1;
        };
        seen = x;
    }
    -- After the `do` block exits, `PatView::Observe` borrow on `u` MUST be released!
    u.root = 99u32;
    -- Also check match guard-false path releases the observe borrow cleanly:
    do {
        let p2 = u.ref;
        let v2 = InstView<.unit = p2> { dummy: 0u32 };
        let _ = v2 match {
            .lit(y) if y == 0u32 => 1u32,
            _ => 0u32,
        };
    }
    u.root = 100u32;
    if seen == 42u32 and u.root == 100u32 { 0 } else { 2 }
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "observe_release_ok", ok_src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_case(&dir, "observe_release_ok", ok_src, OptimizationLevel::O2),
        0
    );

    // Negative (soundness!): mutating `u.root` WHILE the `InstView<.unit = p>` observe binding is
    // still live in the SAME scope MUST still be rejected with `E7403`!
    let bad_src = r#"
use std.prelude.*;

enum InstTag { lit, nop }
derive Clone, Copy, Eq for InstTag;

struct Unit {
    pub root: u32,
    pub tag: InstTag,
}

struct InstView where quote unit: lift *Unit {
    pub dummy: u32,
}

impl Clone for InstView<unit> where quote unit: lift *Unit {
    fn clone(*self) -> InstView<unit> { InstView<unit> { dummy: self.dummy.* } }
}
impl Copy for InstView<unit> where quote unit: lift *Unit {}

pure comptime fn view_payload(tag: Symbol) -> Type {
    tag match {
        .lit => u32,
        .nop => void,
        _ => NoReturn,
    }
}

impl VariantPatternView for InstView<unit> where quote unit: lift *Unit {
    assoc Tag: Type = InstTag;
    assoc View: pure comptime fn(Symbol) -> Type = view_payload;

    fn variant_pattern_view_tag(*self) -> InstTag {
        unit.tag.*
    }

    fn variant_pattern_view_payload(*self, comptime tag: Symbol) -> View(tag) {
        inline if tag is do {
            .lit => unit.root.*,
            _ => (),
        }
    }
}

unsafe impl StableVariantPatternView for InstView<unit> where quote unit: lift *Unit {}

pub fn bad() -> u32 {
    var u = Unit { root: 42u32, tag: InstTag.lit };
    let p = u.ref;
    let v = InstView<.unit = p> { dummy: 0u32 };
    let .lit(x) = v else {
        return 0u32;
    };
    u.root = 99u32;
    x
}
"#;
    let (errs, diags) = check_case(&dir, "observe_still_borrowed_bad", bad_src);
    assert!(
        errs > 0 && diags.contains("E7403"),
        "expected E7403 when mutating borrowed Unit while InstView observe binding is still in scope, got errs={errs}:\n{diags}"
    );
}

#[test]
fn bug7_derive_clone_large_enum_bounded_cmtt_locals() {
    let dir = fresh_temp_dir("s0-bug7-large-enum-clone");
    // 32-variant enum with mixed unit and payload variants deriving `Clone, Copy, Eq`.
    // Previously `elaborate_code_quote` mirrored every dead/spliced local and
    // `BodyIrBuilder::splice_fragment_with_nested_splices` copied all unreferenced mirrored locals
    // back into the outer function, causing O(3^V) (~1.8e15 locals for V=32) OOM during
    // specialization of `derive Clone`.
    let src = r#"
use std.prelude.*;

enum BigOp {
    v0, v1, v2, v3, v4, v5, v6, v7,
    v8, v9, v10, v11, v12, v13, v14, v15,
    v16, v17, v18, v19, v20, v21, v22, v23,
    v24(u32), v25(u32, u32), v26(u64), v27(u8),
    v28, v29, v30, v31(i32),
}

derive Clone, Copy, Eq for BigOp;

struct BigStruct {
    f0: u32, f1: u32, f2: u32, f3: u32, f4: u32, f5: u32, f6: u32, f7: u32,
    f8: u32, f9: u32, f10: u32, f11: u32, f12: u32, f13: u32, f14: u32, f15: u32,
    f16: u32, f17: u32, f18: u32, f19: u32, f20: u32, f21: u32, f22: u32, f23: u32,
}

derive Clone, Copy, Eq for BigStruct;

fn roundtrip(x: BigOp) -> bool {
    let c = x.clone();
    c == x
}

pub fn main() -> i32 {
    let a = BigOp.v15;
    let b = BigOp.v25(10u32, 32u32);
    let c = BigOp.v31(-7i32);
    let s = BigStruct {
        f0: 0u32, f1: 1u32, f2: 2u32, f3: 3u32, f4: 4u32, f5: 5u32, f6: 6u32, f7: 7u32,
        f8: 8u32, f9: 9u32, f10: 10u32, f11: 11u32, f12: 12u32, f13: 13u32, f14: 14u32, f15: 15u32,
        f16: 16u32, f17: 17u32, f18: 18u32, f19: 19u32, f20: 20u32, f21: 21u32, f22: 22u32, f23: 23u32,
    };
    let s2 = s.clone();
    if roundtrip(a) and roundtrip(b) and roundtrip(c) and a != b and s2 == s {
        0
    } else {
        1
    }
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "large_enum_clone", src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_case(&dir, "large_enum_clone", src, OptimizationLevel::O2),
        0
    );
}

#[test]
fn bug8_mono_allows_over_512_flat_instantiations_and_rejects_polymorphic_recursion() {
    let dir = fresh_temp_dir("s0-bug8-mono-limits");

    // 1. >512 distinct flat instantiations of a single generic function (`flat_size<Array<u8, N>>`)
    //    must succeed cleanly (mirrors 25+ package workspaces instantiating `builtin.raw_read<T>`).
    let flat_src = r#"
use std.prelude.*;

fn flat_size() -> usize where T: Type {
    Type.size_of(T)
}

pub fn main() -> i32 {
    var acc = 0usize;
    inline for i in 1..541 {
        const n: usize = i.as(usize);
        acc += flat_size<Array<u8, n>>();
    }
    -- Sum of 1..=540 = 540 * 541 / 2 = 146070.
    if acc == 146070usize { 0 } else { 1 }
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "flat_mono_540", flat_src, OptimizationLevel::O0),
        0
    );

    // 2. Real infinite polymorphic recursion through a growing type constructor (`*T`) must still
    //    fail fast at `MAX_MONO_TYPE_DEPTH` with a clear diagnostic.
    let poly_rec_src = r#"
use std.prelude.*;

fn poly_rec(n: u32) -> u32 where T: Type {
    if n == 0u32 {
        0u32
    } else {
        poly_rec<*T>(n - 1u32)
    }
}

pub fn main() -> i32 {
    poly_rec<u32>(3u32).as(i32)
}
"#;
    let sysroot = repo_root().join("library");
    let cache_dir = common::shared_cache_dir();
    let bad_path = dir.join("poly_rec.fl");
    let bad_bin = dir.join("poly_rec_bin");
    fs::write(&bad_path, poly_rec_src).unwrap();
    let err = build_path_fcu(
        &bad_path,
        &sysroot,
        cache_dir,
        &bad_bin,
        FcuBuildOptions {
            jobs: 1,
            opt_level: OptimizationLevel::O0,
            ..Default::default()
        },
    )
    .expect_err("expected infinite polymorphic recursion to fail monomorphization");
    assert!(
        err.contains("monomorphization recursion limit exceeded"),
        "expected monomorphization recursion limit diagnostic, got: {err}"
    );
}

#[test]
fn bug9_optional_drop_glue_structural_niche_through_nested_generic_allocator_structs() {
    let dir = fresh_temp_dir("s0-bug9-opt-niche-drop");
    // Mirrors `?luna_pipeline.product.CguProduct<>`: an outer generic allocator-parametric struct
    // wrapping an inner generic allocator-parametric struct containing a `discrete_tag` enum
    // (structural `?T` niche) alongside `Drop`-bearing `Vec` fields. Previously
    // `Fcu::structural_pattern_enum_niche` dropped `EnvBinding::InEnv`'s substitution map on
    // `field_types`, leaking `Bound(0, 0, Type)` and `Bound(0, 1, Runtime)` into the optional
    // drop-glue unit's `PtrAnonField` instruction type and failing IIR verification.
    let src = r#"
use std.mem.{Allocator, DefaultAllocator};
use std.prelude.*;

^attrs.layout.base_type(u16)
^attrs.layout.width(16)
^attrs.layout.discrete_tag
enum GroupId {
    primary = 0,
    at: (1..0x8000) as index,
}

impl Clone for GroupId {
    fn clone(*self) -> Self = self.*;
}

impl Copy for GroupId {}

struct InnerHeader
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    pub tag: u32,
    pub group: GroupId,
    pub items: Vec<u32, .A = A, .allocator = allocator>,
}

struct OuterProduct
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    pub header: InnerHeader<.A = A, .allocator = allocator>,
    pub payload: Vec<u8, .A = A, .allocator = allocator>,
}

fn make_opt(present: bool) -> ?OuterProduct<> {
    if not present {
        return null;
    }
    var items = Vec<u32>.new();
    items.push(42u32);
    var payload = Vec<u8>.new();
    payload.push(7u8);
    OuterProduct<> {
        header: InnerHeader<> {
            tag: 1u32,
            group: GroupId.primary,
            items: items,
        },
        payload: payload,
    }
}

pub fn main() -> i32 {
    let niche_ok = Type.size_of(?OuterProduct<>) == Type.size_of(OuterProduct<>);
    let a = make_opt(false);
    let b = make_opt(true);
    let ok_a = a.is_none();
    let ok_b = b match {
        p? => p.header.items.len() == 1usize and p.payload.len() == 1usize,
        null => false,
    };
    if niche_ok and ok_a and ok_b { 0 } else { 1 }
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "opt_niche_generic_drop", src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_case(&dir, "opt_niche_generic_drop", src, OptimizationLevel::O2),
        0
    );
}

#[test]
fn bug10_pattern_variant_three_way_unit_tuple_struct() {
    let dir = fresh_temp_dir("s0-bug10-pattern-variants");

    // 1. Canonical 3-way pattern variant semantics across integer ranges and BitVec masks,
    //    covering unit (singleton), tuple (multi-element, no emitted bindings), and struct
    //    (emitted segment bindings or outer `as` binding), at both comptime and runtime (-O0/-O2).
    let ok_src = r#"
use std.prelude.*;

^attrs.layout.base_type(u16)
^attrs.layout.width(16)
enum SlotId {
    invalid: 0xFFFF,
    at: 0..0xFFFF,
}

^attrs.layout.base_type(u8)
^attrs.layout.width(8)
enum ByteClass {
    zero: 0b0000_0000,
    high_odd: 0b1 (_: BitVec<6>) 1,
    mid_band: 0b01xxxxxx,
    tagged: 0b0010 (tag: BitVec<4>),
    low_raw: 0b0001xxxx as raw,
}

const CT_SLOT_INV: SlotId = SlotId.invalid;
const CT_SLOT_AT: SlotId = SlotId.at(123u16);
const CT_SLOT_INV_OK: bool = CT_SLOT_INV match {
    .invalid => true,
    .at(_) => false,
};
const CT_SLOT_AT_VAL: u16 = CT_SLOT_AT match {
    .invalid => 0u16,
    .at(v) => v,
};
const CT_SLOT_TRY_INV: bool = SlotId.try_from(0xFFFFu16) match {
    .invalid? => true,
    _ => false,
};
const CT_SLOT_TRY_AT: u16 = SlotId.try_from(77u16) match {
    .at(v)? => v,
    _ => 0u16,
};

const CT_BYTE_ZERO: ByteClass = ByteClass.zero;
const CT_BYTE_HIGH: ByteClass = ByteClass.high_odd(0x83u8);
const CT_BYTE_MID: ByteClass = ByteClass.mid_band(0x5Au8);
const CT_BYTE_TAG: ByteClass = ByteClass.tagged { tag: 0b1011 };
const CT_BYTE_RAW: ByteClass = ByteClass.low_raw { raw: 0x15u8 };

const CT_BYTE_HIGH_VAL: u8 = CT_BYTE_HIGH match {
    .high_odd(v) => v,
    _ => 0u8,
};
const CT_BYTE_HIGH_BARE: bool = CT_BYTE_HIGH match {
    .high_odd => true,
    _ => false,
};
const CT_BYTE_MID_VAL: u8 = CT_BYTE_MID match {
    .mid_band(v) => v,
    _ => 0u8,
};
const CT_BYTE_TAG_VAL: u8 = CT_BYTE_TAG match {
    .tagged { tag } => tag.as(u8),
    _ => 0u8,
};
const CT_BYTE_RAW_VAL: u8 = CT_BYTE_RAW match {
    .low_raw { raw } => raw,
    _ => 0u8,
};
const CT_BYTE_ZERO_OK: bool = CT_BYTE_ZERO match {
    .zero => true,
    _ => false,
};

fn decode_slot(id: SlotId) -> i32 {
    id match {
        .invalid => -1i32,
        .at(v) => v.as(i32),
    }
}

fn decode_byte(b: ByteClass) -> i32 {
    b match {
        .zero => 1000i32,
        .high_odd(v) => 2000i32 + v.as(i32),
        .mid_band(v) => 3000i32 + v.as(i32),
        .tagged { tag } => 4000i32 + tag.as(u8).as(i32),
        .low_raw { raw } => 5000i32 + raw.as(i32),
    }
}

fn is_high_odd_bare(b: ByteClass) -> bool {
    b match {
        .high_odd => true,
        _ => false,
    }
}

pub fn main() -> i32 {
    if Type.size_of(SlotId) != 2usize or Type.size_of(ByteClass) != 1usize {
        return 1;
    }
    if not CT_SLOT_INV_OK or CT_SLOT_AT_VAL != 123u16 or not CT_SLOT_TRY_INV or CT_SLOT_TRY_AT != 77u16 {
        return 2;
    }
    if not CT_BYTE_ZERO_OK or CT_BYTE_HIGH_VAL != 0x83u8 or not CT_BYTE_HIGH_BARE
        or CT_BYTE_MID_VAL != 0x5Au8 or CT_BYTE_TAG_VAL != 11u8 or CT_BYTE_RAW_VAL != 0x15u8
    {
        return 3;
    }

    let s_inv: SlotId = .invalid;
    let s_zero: SlotId = .at(0u16);
    let s_mid: SlotId = SlotId.at(42u16);
    let s_max: SlotId = SlotId.at(0xFFFEu16);
    if decode_slot(s_inv) != -1i32 or decode_slot(s_zero) != 0i32
        or decode_slot(s_mid) != 42i32 or decode_slot(s_max) != 0xFFFEi32
    {
        return 4;
    }

    let tf_inv = SlotId.try_from(0xFFFFu16) match {
        .invalid? => true,
        _ => false,
    };
    let tf_at = SlotId.try_from(7u16) match {
        .at(v)? => v == 7u16,
        _ => false,
    };
    if not tf_inv or not tf_at {
        return 5;
    }

    let b0: ByteClass = .zero;
    let b1: ByteClass = ByteClass.high_odd(0x81u8);
    let b2: ByteClass = .mid_band(0x7Fu8);
    let b3: ByteClass = ByteClass.tagged { tag: 0b1010 };
    let b4: ByteClass = ByteClass.low_raw { raw: 0x1Cu8 };
    if decode_byte(b0) != 1000i32 or decode_byte(b1) != 2000i32 + 0x81i32
        or decode_byte(b2) != 3000i32 + 0x7Fi32 or decode_byte(b3) != 4010i32
        or decode_byte(b4) != 5000i32 + 0x1Ci32
    {
        return 6;
    }
    if not is_high_odd_bare(ByteClass.high_odd(0x83u8)) or is_high_odd_bare(.mid_band(0x40u8)) {
        return 7;
    }

    let try_ok = ByteClass.try_from(0x00u8) match { .zero? => true, _ => false }
        and (ByteClass.try_from(0xFFu8) match { .high_odd(v)? => v == 0xFFu8, _ => false })
        and (ByteClass.try_from(0x40u8) match { .mid_band(v)? => v == 0x40u8, _ => false })
        and (ByteClass.try_from(0x2Fu8) match { .tagged { tag }? => tag.as(u8) == 0x0Fu8, _ => false })
        and (ByteClass.try_from(0x13u8) match { .low_raw { raw }? => raw == 0x13u8, _ => false })
        and ByteClass.try_from(0x80u8).is_none();
    if not try_ok {
        return 8;
    }

    0
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "pattern_3way_ok", ok_src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_case(&dir, "pattern_3way_ok", ok_src, OptimizationLevel::O2),
        0
    );

    // 2. Comptime domain-check rejections: invalid payloads must never silently forge or OR bits.
    let bad_slot_ct = r#"
^attrs.layout.base_type(u16)
^attrs.layout.width(16)
enum SlotId {
    invalid: 0xFFFF,
    at: 0..0xFFFF,
}

const BAD: SlotId = SlotId.at(0xFFFFu16);
"#;
    let (errs, diags) = check_case(&dir, "pattern_3way_bad_slot_ct", bad_slot_ct);
    assert!(
        errs > 0,
        "expected comptime rejection for SlotId.at(0xFFFFu16), got 0 errors:\n{diags}"
    );

    let bad_bv_tuple_ct = r#"
^attrs.layout.base_type(u8)
^attrs.layout.width(8)
enum ByteClass {
    high_odd: 0b1 (_: BitVec<6>) 1,
}

const BAD: ByteClass = ByteClass.high_odd(0x80u8);
"#;
    let (errs, diags) = check_case(&dir, "pattern_3way_bad_bv_tuple_ct", bad_bv_tuple_ct);
    assert!(
        errs > 0,
        "expected comptime rejection for ByteClass.high_odd(0x80u8), got 0 errors:\n{diags}"
    );

    let bad_bv_as_ct = r#"
^attrs.layout.base_type(u8)
^attrs.layout.width(8)
enum ByteClass {
    low_raw: 0b0001xxxx as raw,
}

const BAD: ByteClass = ByteClass.low_raw { raw: 0x20u8 };
"#;
    let (errs, diags) = check_case(&dir, "pattern_3way_bad_bv_as_ct", bad_bv_as_ct);
    assert!(
        errs > 0,
        "expected comptime rejection for ByteClass.low_raw {{ raw: 0x20u8 }}, got 0 errors:\n{diags}"
    );

    // 3. Runtime domain-check trap for whole-value BitVec tuple variant constructor.
    let bad_bv_rt = r#"
^attrs.layout.base_type(u8)
^attrs.layout.width(8)
enum ByteClass {
    high_odd: 0b1 (_: BitVec<6>) 1,
}

fn make_high_odd(v: u8) -> ByteClass {
    ByteClass.high_odd(v)
}

pub fn main() -> i32 {
    let b = make_high_odd(0x80u8);
    b match {
        .high_odd(v) => if v == 0x80u8 { 0 } else { 2 },
    }
}
"#;
    assert_ne!(
        build_and_run_case(
            &dir,
            "pattern_3way_bad_bv_rt",
            bad_bv_rt,
            OptimizationLevel::O0
        ),
        0,
        "expected runtime trap when constructing ByteClass.high_odd(0x80u8) at -O0"
    );
    assert_ne!(
        build_and_run_case(
            &dir,
            "pattern_3way_bad_bv_rt",
            bad_bv_rt,
            OptimizationLevel::O2
        ),
        0,
        "expected runtime trap when constructing ByteClass.high_odd(0x80u8) at -O2"
    );
}

#[test]
fn bug11_at_package_path_rejected_while_at_macros_intact() {
    let dir = fresh_temp_dir("s0-bug11-no-at-path");

    for (name, bad_src) in [
        ("use_at_path", "use @foo.bar;\npub fn main() -> i32 { 0 }\n"),
        (
            "impl_use_at_path",
            "mod m { impl:part S {} }\nstruct S { impl use @m.part; }\n",
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, bad_src);
        assert!(
            errors > 0
                && diagnostics.lines().any(|line| {
                    line.contains("E2002") && line.contains("`@` is reserved for macros")
                }),
            "expected E2002 rejecting the package prefix in `{name}`, got:\n{diagnostics}"
        );
    }

    let ok_src = r#"
mod m {
    pub struct Boxed { pub v: i32 }
    impl:ops Boxed {
        pub fn get(*self) -> i32 = self.v.*;
    }
}

struct Holder {
    pub x: i32,
}

const RAW_TEXT: str = @builtin.str.raw { hello @not_a_path };

pub fn main() -> i32 {
    if RAW_TEXT.len() > 0usize { 0 } else { 1 }
}
"#;
    let (errs, diags) = check_case(&dir, "at_macro_still_ok", ok_src);
    assert_eq!(
        errs, 0,
        "expected `@builtin.str.raw` macro to remain intact, got:\n{diags}"
    );
}

#[test]
fn bug12_async_runtime_use_effect_soundness_and_u128_match() {
    let dir = fresh_temp_dir("s0-bug12-async-use-and-u128");

    // 1. P0 soundness: `(expr).use(rt)` only handles `#AsyncRuntimeOps`; an unhandled
    //    user effect `#[secret_ask] u32` returned by `need_secret()` (directly, discarded,
    //    or via early `return` inside the thunk) MUST be rejected with E2243.
    let bad_async_use_direct = r#"
effect secret_ask() -> u32;

struct DummyRuntime {}

impl builtin.AsyncRuntime for DummyRuntime {
    fn run_async(
        *self,
        body: %c fn() -> #AsyncRuntimeOps R,
    ) -> R
    where
        R,
        c: Type.vars.Closure,
    {
        builtin.control.runtime_abort()
    }
}

fn need_secret() -> #[secret_ask] u32 {
    secret_ask()#
}

pub fn illegal_direct() -> u32 {
    var rt = DummyRuntime {};
    (need_secret()).use(rt.ref)
}
"#;
    let (errs, diags) = check_case(&dir, "async_use_bad_direct", bad_async_use_direct);
    assert!(
        errs > 0 && diags.contains("E2243") && diags.contains("secret_ask"),
        "expected E2243 unhandled effect `secret_ask` on `(need_secret()).use(rt.ref)`, got errs={errs}:\n{diags}"
    );

    let bad_async_use_discard = r#"
effect secret_ask() -> u32;

struct DummyRuntime {}

impl builtin.AsyncRuntime for DummyRuntime {
    fn run_async(
        *self,
        body: %c fn() -> #AsyncRuntimeOps R,
    ) -> R
    where
        R,
        c: Type.vars.Closure,
    {
        builtin.control.runtime_abort()
    }
}

fn need_secret() -> #[secret_ask] u32 {
    secret_ask()#
}

pub fn illegal_discard() -> u32 {
    var rt = DummyRuntime {};
    let _ = (need_secret()).use(rt.ref);
    0u32
}
"#;
    let (errs, diags) = check_case(&dir, "async_use_bad_discard", bad_async_use_discard);
    assert!(
        errs > 0 && diags.contains("E2243") && diags.contains("secret_ask"),
        "expected E2243 on discarded `(need_secret()).use(rt.ref)`, got errs={errs}:\n{diags}"
    );

    // 2. Positive control: `#AsyncRuntimeOps`-only computation and outer-handled
    //    `#[secret_ask]` computation inside `.use(rt.ref)` check cleanly.
    let ok_async_use = r#"
effect secret_ask() -> u32;

struct DummyRuntime {}

impl builtin.AsyncRuntime for DummyRuntime {
    fn run_async(
        *self,
        body: %c fn() -> #AsyncRuntimeOps R,
    ) -> R
    where
        R,
        c: Type.vars.Closure,
    {
        builtin.control.runtime_abort()
    }
}

fn need_secret() -> #[secret_ask] u32 {
    secret_ask()#
}

fn async_only() -> #AsyncRuntimeOps u32 {
    42u32
}

pub fn ok_async() -> u32 {
    var rt = DummyRuntime {};
    (async_only()).use(rt.ref)
}

pub fn ok_inner_handler() -> u32 {
    var rt = DummyRuntime {};
    (do {
        do {
            need_secret()#
        }# {
            secret_ask() => resume 42u32,
        }
    }).use(rt.ref)
}

pub fn ok_declared_outer() -> #[secret_ask] u32 {
    var rt = DummyRuntime {};
    (need_secret()).use(rt.ref)
}
"#;
    let (errs, diags) = check_case(&dir, "async_use_ok", ok_async_use);
    assert_eq!(
        errs, 0,
        "expected valid `.use(rt.ref)` with `#AsyncRuntimeOps` and outer handler to pass, got:\n{diags}"
    );

    // 3. Full 128-bit `i128` and `u128` literal + exhaustive range pattern matching
    //    (including `u128::MAX` > `i128::MAX`) at both -O0 and -O2 plus comptime.
    let int128_src = r#"
use std.prelude.*;

pure fn match_i128(x: i128) -> u32 {
    x match {
        -18446744073709551617 => 1u32,
        0 => 2u32,
        18446744073709551616 => 3u32,
        _ => 4u32,
    }
}

pure fn match_u128(x: u128) -> u32 {
    x match {
        0 => 1u32,
        18446744073709551616 => 2u32,
        340282366920938463463374607431768211455 => 3u32,
        _ => 4u32,
    }
}

pure fn match_u128_exhaustive_range(x: u128) -> u32 {
    x match {
        0..=170141183460469231731687303715884105727 => 10u32,
        170141183460469231731687303715884105728..=340282366920938463463374607431768211455 => 20u32,
    }
}

const CT_U128_MAX: u32 = 340282366920938463463374607431768211455u128 match {
    0 => 1u32,
    340282366920938463463374607431768211455 => 3u32,
    _ => 4u32,
};

pub fn main() -> i32 {
    if CT_U128_MAX != 3u32 {
        return 1;
    }
    if match_i128(-18446744073709551617i128) != 1u32
        or match_i128(0i128) != 2u32
        or match_i128(18446744073709551616i128) != 3u32
        or match_i128(5i128) != 4u32
    {
        return 2;
    }
    if match_u128(0u128) != 1u32
        or match_u128(18446744073709551616u128) != 2u32
        or match_u128(340282366920938463463374607431768211455u128) != 3u32
        or match_u128(7u128) != 4u32
    {
        return 3;
    }
    if match_u128_exhaustive_range(0u128) != 10u32
        or match_u128_exhaustive_range(170141183460469231731687303715884105727u128) != 10u32
        or match_u128_exhaustive_range(170141183460469231731687303715884105728u128) != 20u32
        or match_u128_exhaustive_range(340282366920938463463374607431768211455u128) != 20u32
    {
        return 4;
    }
    0
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "match_int128_ok", int128_src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_case(&dir, "match_int128_ok", int128_src, OptimizationLevel::O2),
        0
    );
}

#[test]
fn bug13_comptime_str_slice_cmtt_pattern_splice_and_tuple_eq() {
    let dir = TempDir::new("bug13_adv_last3");

    // 1. Comptime `str.slice` / `str.byte` optional returns on mid-char, OOB, reversed bounds,
    //    and valid UTF-8 slicing (`comptime/{111,114}`).
    let ct_str_src = r#"
use std.prelude.*;

pure comptime fn check_comptime_str_ops() -> bool {
    let s = "aé中😀";
    let r_mid: ?str = s.slice(0, 2);
    let mid_eq_null = r_mid == null;
    let bad1 = s.slice(0, 2) match { null => true, _ => false };
    let bad2 = s.slice(2, 3) match { null => true, _ => false };
    let bad3 = s.slice(7, 10) match { null => true, _ => false };
    let bad4 = s.slice(6, 3) match { null => true, _ => false };
    let bad5 = s.slice(0, 99) match { null => true, _ => false };
    let bad6 = s.split_at(2) == null;
    let bad7 = s.split_at(8) == null;
    let bad_byte = s.byte(99) == null;
    let good_byte = s.byte(0) match { b? => b == 97u8, null => false };
    let good = s.slice(1, 6) match { v? => v == "é中", null => false };
    mid_eq_null and bad1 and bad2 and bad3 and bad4 and bad5 and bad6 and bad7 and bad_byte and good_byte and good
}

const OK_CT_STR: bool = check_comptime_str_ops();

pub fn main() -> i32 {
    if OK_CT_STR { 0 } else { 1 }
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "ct_str_slice_ok", ct_str_src, OptimizationLevel::O0),
        0
    );

    // 2. CMTT pattern splice irrefutable `let`, port rename, multi-splice, and paired
    //    `let ~<pattern> = pair; ~<body>` / `~<pat> => ~<body>` (`comptime/{173,183,184}`).
    let cmtt_ok_src = r#"
use std.prelude.*;

pure comptime fn renamed_pat() -> < u32 -| out: u32 > {
    '[out = inner]<inner>
}

pub fn main() -> i32 {
    const pair_pat: < Tuple<u32, u32> -| left: u32, right: u32 > = '<(left, right)>;
    const pair_body: < left: u32, right: u32 |- u32 > = '(left * 10u32 + right);
    const guard_pat: < u32 -| n: u32 > = '<n if n >= 20u32 and n < 100u32>;
    const guard_body: < n: u32 |- u32 > = '(n + 1u32);

    const p = renamed_pat();
    let ~<p> = 42u32;
    if out != 42u32 {
        return 1;
    }
    let ~[out = captured]<p> = 43u32;
    if captured != 43u32 {
        return 2;
    }

    let ~[left = a1, right = b1]<pair_pat> = (3u32, 4u32);
    let ~[left = a2, right = b2]<pair_pat> = (5u32, 6u32);
    if a1 + b1 + a2 + b2 != 18u32 {
        return 3;
    }

    let pair: Tuple<u32, u32> = (7u32, 8u32);
    let ~<pair_pat> = pair;
    let via_let = ~<pair_body>;
    if via_let != 78u32 {
        return 4;
    }

    let via_match = (9u32, 1u32) match {
        ~<pair_pat> => ~<pair_body>,
    };
    if via_match != 91u32 {
        return 5;
    }

    let guarded_hit = 41u32 match {
        ~<guard_pat> => ~<guard_body>,
        _ => 0u32,
    };
    let guarded_miss = 12u32 match {
        ~<guard_pat> => ~<guard_body>,
        _ => 0u32,
    };
    if guarded_hit != 42u32 or guarded_miss != 0u32 {
        return 6;
    }
    0
}
"#;
    assert_eq!(
        build_and_run_case(
            &dir,
            "cmtt_pat_splice_ok",
            cmtt_ok_src,
            OptimizationLevel::O0
        ),
        0
    );

    // Negative control: refutable spliced CMTT pattern in `let` MUST still fail with E2301.
    let cmtt_refutable_src = r#"
pub fn bad(x: ?u32) -> u32 {
    const refutable_pat: < ?u32 -| v: u32 > = '<v?>;
    let ~[v = out]<refutable_pat> = x;
    out
}
"#;
    let (errs, diags) = check_case(&dir, "cmtt_pat_splice_refutable_bad", cmtt_refutable_src);
    assert!(
        errs > 0 && diags.contains("E2301"),
        "expected E2301 for refutable spliced pattern in `let`, got errs={errs}:\n{diags}"
    );

    // 3. Generic arbitrary-arity `impl Eq for Tuple<.Es = Es>` including `?Tuple<u32, ?Idx32>`
    //    with `OptionCase`, 1-tuple, 3-tuple, and empty `Tuple<>` (`backend/073`).
    let tuple_eq_ok_src = r#"
use std.prelude.*;

newtype Idx32 = u32;
derive Clone, Copy, Eq for Idx32;

unsafe impl builtin.OptionCase for Idx32 {
    unsafe fn option_case_null() -> Idx32 {
        0xFFFF_FFFFu32.as(Idx32)
    }
    pure fn option_case_is_some(*self) -> bool {
        self.*.as(u32) != 0xFFFF_FFFFu32
    }
}

pub fn main() -> i32 {
    let u1: Tuple<> = ();
    let u2: Tuple<> = ();
    if not (u1 == u2) {
        return 1;
    }

    let t1: Tuple<u32> = (7u32,);
    let t2: Tuple<u32> = (7u32,);
    let t3: Tuple<u32> = (8u32,);
    if not (t1 == t2) or (t1 == t3) {
        return 2;
    }

    let i0: Idx32 = 0u32.as(Idx32);
    if not (i0 == i0) {
        return 21;
    }
    let p0: ?Idx32 = 0u32.as(Idx32);
    let pn: ?Idx32 = null;
    if not (p0 == p0) {
        return 22;
    }
    if not (p0 != pn) {
        return 23;
    }
    if not (pn == pn) {
        return 24;
    }
    let pair1: Tuple<u32, ?Idx32> = (5u32, 0u32.as(Idx32));
    let pair2: Tuple<u32, ?Idx32> = (5u32, null);
    if not (pair1 == pair1) {
        return 25;
    }
    if not (pair1 != pair2) {
        return 26;
    }

    let ot1: ?Tuple<u32, ?Idx32> = (5u32, 0u32.as(Idx32));
    let ot2: ?Tuple<u32, ?Idx32> = (5u32, null);
    let otn: ?Tuple<u32, ?Idx32> = null;
    if not (ot1 != ot2) {
        return 31;
    }
    if not (ot1 != otn) {
        return 32;
    }
    if not (ot1 == ot1) {
        return 33;
    }
    if not (otn == otn) {
        return 34;
    }

    let tr1: Tuple<u32, bool, i64> = (1u32, true, -9i64);
    let tr2: Tuple<u32, bool, i64> = (1u32, true, -9i64);
    let tr3: Tuple<u32, bool, i64> = (1u32, false, -9i64);
    if not (tr1 == tr2) or not (tr1 != tr3) {
        return 4;
    }
    0
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "tuple_eq_ok", tuple_eq_ok_src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_case(&dir, "tuple_eq_ok", tuple_eq_ok_src, OptimizationLevel::O2),
        0
    );

    // Negative control: `Tuple<u32, NoEq>` MUST NOT satisfy `Eq` (`E2269`).
    let tuple_eq_bad_src = r#"
struct NoEq {
    x: u32,
}

pub fn bad(a: ?Tuple<u32, NoEq>, b: ?Tuple<u32, NoEq>) -> bool {
    a == b
}
"#;
    let (errs, diags) = check_case(&dir, "tuple_eq_non_eq_bad", tuple_eq_bad_src);
    assert!(
        errs > 0 && diags.contains("E2269"),
        "expected E2269 for `?Tuple<u32, NoEq> == ?Tuple<u32, NoEq>`, got errs={errs}:\n{diags}"
    );
}

#[test]
fn bug14_temp_drop_match_variadic_quote_hygiene_and_direct_effect_lifo() {
    let dir = TempDir::new("bug14_adv_final3");

    // 1. Non-moving `Copy`/literal pattern match on temporary custom-`Drop` struct
    //    must pass and drop the temporary AFTER the selected match arm (`resources/014`,
    //    `docs/resource-management/temporaries.md:112-120`).
    let temp_drop_ok_src = r#"
use std.prelude.*;

struct T {
    id: u64,
    log: *u64,
}

impl Drop for T {
    fn drop(*self) {
        self.log.*.* = self.log.*.* * 10u64 + self.id.*;
    }
}

fn make(id: u64, log: *u64) -> T { T { id: id, log: log } }
fn mark(log: *u64, n: u64) { log.* = log.* * 10u64 + n; }

pub fn main() -> i32 {
    var log: u64 = 0u64;
    do {
        make(1u64, log.ref) match {
            { id: 1u64 } => mark(log.ref, 5u64),
            _ => (),
        }
        mark(log.ref, 6u64);
    }
    if log == 516u64 { 0 } else { 1 }
}
"#;
    assert_eq!(
        build_and_run_case(
            &dir,
            "temp_drop_match_ok",
            temp_drop_ok_src,
            OptimizationLevel::O0
        ),
        0
    );

    // Negative control: moving a non-Copy field out of a temporary custom-`Drop` struct
    // MUST still be rejected with `E7408`.
    let temp_drop_bad_src = r#"
struct Inner { x: u64 }
impl Drop for Inner { fn drop(*self) {} }
struct Outer { id: u64, inner: Inner }
impl Drop for Outer { fn drop(*self) {} }

fn make_outer() -> Outer { Outer { id: 1u64, inner: Inner { x: 2u64 } } }

pub fn bad() -> u64 {
    make_outer() match {
        { inner: moved } => moved.x,
    }
}
"#;
    let (errs, diags) = check_case(&dir, "temp_drop_match_move_bad", temp_drop_bad_src);
    assert!(
        errs > 0 && diags.contains("E7408"),
        "expected E7408 when moving non-Copy field out of temporary custom-Drop struct, got errs={errs}:\n{diags}"
    );

    // 2. Variadic collector with callee `quote fba: lift *FixedBufferAllocator` called with
    //    `var fba = ...; take_items<.fba = fba.ref>(...)` must NOT capture caller's mutable
    //    `var fba`, must drop evaluated affine elements on OOM without running callee (`backend/055`).
    let variadic_quote_ok_src = r#"
use std.prelude.*;
use std.mem.{AllocErr, FixedBufferAllocator, Layout, RawBlock};

static var TV_DROPS: u64 = 0u64;
static var CALLEE_RUNS: u32 = 0u32;

struct DropElem {
    id: u64,
}

impl Drop for DropElem {
    fn drop(*self) {
        unsafe {
            TV_DROPS = TV_DROPS * 100u64 + self.id.*;
        }
    }
}

fn take_items(...items: Vec<DropElem, .A = FixedBufferAllocator, .allocator = fba>) -> u32
where
    quote fba: lift *FixedBufferAllocator,
{
    unsafe { CALLEE_RUNS += 1u32; }
    items.len().as(u32)
}

fn take_default_items(
    ...items: Vec<DropElem, .A = A, .allocator = allocator>,
) -> usize
where
    .A: Type = std.mem.DefaultAllocator,
    requires A :- std.mem.Allocator,
    quote .allocator: lift *A = std.mem.DefaultAllocator.default,
{
    items.len()
}

fn call_default_from_custom_quote() -> usize
where
    quote allocator: lift *FixedBufferAllocator,
{
    take_default_items(DropElem { id: 31u64 }, DropElem { id: 32u64 })! {
        AllocErr.OutOfMemory => 999usize,
        AllocErr.InvalidLayout => 998usize,
    }
}

pub fn main() -> i32 {
    unsafe {
        TV_DROPS = 0u64;
        CALLEE_RUNS = 0u32;
    }
    var tiny_buf: Array<u8, 8> = [0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8];
    let layout = Layout.new(8u64, 8u64) match { l? => l, null => return 10 };
    var fba = unsafe {
        FixedBufferAllocator.from_raw_block(RawBlock.from_raw_parts(builtin.mem.ptr_addr(tiny_buf.ref), layout))
    };
    let r = take_items<.fba = fba.ref>(
        DropElem { id: 11u64 },
        DropElem { id: 12u64 },
        DropElem { id: 13u64 },
    )! {
        AllocErr.OutOfMemory => 100u32,
        AllocErr.InvalidLayout => 101u32,
    };
    let runs = unsafe { CALLEE_RUNS };
    let drops = unsafe { TV_DROPS };
    if r != 100u32 { return 1; }
    if runs != 0u32 { return 2; }
    if drops != 111312u64 { return 3; }

    -- Positional quote clause argument must also remap to caller's fba2.ref.
    unsafe {
        TV_DROPS = 0u64;
        CALLEE_RUNS = 0u32;
    }
    var tiny_buf2: Array<u8, 8> = [0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8];
    var fba2 = unsafe {
        FixedBufferAllocator.from_raw_block(RawBlock.from_raw_parts(builtin.mem.ptr_addr(tiny_buf2.ref), layout))
    };
    let r2 = take_items<fba2.ref>(
        DropElem { id: 21u64 },
        DropElem { id: 22u64 },
        DropElem { id: 23u64 },
    )! {
        AllocErr.OutOfMemory => 100u32,
        AllocErr.InvalidLayout => 101u32,
    };
    if r2 != 100u32 { return 4; }
    if unsafe { CALLEE_RUNS } != 0u32 { return 5; }
    if unsafe { TV_DROPS } != 212322u64 { return 6; }

    -- Omitted callee quote default must use DefaultAllocator.default, never capturing caller's
    -- same-named quote .allocator bound to an 8-byte FixedBufferAllocator.
    let n = call_default_from_custom_quote<.allocator = fba2.ref>();
    if n != 2usize { return 7; }
    0
}
"#;
    assert_eq!(
        build_and_run_case(
            &dir,
            "variadic_quote_hygiene_ok",
            variadic_quote_ok_src,
            OptimizationLevel::O0
        ),
        0
    );

    // 3. Direct effect handler non-local `return error ...` must unwind inner effectful
    //    frame (`g_in = 3`) BEFORE outer scopes (`g_out2 = 2`, `g_out1 = 1`) -> `30201` (`resources/148`).
    let direct_effect_lifo_src = r#"
use std.prelude.*;

static var EFF_DROPS: u32 = 0u32;

struct ScopeGuard {
    id: u32,
}

impl Drop for ScopeGuard {
    fn drop(*self) {
        unsafe {
            EFF_DROPS = EFF_DROPS * 100u32 + self.id.*;
        }
    }
}

enum AbortErr {
    Halted(u32),
}

effect check_step(step: u32) -> u32;

fn inner_work() -> #[check_step] u32 {
    let g_in = ScopeGuard { id: 3u32 };
    let a = check_step(1u32)#;
    let b = check_step(2u32)#;
    a + b
}

fn outer_run() -> !AbortErr u32 {
    let g_out1 = ScopeGuard { id: 1u32 };
    let res = do {
        let g_out2 = ScopeGuard { id: 2u32 };
        inner_work()# {
            check_step(s) => {
                if s == 2u32 {
                    return error AbortErr.Halted(99u32);
                }
                s * 10u32
            },
        }
    };
    res
}

struct GuardPair {
    a: ScopeGuard,
    b: ScopeGuard,
}

fn outer_partial_run() -> !AbortErr u32 {
    let g_out1 = ScopeGuard { id: 1u32 };
    let p = GuardPair {
        a: ScopeGuard { id: 4u32 },
        b: ScopeGuard { id: 2u32 },
    };
    do {
        let _moved_a = p.a;
    };
    inner_work()# {
        check_step(s) => {
            if s == 2u32 {
                return error AbortErr.Halted(77u32);
            }
            s * 10u32
        },
    }
}

pub fn main() -> i32 {
    unsafe { EFF_DROPS = 0u32; }
    let code = outer_run() match {
        v! => v,
        error .Halted(c) => c,
    };
    let drops = unsafe { EFF_DROPS };
    if code != 99u32 { return 1; }
    if drops != 30201u32 { return 2; }

    -- Outer partially-moved local (DropCallPtr(p.b)) alongside whole-local g_out1 must
    -- also defer to caller cleanly: exact-once and strict LIFO (4 -> 3 -> 2 -> 1).
    unsafe { EFF_DROPS = 0u32; }
    let code2 = outer_partial_run() match {
        v! => v,
        error .Halted(c) => c,
    };
    let drops2 = unsafe { EFF_DROPS };
    if code2 != 77u32 { return 3; }
    if drops2 != 4030201u32 { return 4; }
    0
}
"#;
    assert_eq!(
        build_and_run_case(
            &dir,
            "direct_effect_return_lifo_ok",
            direct_effect_lifo_src,
            OptimizationLevel::O0,
        ),
        0
    );
    assert_eq!(
        build_and_run_case(
            &dir,
            "direct_effect_return_lifo_ok",
            direct_effect_lifo_src,
            OptimizationLevel::O2,
        ),
        0
    );
}

#[test]
fn stage0_match_arm_entry_and_early_return_drop_codegen_soundness() {
    let dir = fresh_temp_dir("s0-match-early-return-drops");
    let src = r#"
use std.prelude.*;

static var DROP_COUNT: u32 = 0u32;
static var DROP_SUM: u64 = 0u64;

enum TestErr {
    Boom,
}

-- > 32 bytes so x86_64 SysV ABI uses sret for both `Payload` and `?Payload`.
struct Payload {
    tag: u64,
    extra_a: u64,
    extra_b: u64,
    items: Vec<u64>,
}

impl Drop for Payload {
    fn drop(*self) {
        unsafe {
            DROP_COUNT += 1u32;
            DROP_SUM += self.tag.*;
        }
    }
}

enum Holder {
    empty,
    owned(Payload),
    pair(Payload, Payload),
}

fn make_payload(tag: u64, v0: u64, v1: u64) -> Payload {
    var items = Vec<u64>.new();
    items.push(v0);
    items.push(v1);
    Payload {
        tag,
        extra_a: tag + 10u64,
        extra_b: tag + 20u64,
        items,
    }
}

fn may_fail(should_fail: bool) -> !TestErr u64 {
    if should_fail {
        return error TestErr.Boom;
    }
    7u64
}

fn touch_call(x: u64) -> u64 {
    x + 1u64
}

-- Case 1 (exact #1318 shape): `if shape is fields? do { may_fail()!; ... }` after a prior
-- call that marks `shape` as `live_across_unwind`. Must drop `fields` ONCE and NEVER double-free
-- `shape` on `!` error exit or normal exit.
fn case1_if_is_opt_error_prop(present: bool, fail_inside: bool) -> !TestErr u64 {
    let shape: ?Payload = if present {
        make_payload(11u64, 100u64, 200u64)
    } else {
        null
    };
    let _ = touch_call(1u64);
    if shape is fields? do {
        let a = may_fail(false)!;
        let _ = a;
        let b = may_fail(fail_inside)!;
        return fields.tag + fields.items.len().as(u64) + b;
    }
    0u64
}

-- Case 2a: by-value enum `match` on a local with `Drop` payload + early `return`, `!`, `break`,
-- and non-consuming `_ => ...` arm.
fn case2_enum_match_early_exits(mode: u32) -> !TestErr u64 {
    var h = Holder.owned(make_payload(23u64, 1u64, 2u64));
    let _ = touch_call(2u64);
    if mode == 0u32 {
        -- Early `!` inside consuming arm.
        h match {
            .owned(p) => {
                let v = may_fail(true)!;
                return p.tag + v;
            },
            _ => return 0u64,
        }
    }
    if mode == 1u32 {
        -- Direct `arm.body == return ...` (same expr_id ordering!).
        h match {
            .owned(p) => return p.tag + p.items.len().as(u64),
            _ => return 0u64,
        }
    }
    if mode == 2u32 {
        -- `break` out of loop from inside consuming arm.
        var acc = 0u64;
        for _ in 0u32..1u32 {
            let h2 = Holder.owned(make_payload(29u64, 3u64, 4u64));
            let _ = touch_call(3u64);
            h2 match {
                .owned(p) => {
                    acc = p.tag + p.items.len().as(u64);
                    break;
                },
                _ => {},
            }
        }
        return acc;
    }
    -- mode == 3: non-consuming `_ => ...` arm keeps `h` live and drops it ONCE at scope exit.
    h match {
        .empty => return 999u64,
        _ => return 42u64,
    }
}

-- Case 2b: function parameter scrutinee (tests param `init_expr = None`) AND pattern-bound
-- `Drop` local conditionally moved inside match arm (tests arm-entry `SetDropFlag`).
fn consume_payload(p: Payload) -> u64 {
    p.tag + p.items.len().as(u64)
}

fn case2b_param_and_arm_bound_cond_move(h: Holder, take_payload: bool) -> u64 {
    let _ = touch_call(4u64);
    h match {
        .owned(p) => {
            var out = 0u64;
            if take_payload {
                out = consume_payload(p);
            } else {
                out = p.tag;
            }
            out
        },
        _ => 0u64,
    }
}

-- Case 3: early `return local_drop_struct;` implicitly wrapped into `?Payload` and `!TestErr ?Payload`
-- (sret-sized Drop struct with prior unwinding call). Must NOT drop `local_drop_struct` before
-- returning it!
fn case3a_early_return_opt(early: bool) -> ?Payload {
    var local_drop = make_payload(37u64, 55u64, 66u64);
    let _ = touch_call(5u64);
    if early {
        return local_drop;
    }
    null
}

fn case3b_early_return_err_opt(early: bool, fail_first: bool) -> !TestErr ?Payload {
    var local_drop = make_payload(41u64, 77u64, 88u64);
    let _ = may_fail(fail_first)!;
    if early {
        return local_drop;
    }
    null
}

-- Case 4: moving a `Drop` payload OUT of a `match` and returning it (so `Payload` is not dropped
-- locally in the callee, PLUS sibling `_` wildcard `Payload` that MUST be dropped once!).
fn case4_move_out_and_drop_sibling(h: Holder) -> ?Payload {
    let _ = touch_call(6u64);
    h match {
        .pair(keep, _) => return keep,
        _ => return null,
    }
}

fn reset_counters() {
    unsafe {
        DROP_COUNT = 0u32;
        DROP_SUM = 0u64;
    }
}

pub fn main() -> i32 {
    -- 1a: `if shape is fields? do { may_fail(true)! }` -> 1 drop (11), error Boom.
    reset_counters();
    let r1a = case1_if_is_opt_error_prop(true, true) match {
        v! => v,
        error .Boom => 900u64,
    };
    if r1a != 900u64 { return 1; }
    if unsafe { DROP_COUNT } != 1u32 or unsafe { DROP_SUM } != 11u64 { return 2; }

    -- 1b: `if shape is fields? do` normal return -> 1 drop (11).
    reset_counters();
    let r1b = case1_if_is_opt_error_prop(true, false) match {
        v! => v,
        error .Boom => 0u64,
    };
    if r1b != 20u64 { return 3; }
    if unsafe { DROP_COUNT } != 1u32 or unsafe { DROP_SUM } != 11u64 { return 4; }

    -- 1c: `shape == null` -> 0 drops.
    reset_counters();
    let r1c = case1_if_is_opt_error_prop(false, true) match {
        v! => v,
        error .Boom => 99u64,
    };
    if r1c != 0u64 { return 5; }
    if unsafe { DROP_COUNT } != 0u32 { return 6; }

    -- 2a mode 0: enum match consuming arm + `!` -> 1 drop (23).
    reset_counters();
    let r20 = case2_enum_match_early_exits(0u32) match {
        v! => v,
        error .Boom => 800u64,
    };
    if r20 != 800u64 { return 7; }
    if unsafe { DROP_COUNT } != 1u32 or unsafe { DROP_SUM } != 23u64 { return 8; }

    -- 2a mode 1: enum match direct `arm.body == return ...` -> 1 drop (23).
    reset_counters();
    let r21 = case2_enum_match_early_exits(1u32) match {
        v! => v,
        error .Boom => 0u64,
    };
    if r21 != 25u64 { return 9; }
    if unsafe { DROP_COUNT } != 1u32 or unsafe { DROP_SUM } != 23u64 { return 10; }

    -- 2a mode 2: enum match consuming arm + `break` -> 2 drops (outer 23 + inner 29).
    reset_counters();
    let r22 = case2_enum_match_early_exits(2u32) match {
        v! => v,
        error .Boom => 0u64,
    };
    if r22 != 31u64 { return 11; }
    if unsafe { DROP_COUNT } != 2u32 or unsafe { DROP_SUM } != 52u64 { return 12; }

    -- 2a mode 3: non-consuming `_ => return 42` -> 1 drop (23).
    reset_counters();
    let r23 = case2_enum_match_early_exits(3u32) match {
        v! => v,
        error .Boom => 0u64,
    };
    if r23 != 42u64 { return 13; }
    if unsafe { DROP_COUNT } != 1u32 or unsafe { DROP_SUM } != 23u64 { return 14; }

    -- 2b: param scrutinee + arm-bound conditional move (both true and false branches -> 1 drop).
    reset_counters();
    let r2b_t = case2b_param_and_arm_bound_cond_move(Holder.owned(make_payload(31u64, 5u64, 6u64)), true);
    if r2b_t != 33u64 { return 15; }
    if unsafe { DROP_COUNT } != 1u32 or unsafe { DROP_SUM } != 31u64 { return 16; }

    reset_counters();
    let r2b_f = case2b_param_and_arm_bound_cond_move(Holder.owned(make_payload(32u64, 5u64, 6u64)), false);
    if r2b_f != 32u64 { return 17; }
    if unsafe { DROP_COUNT } != 1u32 or unsafe { DROP_SUM } != 32u64 { return 18; }

    -- 3a: early `return local_drop;` -> `?Payload` (0 drops before caller drops; payload intact!).
    reset_counters();
    do {
        let got = case3a_early_return_opt(true);
        if unsafe { DROP_COUNT } != 0u32 { return 19; }
        let p? = got else { return 20; }
        if p.tag != 37u64 or p.items.len() != 2usize or p.items.get(0usize).unwrap() != 55u64 or p.items.get(1usize).unwrap() != 66u64 {
            return 21;
        }
    };
    if unsafe { DROP_COUNT } != 1u32 or unsafe { DROP_SUM } != 37u64 { return 22; }

    -- 3b: early `return local_drop;` -> `!TestErr ?Payload`.
    reset_counters();
    do {
        let got = case3b_early_return_err_opt(true, false) match {
            v! => v,
            error .Boom => return 23,
        };
        if unsafe { DROP_COUNT } != 0u32 { return 24; }
        let p? = got else { return 25; }
        if p.tag != 41u64 or p.items.len() != 2usize or p.items.get(0usize).unwrap() != 77u64 or p.items.get(1usize).unwrap() != 88u64 {
            return 26;
        }
    };
    if unsafe { DROP_COUNT } != 1u32 or unsafe { DROP_SUM } != 41u64 { return 27; }

    -- 3b error path: `may_fail(true)!` drops `local_drop` ONCE.
    reset_counters();
    let r3b_err = case3b_early_return_err_opt(true, true) match {
        _! => 0u64,
        error .Boom => 1u64,
    };
    if r3b_err != 1u64 { return 28; }
    if unsafe { DROP_COUNT } != 1u32 or unsafe { DROP_SUM } != 41u64 { return 29; }

    -- 4: move `keep` out of `.pair(keep, _)` and return it; sibling `_` (52) dropped inside callee,
    --    `keep` (51) stays live until caller drops it!
    reset_counters();
    do {
        let got = case4_move_out_and_drop_sibling(
            Holder.pair(make_payload(51u64, 9u64, 10u64), make_payload(52u64, 11u64, 12u64)),
        );
        if unsafe { DROP_COUNT } != 1u32 or unsafe { DROP_SUM } != 52u64 { return 30; }
        let p? = got else { return 31; }
        if p.tag != 51u64 or p.items.len() != 2usize or p.items.get(0usize).unwrap() != 9u64 or p.items.get(1usize).unwrap() != 10u64 {
            return 32;
        }
    };
    if unsafe { DROP_COUNT } != 2u32 or unsafe { DROP_SUM } != 103u64 { return 33; }

    0
}
"#;
    assert_eq!(
        build_and_run_case(
            &dir,
            "match_early_return_drops_ok",
            src,
            OptimizationLevel::O0
        ),
        0
    );
    assert_eq!(
        build_and_run_case(
            &dir,
            "match_early_return_drops_ok",
            src,
            OptimizationLevel::O2
        ),
        0
    );
}

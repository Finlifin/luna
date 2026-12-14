//! End-to-end tests for Wave 2A (`w2-despec-ptc`):
//! - `CMP-02-02`: Wiring remaining `fcu_ptc` atoms (`IntCmp`, `IntCongruent`, `HasKind`,
//!   `HasField`, `NotSized`, `Subtype`, `BitVecWidthEq`, `ErrorRow*`) from `fcu_elab`.
//! - `GAP-02-08` / `GAP-03-13` (`DIV-02-01`, `DIV-03-01`): Eliminating `NormalFormRole::{Tuple,List}`
//!   and variadic `Tuple` special-casing so user-defined `Tuple`/`List` never receive special routing.
//! - Closure `Send`/`Sync` structural marker-trait propagation (unblocking Wave 1A `SND-09-02`).
//! - `GAP-04-43` (`DIV-04-03`): Eliminating raw source substring attribute matching
//!   (`attrs.layout.align`, field-level `^attrs.mem.volatile` precision, `__flurry_export`,
//!   metadata hygiene).
//! - Wave 1 `fcu_elab` follow-ups: per-field/per-variant span registration, `StaticData.is_mut`,
//!   `impl use` module re-homing, and cross-module struct `private` field visibility checks.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn sysroot_dir() -> PathBuf {
    repo_root().join("library")
}

struct TempCaseDir {
    path: PathBuf,
    cache: PathBuf,
}

impl TempCaseDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!(
            "luna-fcu-gap-w2-despec-ptc-{label}-{}-{id}",
            std::process::id(),
        ));
        let path = base.join("src");
        let cache = base.join("cache");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&path).unwrap();
        fs::create_dir_all(&cache).unwrap();
        Self { path, cache }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn cache(&self) -> &Path {
        &self.cache
    }
}

impl Drop for TempCaseDir {
    fn drop(&mut self) {
        if let Some(base) = self.path.parent() {
            let _ = fs::remove_dir_all(base);
        }
    }
}

fn check_case(dir: &TempCaseDir, name: &str, src: &str) -> (usize, String) {
    let path = dir.path().join(format!("{name}.fl"));
    fs::write(&path, src).unwrap();
    match check_path_fcu(&path, &sysroot_dir(), dir.cache(), 2) {
        Ok(rep) => (rep.error_count, rep.diagnostics.join("\n")),
        Err(err) => (1, err),
    }
}

fn build_and_run_output(
    dir: &TempCaseDir,
    name: &str,
    src: &str,
    opt_level: OptimizationLevel,
) -> Output {
    let path = dir.path().join(format!("{name}.fl"));
    let bin = dir.path().join(format!("{name}_bin"));
    fs::write(&path, src).unwrap();
    build_path_fcu(
        &path,
        &sysroot_dir(),
        dir.cache(),
        &bin,
        FcuBuildOptions {
            opt_level,
            lto_mode: LtoMode::None,
            jobs: 2,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("expected `{name}` to build cleanly, got:\n{e}"));
    Command::new(&bin)
        .current_dir(dir.path())
        .output()
        .unwrap_or_else(|e| panic!("failed to run `{name}`: {e}"))
}

fn assert_exit_zero(out: &Output, ctx: &str) {
    assert_eq!(
        out.status.code(),
        Some(0),
        "{ctx}: expected exit code 0, got {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

#[test]
fn cmp_02_02_ptc_atoms_wired_through_fcu_elab() {
    let dir = TempCaseDir::new("ptc_atoms");
    let src = r#"
struct Point {
    x: i32,
    y: i32,
}

newtype Meters = u32;

enum FooErr {
    Boom,
}

enum BarErr {
    Zap,
}

-- `IntCmp`: `requires N > 4` entails `N > 0` and refutes `N == 0` via `fcu_ptc`!
fn check_int_cmp() -> i32
where
    .N: usize = 8usize,
    requires N > 4usize,
{
    inline if N > 0usize {
        inline if N == 0usize {
            99i32
        } else {
            10i32
        }
    } else {
        88i32
    }
}

-- `IntCongruent`: `requires (N % 4) == 0` entails `(N % 2) == 0` via `fcu_ptc` CRT!
fn check_int_congruent() -> i32
where
    .N: usize = 12usize,
    requires (N % 4usize) == 0usize,
{
    inline if (N % 2usize) == 0usize {
        20i32
    } else {
        77i32
    }
}

-- `HasKind` + `HasField` + `NotSized` + `Subtype` + `BitVecWidthEq` + `ErrorRow*`
fn check_predicates() -> i32 {
    var acc: i32 = 0i32;

    inline if Type.predicates.is_bool(bool) { acc += 1i32; }
    inline if Type.predicates.is_char(char) { acc += 1i32; }
    inline if Type.predicates.is_signed_integer(i32) { acc += 1i32; }
    inline if Type.predicates.is_unsigned_integer(u64) { acc += 1i32; }
    inline if Type.predicates.is_float(f64) { acc += 1i32; }
    inline if Type.predicates.is_newtype(Meters) { acc += 1i32; }
    inline if Type.predicates.is_function(fn(i32) -> i32) { acc += 1i32; }
    inline if not Type.predicates.is_not_sized(Point) { acc += 1i32; }
    inline if Type.predicates.has_field(Point, .x) { acc += 1i32; }
    inline if not Type.predicates.has_field(Point, .missing) { acc += 1i32; }
    inline if Type.predicates.is_subtype(i32, ?i32) { acc += 1i32; }
    inline if not Type.predicates.is_subtype(u8, u32) { acc += 1i32; }
    inline if Type.predicates.bitvec_width_eq(BitVec<8>, BitVec<8>) { acc += 1i32; }
    inline if not Type.predicates.bitvec_width_eq(BitVec<8>, BitVec<16>) { acc += 1i32; }
    inline if Type.predicates.error_row_contains(!FooErr i32, FooErr) { acc += 1i32; }
    inline if Type.predicates.error_row_disjoint(!FooErr i32, !BarErr i32) { acc += 1i32; }

    acc
}

-- `HasKind` lattice refinement: `requires Type.predicates.is_signed_integer(T)` entails
-- `Type.predicates.is_integer(T)` and refutes `Type.predicates.is_unsigned_integer(T)`.
fn check_kind_lattice() -> i32
where
    .T: Type = i32,
    requires Type.predicates.is_signed_integer(T),
{
    inline if Type.predicates.is_integer(T) and not Type.predicates.is_unsigned_integer(T) {
        30i32
    } else {
        0i32
    }
}

pub fn main() -> i32 {
    let a = check_int_cmp(.N = 8usize);
    let b = check_int_congruent(.N = 12usize);
    let c = check_predicates();
    let d = check_kind_lattice(.T = i32);
    if a == 10i32 and b == 20i32 and c == 16i32 and d == 30i32 {
        0i32
    } else {
        1i32
    }
}
"#;
    let out = build_and_run_output(&dir, "ptc_atoms", src, OptimizationLevel::O0);
    assert_exit_zero(&out, "CMP-02-02 PTC atoms E2E");
}

#[test]
fn gap_02_08_and_03_13_user_tuple_and_list_never_get_special_routing() {
    let dir = TempCaseDir::new("user_tuple_list");
    let src = r#"
-- User-defined `struct Tuple` and `struct List` MUST NOT be hijacked by builtin
-- `NormalFormRole::{Tuple, List}` or variadic `Tuple` bypasses (`AGENTS.md` §5)!
struct Tuple {
    sum: i32,
}

impl VariadicCollector for Tuple {
    assoc Tmp: for<S: Type> Type = |_s: Type| -> Type { i32 };

    fn variadic_init() -> Tmp<S> where S {
        0i32
    }

    fn variadic_collect(tmp: *Tmp<S>, args: S) -> Self where S {
        var acc: i32 = tmp.*;
        inline if Type.predicates.is_tuple(S) {
            inline for (_, elem) in args'tuple_indexed {
                inline if elem'type == i32 {
                    acc = acc + elem;
                } else {
                    assumes false;
                }
            }
        }
        Tuple { sum: acc }
    }
}

struct List {
    count: usize,
}

fn sum_into_user_tuple(...items: Tuple) -> i32 {
    items.sum
}

pub fn main() -> i32 {
    -- 1. User `Tuple` must route through `VariadicCollector` (not raw builtin tuple bypass).
    let total = sum_into_user_tuple(10i32, 20i32, 12i32);
    if total != 42i32 {
        return 1i32;
    }

    -- 2. User `Tuple` is a `struct`, NOT `TypeKind::Tuple`!
    inline if Type.predicates.is_tuple(Tuple) {
        return 2i32;
    }
    inline if not Type.predicates.is_struct(Tuple) {
        return 3i32;
    }

    -- 3. User `List` is a normal runtime struct (NOT comptime-only `meta.List`)!
    let l = List { count: 7usize }
    if Type.size_of(List) != Type.size_of(usize) or l.count != 7usize {
        return 4i32;
    }

    0i32
}
"#;
    let out = build_and_run_output(&dir, "user_tuple_list", src, OptimizationLevel::O0);
    assert_exit_zero(&out, "GAP-02-08 / GAP-03-13 user Tuple & List");
}

#[test]
fn closure_send_sync_structural_propagation_unblocks_snd_09_02() {
    let dir = TempCaseDir::new("closure_send_sync");

    // Positive: capturing owned `Send` state (`i32` + `Arc<AtomicUsize>`) works safely in `thread.spawn`!
    let pos_spawn = r#"
use std.mem.Arc;
use std.sync.atomics.{AtomicOrdering, AtomicUsize};
use std.sync.thread;

fn abort() -> NoReturn {
    builtin.control.runtime_abort()
}

fn require_send(f: F) -> i32
where
    F: Type,
    requires F :- std.sync.Send,
{
    let _ = f;
    1i32
}

fn require_sync(f: F) -> i32
where
    F: Type,
    requires F :- std.sync.Sync,
{
    let _ = f;
    1i32
}

pub fn main() -> i32 {
    let offset: i32 = 17i32;
    let shared = Arc<AtomicUsize>.new(AtomicUsize.new(25usize));
    let shared_worker = shared.clone();

    -- Capturing closure (`i32` + `Arc<AtomicUsize>`) satisfies `(%c fn() -> i32) :- Send`!
    let handle = thread.spawn(|| -> i32 {
        let base = unsafe { shared_worker.as_ptr() }.load(AtomicOrdering.acquire);
        offset + base.as(i32)
    })! {
        _ => abort(),
    };
    let res = handle.join()! { _ => abort() };
    if res != 42i32 {
        return 1i32;
    }

    -- Capturing `i32` satisfies both `Send` and `Sync`.
    let k: i32 = 5i32;
    let _ = require_send(|| -> i32 { k });
    let _ = require_sync(|| -> i32 { k });
    0i32
}
"#;
    let out = build_and_run_output(&dir, "pos_closure_spawn", pos_spawn, OptimizationLevel::O0);
    assert_exit_zero(&out, "positive capturing Send closure thread.spawn");

    // Negative 1: capturing raw pointer `*i32` MUST be rejected for `Send`.
    let neg_ptr = r#"
use std.sync.thread;

pub fn main() -> i32 {
    var x: i32 = 10i32;
    let p: *i32 = x.ref;
    let h = thread.spawn(|| -> i32 { p.* })! {
        _ => return 1i32,
    };
    let _ = h.join();
    0i32
}
"#;
    let (errs, diag) = check_case(&dir, "neg_closure_ptr", neg_ptr);
    assert!(
        errs > 0,
        "capturing raw `*i32` in thread.spawn must be rejected; diag={diag}"
    );

    // Negative 2: capturing non-`Sync` allocator container (`Vec<i32, FixedBufferAllocator>`) MUST be rejected!
    let neg_non_sync_alloc = r#"
use std.collections.Vec;
use std.mem.FixedBufferAllocator;
use std.sync.thread;

pub fn main() -> i32 {
    var buf = Array<u8, 128usize>.from_repeat(0u8);
    var alloc = FixedBufferAllocator.new(buf.as_slice());
    let v = Vec<i32, .A = FixedBufferAllocator, .allocator = alloc.ref>.new();
    let h = thread.spawn(|| -> usize { v.len() })! {
        _ => return 1i32,
    };
    let _ = h.join();
    0i32
}
"#;
    let (errs, diag) = check_case(&dir, "neg_closure_non_sync_alloc", neg_non_sync_alloc);
    assert!(
        errs > 0,
        "capturing non-Sync FixedBufferAllocator Vec in thread.spawn must be rejected; diag={diag}"
    );

    // Negative 3: capturing `Send`-only (`File`, not `Sync`) MUST be rejected for `Sync`.
    let neg_sync_file = r#"
use std.fs.File;

fn require_sync(f: %c fn() -> i32) -> i32
where
    c: Type.vars.Closure,
    requires (%c fn() -> i32) :- std.sync.Sync,
{
    f()
}

fn check_file(file: File) -> i32 {
    require_sync(|| -> i32 {
        let _ = file;
        0i32
    })
}

pub fn main() -> i32 { 0i32 }
"#;
    let (errs, diag) = check_case(&dir, "neg_closure_sync_file", neg_sync_file);
    assert!(
        errs > 0,
        "closure capturing non-Sync File must be rejected for Sync; diag={diag}"
    );
}

#[test]
fn gap_04_43_evaluated_attrs_align_volatile_precision_and_metadata_hygiene() {
    let dir = TempCaseDir::new("attrs_hygiene");

    // Positive: `^attrs.layout.align(16)`, `const ALIGN = 32; ^attrs.layout.align(ALIGN)`,
    // field-level `^attrs.mem.volatile` NOT tainting sibling fields in `pure fn`, and user
    // metadata containing `"packed cold test"` NOT falsely activating layout/compiler flags!
    let pos = r#"
const CUSTOM_ALIGN: usize = 32usize;

^attrs.layout.align(16usize)
struct Aligned16 {
    tag: u8,
    val: u32,
}

^attrs.layout.align(CUSTOM_ALIGN)
struct AlignedConst {
    tag: u8,
}

^{ note: "packed cold test" }
struct PlainWithMetadata {
    a: u8,
    b: u64,
}

struct MmioDevice {
    ^attrs.mem.volatile
    status: u32,
    cached_id: u32,
}

-- Reading non-volatile sibling `cached_id` in `pure fn` MUST succeed (no raw `"volatile"` struct taint)!
pure fn read_cached(dev: MmioDevice) -> u32 {
    dev.cached_id
}

pub fn main() -> i32 {
    if Type.align_of(Aligned16) != 16usize {
        return 1i32;
    }
    if Type.align_of(AlignedConst) != 32usize {
        return 2i32;
    }
    -- PlainWithMetadata must NOT be packed (align must be 8, not 1).
    if Type.align_of(PlainWithMetadata) != Type.align_of(u64) {
        return 3i32;
    }
    let dev = MmioDevice { status: 1u32, cached_id: 99u32 }
    if read_cached(dev) != 99u32 {
        return 4i32;
    }
    0i32
}
"#;
    let out = build_and_run_output(&dir, "attrs_pos", pos, OptimizationLevel::O0);
    assert_exit_zero(&out, "GAP-04-43 positive evaluated attrs");

    // Negative 1: reading the volatile field `dev.status` in `pure fn` MUST still fail `E7501`!
    let neg_vol_field = r#"
struct MmioDevice {
    ^attrs.mem.volatile
    status: u32,
    cached_id: u32,
}

pure fn read_status(dev: MmioDevice) -> u32 {
    dev.status
}

pub fn main() -> i32 { 0i32 }
"#;
    let (errs, diag) = check_case(&dir, "attrs_neg_vol_field", neg_vol_field);
    assert!(
        errs > 0 && diag.contains("7501"),
        "reading volatile field in pure fn must fail E7501; errs={errs}, diag={diag}"
    );

    // Negative 2: non-power-of-two `^attrs.layout.align(3usize)` MUST be rejected!
    let neg_bad_align = r#"
^attrs.layout.align(3usize)
struct BadAlign {
    x: u32,
}

pub fn main() -> i32 {
    let _ = Type.align_of(BadAlign);
    0i32
}
"#;
    let (errs, diag) = check_case(&dir, "attrs_neg_bad_align", neg_bad_align);
    assert!(
        errs > 0,
        "non-power-of-two attrs.layout.align(3) must be rejected; diag={diag}"
    );

    // Negative 3: combining `^attrs.layout.align(16usize)` with `^attrs.packed.byte` MUST be rejected!
    let neg_align_packed = r#"
^attrs.layout.align(16usize)
^attrs.packed.byte
struct BadAlignPacked {
    x: u32,
}

pub fn main() -> i32 {
    let _ = Type.align_of(BadAlignPacked);
    0i32
}
"#;
    let (errs, diag) = check_case(&dir, "attrs_neg_align_packed", neg_align_packed);
    assert!(
        errs > 0,
        "combining attrs.layout.align with attrs.packed.byte must be rejected; diag={diag}"
    );
}

#[test]
fn wave1_followups_member_spans_impl_use_and_private_struct_fields() {
    let dir = TempCaseDir::new("wave1_followups");

    // 1. Per-field & per-variant spans registered from `nominals.rs` are distinct real spans!
    let spans_src = r#"
use meta;

struct RecordSpan {
    first_field: u32,
    second_field: u64,
}

enum EventSpan {
    alpha(u32),
    beta {
        code: u16,
        flag: bool,
    },
}

pure comptime fn verify_member_spans() -> bool {
    let fspans = meta.struct_field_spans(RecordSpan);
    if fspans.len() != 2 { return false; }
    if not (fspans[0].start() < fspans[1].start()) { return false; }

    let vspans = meta.enum_variant_spans(EventSpan);
    if vspans.len() != 2 { return false; }
    if not (vspans[0].start() < vspans[1].start()) { return false; }

    let vfspans = meta.enum_variant_field_spans(EventSpan);
    if vfspans.len() != 2 { return false; }
    if vfspans[0].len() != 1 or vfspans[1].len() != 2 { return false; }
    if not (vfspans[1][0].start() < vfspans[1][1].start()) { return false; }
    true
}

const SPANS_OK: bool = verify_member_spans();

pub fn main() -> i32 {
    if SPANS_OK { 0i32 } else { 1i32 }
}
"#;
    let out = build_and_run_output(&dir, "member_spans", spans_src, OptimizationLevel::O0);
    assert_exit_zero(&out, "Wave 1C per-field & per-variant spans");

    // 2. Multi-module package: `impl use` re-homing + `private` struct field visibility!
    let pkg_dir = dir.path().join("vis_pkg");
    let src_dir = pkg_dir.join("src");
    let sub_dir = src_dir.join("vault").join("child");
    fs::create_dir_all(&sub_dir).unwrap();
    fs::write(
        pkg_dir.join("package.fl"),
        r#"pub const PACKAGE = {
    namespace: "test.wave2",
    name: "vis_pkg",
    version: "0.1.0",
    entry: "src/lib.fl",
    implicit_prelude: false,
}
"#,
    )
    .unwrap();
    fs::write(
        src_dir.join("vault").join("mod.fl"),
        r#"
pub mod child;

pub struct Vault {
    pub label: i32,
    private secret: i32,
}

impl use @vault_ops.vault_methods;

impl Vault {
    pub fn make(label: i32, secret: i32) -> Vault {
        Vault { label: label, secret: secret }
    }

    pub fn reveal(*self) -> i32 {
        self.secret.*
    }
}
"#,
    )
    .unwrap();
    fs::write(
        src_dir.join("vault").join("child").join("mod.fl"),
        r#"
use @vault.Vault;

-- Submodule of `vault` IS allowed to access `private` field `secret`!
pub fn child_read_and_bump(v: *Vault) -> i32 {
    v.secret.* = v.secret.* + 1i32;
    let copy_v = Vault { label: v.label.*, secret: v.secret.* };
    let Vault { label: _, secret: s } = copy_v;
    s
}
"#,
    )
    .unwrap();
    fs::write(
        src_dir.join("vault_ops.fl"),
        r#"
use @vault.Vault;

impl:vault_methods Vault {
    pub fn label_plus_ten(*self) -> i32 {
        self.label.* + 10i32
    }
}
"#,
    )
    .unwrap();
    fs::write(
        src_dir.join("lib.fl"),
        r#"
pub mod vault;
mod vault_ops;

use vault.Vault;
use vault.child.child_read_and_bump;

pub fn main() -> i32 {
    var v = Vault.make(5i32, 41i32);
    if v.label_plus_ten() != 15i32 {
        return 1i32;
    }
    let bumped = child_read_and_bump(v.ref);
    if bumped != 42i32 or v.reveal() != 42i32 {
        return 2i32;
    }
    0i32
}
"#,
    )
    .unwrap();
    let bin = dir.path().join("vis_pkg_bin");
    build_path_fcu(
        &pkg_dir,
        &sysroot_dir(),
        dir.cache(),
        &bin,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 2,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("expected `vis_pkg` to build cleanly, got:\n{e}"));
    let out = Command::new(&bin)
        .current_dir(&pkg_dir)
        .output()
        .expect("run vis_pkg");
    assert_exit_zero(
        &out,
        "Wave 1F impl use re-homing + submodule private field access",
    );

    // 3. Negative: sibling/root module reading, writing, constructing, or destructuring
    //    `vault.Vault.secret` (marked `private`) MUST be rejected with E2271!
    for (case_name, bad_body) in [
        (
            "read_private_field",
            "let v = Vault.make(1i32, 2i32); v.secret",
        ),
        (
            "write_private_field",
            "var v = Vault.make(1i32, 2i32); v.secret = 9i32; 0i32",
        ),
        (
            "construct_private_field",
            "let _ = Vault { label: 1i32, secret: 2i32 }; 0i32",
        ),
        (
            "pattern_private_field",
            "let v = Vault.make(1i32, 2i32); let Vault { label: _, secret: s } = v; s",
        ),
    ] {
        fs::write(
            src_dir.join("lib.fl"),
            format!(
                r#"
pub mod vault;
mod vault_ops;

use vault.Vault;

pub fn main() -> i32 {{
    {bad_body}
}}
"#
            ),
        )
        .unwrap();
        let rep = check_path_fcu(&pkg_dir, &sysroot_dir(), dir.cache(), 2);
        let (errs, diag) = match rep {
            Ok(r) => (r.error_count, r.diagnostics.join("\n")),
            Err(e) => (1, e),
        };
        assert!(
            errs > 0 && diag.contains("2271"),
            "Wave 1F `{case_name}` must be rejected with E2271; errs={errs}, diag={diag}"
        );
    }
}

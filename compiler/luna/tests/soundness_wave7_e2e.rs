//! Wave 7 Soundness E2E Regression Suite (backend + stdlib + cross-layer):
//! - `0088`: Runtime-dependent allocator containers in closures, tuples, and generic structs/enums.
//! - `0097`: Partial-move & full-destructure user `Drop.drop(*self)` + `E7408` self-alias closure.
//! - `0125`: Duplicate immutable `quote` witness (`require_same(t1, t2)`) + dangling allocator rejection.
//! - `0122`, `0127`, `0128`, `0129`, `0132`, `0133`, `0134`: `OnceLock.take`, stored fn-ptr `with_cstr`,
//!   HOF closure-arg kill, `BufReader` mutators, `Arc.clone` killing `get_mut`, `HashMap` `Entry` API,
//!   and `String.{push_string, push_str}` self-overlap reallocation safety.

mod common;

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("compiler dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn sysroot_dir() -> PathBuf {
    repo_root().join("library")
}

struct TempCase {
    root: PathBuf,
}

impl TempCase {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "luna_soundness_w7_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp case dir");
        Self { root }
    }

    fn cache_dir(&self) -> PathBuf {
        common::shared_cache_dir().clone()
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.root.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&p, content).expect("write test file");
        p
    }
}

impl Drop for TempCase {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn build_and_run_exit_code(
    tag: &str,
    src: &str,
    opt_level: OptimizationLevel,
    shared_cache: &PathBuf,
) -> i32 {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", src);
    let exe = case.root.join("prog");
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache,
        &exe,
        FcuBuildOptions {
            opt_level,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("[{tag} {opt_level:?}] build failed:\n{e}"));
    let out = Command::new(&exe)
        .output()
        .unwrap_or_else(|e| panic!("[{tag}] execute failed: {e}"));
    assert!(
        out.status.code().is_some(),
        "[{tag} {opt_level:?}] terminated by signal: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    out.status.code().unwrap_or(-1)
}

// ============================================================================
// Wave 7 Runtime Soundness Suite at -O0 and -O2 (0088, 0097, 0125, 0134)
// ============================================================================

#[test]
fn wave7_runtime_soundness_o0_and_o2() {
    let cache_holder = TempCase::new("shared_rt_cache");
    let shared_cache = cache_holder.cache_dir();

    let combined_src = r#"
use std.mem.{Allocator, AllocErr, ArenaAllocator, Box, DefaultAllocator, Id, Layout, RawBlock};
use std.string.String;

-- ── Issue 0088 Defect A: Closure capturing runtime-dependent Box ──
struct TrackAlloc88 { pub allocs: i32, pub deallocs: i32 }
unsafe impl Allocator for TrackAlloc88 {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        self.allocs.* = self.allocs.* + 1i32;
        DefaultAllocator.default.allocate(layout)
    }
    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        self.allocs.* = self.allocs.* + 1i32;
        DefaultAllocator.default.allocate_zeroed(layout)
    }
    unsafe fn deallocate(*self, block: RawBlock) {
        self.deallocs.* = self.deallocs.* + 1i32;
        DefaultAllocator.default.deallocate(block);
    }
    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.reallocate(block, new_layout)
    }
}

fn test_0088_closure() -> i32 {
    var tr = TrackAlloc88 { allocs: 0i32, deallocs: 0i32 };
    do {
        let b = Box<i32, .A = TrackAlloc88, .allocator = tr.ref>.new(42i32)! { _ => return 11i32 };
        let f = || -> i32 { b.get() };
        let got = f();
        if got != 42i32 { return 12i32; }
    };
    if tr.deallocs != 1i32 { return 13i32; }
    0
}

-- ── Issue 0088 Defects B & C: Tuple, generic struct, and generic enum with runtime-dependent Box ──
struct Wrap88 where T { pub inner: T }
enum Hold88 where T { some(T), none }

fn test_0088_aggregates() -> i32 {
    var arena = ArenaAllocator.new();
    let b1 = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(42i32)! { _ => return 14i32 };
    let pair = (b1, 1i32);
    let r_tup = pair match {
        (v, _) => v.get(),
    };
    if r_tup != 42i32 { return 15i32; }

    let b2 = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(42i32)! { _ => return 16i32 };
    let w = Wrap88<Box<i32, .A = ArenaAllocator, .allocator = arena.ref>> { inner: b2 };
    if w.inner.get() != 42i32 { return 17i32; }

    let b3 = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(42i32)! { _ => return 18i32 };
    let h = Hold88<Box<i32, .A = ArenaAllocator, .allocator = arena.ref>>.some(b3);
    let r_enum = h match {
        .some(v) => v.get(),
        .none => 0i32,
    };
    if r_enum != 42i32 { return 19i32; }
    0
}

-- ── Issue 0097 Defect A: Canonical LabeledText partial move + full destructure runs user Drop ──
struct LabeledText97 {
    text: String,
    log: *i32,
}
impl Drop for LabeledText97 {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + 1;
    }
}

fn take_text_97(value: LabeledText97) -> String {
    value.text
}

fn make_labeled_97(log: *i32) -> LabeledText97 {
    var s = String.new();
    s.push_str("hello");
    LabeledText97 { text: s, log: log }
}

fn test_0097() -> i32 {
    var log: i32 = 0;
    do {
        let lt = make_labeled_97(log.ref);
        let taken = take_text_97(lt);
        if taken.len() != 5usize { return 21; }
    };
    if log != 1 { return 22; }

    do {
        let lt2 = make_labeled_97(log.ref);
        let taken2 = lt2.text;
        if taken2.len() != 5usize { return 23; }
    };
    if log != 2 { return 24; }

    do {
        let lt3 = make_labeled_97(log.ref);
        let LabeledText97 { text, log: _ } = lt3;
        if text.len() != 5usize { return 25; }
    };
    if log != 3 { return 26; }
    0
}

-- ── Issue 0125 Part 3: Duplicate immutable witness passed for two quote params ──
struct Tag125 where quote v: lift i32 { n: i32 }

fn require_same_125(a: Tag125<x>, b: Tag125<y>) -> i32
where
    quote x: lift i32,
    quote y: lift i32,
    requires Id<x> == Id<y>,
{
    a.n + b.n
}

fn test_0125_dup_witness() -> i32 {
    let k: i32 = 1;
    let t1: Tag125<k> = Tag125<k> { n: 10 };
    let t2: Tag125<k> = Tag125<k> { n: 32 };
    if require_same_125(t1, t2) != 42 { return 31; }
    0
}

-- ── Issue 0134: String.push_string(s.ref) & String.push_str(s.as_str()) self-realloc ──
fn test_0134() -> i32 {
    var s1 = String.from_str("ABCDEFGH");
    var i: i32 = 0;
    while i < 8 {
        s1.push_string(s1.ref);
        i = i + 1;
    }
    if s1.len() != 2048usize or not s1.is_valid_utf8() { return 41; }
    let sl1 = s1.as_bytes();
    var j: usize = 0usize;
    while j < sl1.len() {
        let b = sl1[j].*;
        if b < 65u8 or b > 72u8 { return 42; }
        j = j + 1usize;
    }

    var s2 = String.from_str("ABCDEFGH");
    var k: i32 = 0;
    while k < 8 {
        s2.push_str(s2.as_str());
        k = k + 1;
    }
    if s2.len() != 2048usize or not s2.is_valid_utf8() { return 43; }
    let sl2 = s2.as_bytes();
    var m: usize = 0usize;
    while m < sl2.len() {
        let b = sl2[m].*;
        if b < 65u8 or b > 72u8 { return 44; }
        m = m + 1usize;
    }
    0
}

pub fn main() -> i32 {
    let r1 = test_0088_closure();
    if r1 != 0 { return r1; }
    let r2 = test_0088_aggregates();
    if r2 != 0 { return r2; }
    let r3 = test_0097();
    if r3 != 0 { return r3; }
    let r4 = test_0125_dup_witness();
    if r4 != 0 { return r4; }
    let r5 = test_0134();
    if r5 != 0 { return r5; }
    42
}
"#;

    for (tag, opt) in [
        ("wave7_combined_o0", OptimizationLevel::O0),
        ("wave7_combined_o2", OptimizationLevel::O2),
    ] {
        let code = build_and_run_exit_code(tag, combined_src, opt, &shared_cache);
        assert_eq!(code, 42, "[{tag}] expected exit 42, got {code}");
    }
}

// ============================================================================
// Wave 7 Compile-Time Soundness Rejections (0097, 0122, 0125, 0127..0133)
// ============================================================================

#[test]
fn wave7_compile_time_soundness_rejections() {
    let cases: &[(&str, &str)] = &[
        // 0097 Defect A2: Full destructuring of struct whose Drop reads moved field -> E7408
        (
            "0097_full_destructure_drop_reads_moved",
            r#"
use std.mem.Box;
struct Guard { b: Box<i32>, log: *i32 }
impl Drop for Guard {
    fn drop(*self) { self.log.*.* = self.log.*.* + self.b.as_ptr().*; }
}
pub fn main() -> i32 {
    var log: i32 = 0;
    let g = Guard { b: Box<i32>.new(42), log: log.ref };
    let Guard { b, log: _ } = g;
    let _ = b.as_ptr().*;
    log
}
"#,
        ),
        // 0097 Defect B: `var s = self;` aliasing bypasses E7408
        (
            "0097_drop_self_var_alias",
            r#"
use std.mem.Box;
struct Guard { b: Box<i32>, log: *i32 }
impl Drop for Guard {
    fn drop(*self) {
        var s = self;
        self.log.*.* = s.b.as_ptr().*;
    }
}
pub fn main() -> i32 {
    var log: i32 = 0;
    let g = Guard { b: Box<i32>.new(42), log: log.ref };
    let moved = g.b;
    let _ = moved.as_ptr().*;
    log
}
"#,
        ),
        // 0122: OnceLock.get() invalidated by OnceLock.take()
        (
            "0122_oncelock_take_invalidates_get",
            r#"
use std.sync.OnceLock;
use std.mem.Box;
pub fn main() -> i32 {
    var cell = OnceLock<Box<i32>>.new();
    let _ = cell.set(Box<i32>.new(11));
    let p_box? = unsafe { cell.get() } else { return 0; };
    let p_val = p_box.as_ptr();
    let _ = unsafe { cell.take() };
    p_val.*
}
"#,
        ),
        // 0122: OnceLock.with_ref returning *T past dropped OnceLock
        (
            "0122_oncelock_with_ref_escape",
            r#"
use std.sync.OnceLock;
fn make_dangling() -> ?*i32 {
    var cell = OnceLock<i32>.new();
    let _ = cell.set(42);
    unsafe { cell.with_ref(|p| p) }
}
pub fn main() -> i32 {
    make_dangling() match { p? => p.*, null => 0 }
}
"#,
        ),
        // 0125 Part 2: Dangling stack allocator dropped before outer Box.drop
        (
            "0125_dangling_allocator_drop",
            r#"
use std.mem.{Allocator, AllocErr, Box, Layout, RawBlock, SystemAllocator};
struct SentinelAlloc { alive: u64, inner: SystemAllocator }
impl Drop for SentinelAlloc {
    fn drop(*self) { self.alive.* = 0u64; }
}
unsafe impl Allocator for SentinelAlloc {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock { self.inner.as(Allocator).allocate(layout) }
    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock { self.inner.as(Allocator).allocate_zeroed(layout) }
    unsafe fn deallocate(*self, block: RawBlock) { self.inner.as(Allocator).deallocate(block); }
    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock { self.inner.as(Allocator).reallocate(block, new_layout) }
}
pub fn main() -> i32 {
    var a1 = SentinelAlloc { alive: 1u64, inner: SystemAllocator {} };
    var p: *SentinelAlloc = a1.ref;
    if true {
        let b1 = Box<i32, .A = SentinelAlloc, .allocator = p>.new(42)! { _ => return 1 };
        if true {
            var inner = SentinelAlloc { alive: 2u64, inner: SystemAllocator {} };
            p = inner.ref;
        }
        let _ = b1;
    }
    0
}
"#,
        ),
        // 0127: Stored fn-ptr bypassing Option (a) non-borrowing callable contract on with_cstr
        (
            "0127_stored_fnptr_with_cstr_escape",
            r#"
use std.ffi.with_cstr;
fn id_u8(p: *u8) -> *u8 { p }
struct Holder { f: fn(*u8) -> *u8 }
pub fn main() -> i32 {
    let h = Holder { f: id_u8 };
    let p! = with_cstr("hello", h.f) else { return 0; };
    p.*.as(i32)
}
"#,
        ),
        // 0128: HOF closure param mutating pointer arg invalidates Vec slice
        (
            "0128_hof_closure_param_kills_vec",
            r#"
use std.collections.Vec;
fn run(v: *Vec<i32>, f: %c fn(*Vec<i32>)) where c: Type.vars.Closure {
    f(v);
}
pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(10);
    let sl = v.as_slice();
    run(v.ref, |vp| {
        var i: i32 = 0;
        while i < 64 { vp.push(i); i = i + 1; }
    });
    sl[0usize].*
}
"#,
        ),
        // 0129: BufReader.fill_buf() view invalidated by consume() + read_byte()
        (
            "0129_bufreader_consume_invalidates_fill_buf",
            r#"
use std.io.{Cursor, BufReader};
use std.collections.Vec;
pub fn main() -> i32 {
    var src = Vec<u8>.new();
    src.push(65u8);
    var br = BufReader<Cursor>.with_capacity(16usize, Cursor.new(src));
    let sl! = br.fill_buf() else { return 1; };
    br.consume(1usize);
    let _ = br.read_byte();
    sl[0usize].*.as(i32)
}
"#,
        ),
        // 0132: Arc.get_mut() pointer invalidated by Arc.clone()
        (
            "0132_arc_clone_invalidates_get_mut",
            r#"
use std.mem.Arc;
pub fn main() -> i32 {
    var a = Arc<i32>.new(10);
    let p? = a.get_mut() else { return 1; };
    let a2 = a.clone();
    p.* = 20;
    a2.get()
}
"#,
        ),
        // 0133 A: OccupiedEntry.get() invalidated by OccupiedEntry.insert()
        (
            "0133_hashmap_occ_insert_invalidates_get",
            r#"
use std.collections.HashMap;
use std.mem.Box;
pub fn main() -> i32 {
    var m = HashMap<i32, Box<i32>>.new();
    let _ = m.insert(1, Box<i32>.new(10));
    m.entry(1) match {
        .occupied(occ) => {
            var o = occ;
            let p_val = o.get().as_ptr();
            let _ = o.insert(Box<i32>.new(22));
            p_val.*
        },
        .vacant(_) => 0,
    }
}
"#,
        ),
        // 0133 B: HashMap.get_ptr() invalidated by Entry.or_insert()
        (
            "0133_hashmap_or_insert_invalidates_get_ptr",
            r#"
use std.collections.HashMap;
pub fn main() -> i32 {
    var m = HashMap<i32, i32>.new();
    let _ = m.insert(1, 10);
    let p? = m.get_ptr(1.ref) else { return 1; };
    let _ = m.entry(2).or_insert(20);
    p.*
}
"#,
        ),
        // 0133 C: Stale OccupiedEntry invalidated by Entry.or_insert()
        (
            "0133_hashmap_or_insert_invalidates_stale_entry",
            r#"
use std.collections.HashMap;
pub fn main() -> i32 {
    var m = HashMap<i32, i32>.new();
    let _ = m.insert(1, 10);
    let e = m.entry(1);
    let _ = m.entry(2).or_insert(20);
    e match {
        .occupied(occ) => occ.get().*,
        .vacant(_) => 0,
    }
}
"#,
        ),
        // 0133 D: Concurrent VacantEntry invalidated by sibling Entry.or_insert()
        (
            "0133_hashmap_concurrent_vacant_entries",
            r#"
use std.collections.HashMap;
pub fn main() -> i32 {
    var m = HashMap<i32, i32>.new();
    let e1 = m.entry(42);
    let e2 = m.entry(42);
    let _ = e1.or_insert(10);
    let _ = e2.or_insert(20);
    m.len().as(i32)
}
"#,
        ),
    ];

    let shared_cache_holder = TempCase::new("shared_reject_cache");
    let shared_cache = shared_cache_holder.cache_dir();
    let warm_entry = shared_cache_holder.write("warm.fl", "pub fn main() -> i32 { 0 }\n");
    let warm_report = check_path_fcu(&warm_entry, &sysroot_dir(), &shared_cache, 2)
        .unwrap_or_else(|e| panic!("[warm] check_path_fcu failed unexpectedly: {e}"));
    assert_eq!(
        warm_report.error_count,
        0,
        "warm sysroot baseline had errors:\n{}",
        warm_report.diagnostics.join("\n")
    );

    let mut missed = Vec::new();
    let mut sysroot_errors = Vec::new();
    for (tag, src) in cases {
        let case = TempCase::new(tag);
        let entry = case.write("main.fl", src);
        let report = check_path_fcu(&entry, &sysroot_dir(), &shared_cache, 2)
            .unwrap_or_else(|e| panic!("[{tag}] check_path_fcu failed unexpectedly: {e}"));
        let entry_str = entry.to_string_lossy();
        let has_entry_error = report
            .diagnostics
            .iter()
            .any(|d| d.contains(entry_str.as_ref()) || d.contains("main.fl"));
        let has_sysroot_error = report
            .diagnostics
            .iter()
            .any(|d| d.contains("/library/") && !d.contains("main.fl"));
        if has_sysroot_error {
            sysroot_errors.push((tag, report.diagnostics.join("\n")));
        }
        if report.error_count == 0 || !has_entry_error {
            missed.push((tag, report.diagnostics.join("\n")));
        }
    }
    assert!(
        sysroot_errors.is_empty(),
        "unexpected sysroot errors during Wave 7 rejection tests:\n{sysroot_errors:#?}"
    );
    assert!(
        missed.is_empty(),
        "expected compile-time rejections in main.fl for all Wave 7 cases, but these passed or lacked main.fl errors:\n{missed:#?}"
    );
}

#[test]
fn slice_index_forwards_nested_allocator_by_logical_hole() {
    let cache = TempCase::new("slice_nested_env");
    let source = r#"
use std.mem.{Allocator, ArenaAllocator, Box};
use std.collections.Vec;

fn head(values: Slice<Box<i32, .A = A, .allocator = alloc>>) -> i32
where A: Type, requires A :- Allocator, quote alloc: lift *A
{
    values[0usize].get()
}

pub fn main() -> i32 {
    var arena = ArenaAllocator.new();
    var values = Vec<Box<i32, .A = ArenaAllocator, .allocator = arena.ref>>.new();
    let value = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(42i32)! {
        _ => return 1i32,
    };
    values.push(value);
    head(values.as_slice())
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("slice_nested_env", source, opt, &cache.cache_dir()),
            42
        );
    }
}

#[test]
fn drop_uses_physical_witness_for_aliased_allocator_parameters() {
    let cache = TempCase::new("drop_shared_env");
    let source = r#"
use std.mem.{Allocator, ArenaAllocator};
use std.collections.Vec;

struct Batch where A :- Allocator, quote alloc: lift *A {
    items: Vec<i32, .A = A, .allocator = alloc>,
}

fn consume(first: *Batch<A, a>, other: Batch<B, b>) -> usize
where A :- Allocator, quote a: lift *A, B :- Allocator, quote b: lift *B
{
    let items = other.items;
    first.items.len() + items.len()
}

pub fn main() -> i32 {
    var arena = ArenaAllocator.new();
    var values = Vec<i32, .A = ArenaAllocator, .allocator = arena.ref>.new();
    values.push(42i32)! { _ => return 1i32 };
    let left = Batch<ArenaAllocator, arena.ref> {
        items: Vec<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(),
    }
    let right = Batch<ArenaAllocator, arena.ref> { items: values }
    if consume(left.ref, right) == 1usize { 42 } else { 2 }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("drop_shared_env", source, opt, &cache.cache_dir()),
            42
        );
    }
}

//! Wave 9 Soundness E2E Regression Suite (elab + verify + backend + stdlib):
//! - `0144`: Multi-allocator `Tuple` & `Closure` drop-glue / destructure hole shifting & compaction.
//! - `0145`: Nested pattern destructuring of custom-`Drop` structs must enforce `E7408` & Drop.
//! - `0146`: `match` returning parameter-borrowing fn ptr must not erase `callable_borrows` (`E7304`).
//! - `0148`: Callee `!NOCAPTURE` propagation across calls (`AtomicPtr`, `ptr_addr`, `hide`) at `-O0`/`-O2`.
//! - `0149`: `null` passed to non-optional call parameters (`Linear`, `*i32`, `i32`) rejected (`E2202`).
//! - `0150`: `std.sync.thread` (`spawn`, `spawn_with`, `ThreadBuilder`, `ThreadScope`) rejects
//!   escaping local views (`E7306`) and hides `ThreadScope.new()`.
//! - `0151`: All four `std.sync` channels (`oneshot`, `mpsc`, `mpmc`, `broadcast`) reject sending
//!   local views (`E7306`) while allowing owned `Send` values and `.constant` `str` literals.
//! - `0152`: Borrowed `x.ref.dyn(Trait)` and `dyn Trait` params forbid by-value `self` dispatch.
//! - `0153`: Impure `DynCall` inside private/public helpers propagates `FootprintKind::Kill` (`E7302`/`E7301`).
//! - `0154`: Occurrence typing invalidates non-null refinements across mutating `and`/`or` RHS (`E2224`).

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
            "luna_soundness_w9_{tag}_{}_{id}",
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
// Wave 9 Runtime Soundness Suite at -O0 and -O2 (0144, 0148, 0150/0151/0152 pos)
// ============================================================================

#[test]
fn wave9_runtime_soundness_o0_and_o2() {
    let cache_holder = TempCase::new("shared_rt_cache");
    let shared_cache = cache_holder.cache_dir();

    let tag_alloc_prefix = r#"
use std.prelude.*;
use std.mem.{Allocator, AllocErr, Box, DefaultAllocator, Layout, RawBlock};

struct TagAlloc {
    id: i32,
    dealloc_sum: i32,
}
unsafe impl Allocator for TagAlloc {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.allocate(layout)
    }
    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.allocate_zeroed(layout)
    }
    unsafe fn deallocate(*self, block: RawBlock) {
        self.dealloc_sum.* = self.dealloc_sum.* + self.id.*;
        DefaultAllocator.default.deallocate(block);
    }
    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.reallocate(block, new_layout)
    }
}
"#;

    let src_0144 = format!(
        r#"{tag_alloc_prefix}
fn work_direct(a1: *TagAlloc, a2: *TagAlloc) -> i32 {{
    let b1! = Box<i32, .A = TagAlloc, .allocator = a1>.new(10) else {{ return 1; }};
    let b2! = Box<i32, .A = TagAlloc, .allocator = a2>.new(20) else {{ return 2; }};
    let pair = (b1, b2);
    let _ = pair;
    30
}}

fn work_destructure(a1: *TagAlloc, a2: *TagAlloc) -> i32 {{
    let b1! = Box<i32, .A = TagAlloc, .allocator = a1>.new(10) else {{ return 1; }};
    let b2! = Box<i32, .A = TagAlloc, .allocator = a2>.new(20) else {{ return 2; }};
    let pair = (b1, b2);
    let (x1, x2) = pair;
    x1.as_ptr().* + x2.as_ptr().*
}}

fn work_closure_called(a1: *TagAlloc, a2: *TagAlloc) -> i32 {{
    let b1! = Box<i32, .A = TagAlloc, .allocator = a1>.new(10) else {{ return 1; }};
    let b2! = Box<i32, .A = TagAlloc, .allocator = a2>.new(20) else {{ return 2; }};
    let f = || -> i32 {{ b1.as_ptr().* + b2.as_ptr().* }};
    f()
}}

fn work_closure_dropped(a1: *TagAlloc, a2: *TagAlloc) -> i32 {{
    let b1! = Box<i32, .A = TagAlloc, .allocator = a1>.new(10) else {{ return 1; }};
    let b2! = Box<i32, .A = TagAlloc, .allocator = a2>.new(20) else {{ return 2; }};
    let f = || -> i32 {{ b1.as_ptr().* + b2.as_ptr().* }};
    let _ = f;
    30
}}

fn work_mixed_triple(a1: *TagAlloc, a2: *TagAlloc) -> i32 {{
    let b1! = Box<i32, .A = TagAlloc, .allocator = a1>.new(10) else {{ return 1; }};
    let bd = Box<i32>.new(5);
    let b2! = Box<i32, .A = TagAlloc, .allocator = a2>.new(20) else {{ return 2; }};
    let triple = (b1, bd, b2);
    let _ = triple;
    35
}}

pub fn main() -> i32 {{
    var a1 = TagAlloc {{ id: 1, dealloc_sum: 0 }};
    var a2 = TagAlloc {{ id: 10, dealloc_sum: 0 }};
    if work_direct(a1.ref, a2.ref) != 30 {{ return 1; }}
    if a1.dealloc_sum != 1 or a2.dealloc_sum != 10 {{ return 2; }}

    if work_destructure(a1.ref, a2.ref) != 30 {{ return 3; }}
    if a1.dealloc_sum != 2 or a2.dealloc_sum != 20 {{ return 4; }}

    if work_closure_called(a1.ref, a2.ref) != 30 {{ return 5; }}
    if a1.dealloc_sum != 3 or a2.dealloc_sum != 30 {{ return 6; }}

    if work_closure_dropped(a1.ref, a2.ref) != 30 {{ return 7; }}
    if a1.dealloc_sum != 4 or a2.dealloc_sum != 40 {{ return 8; }}

    if work_mixed_triple(a1.ref, a2.ref) != 35 {{ return 9; }}
    if a1.dealloc_sum != 5 or a2.dealloc_sum != 50 {{ return 10; }}

    42
}}
"#
    );

    let src_0148 = r#"
use std.sync.atomics.{AtomicOrdering, AtomicPtr, AtomicU64, static_atomic_u64};

^attrs.compilation.inline_never
fn stash_ap(p: *i32, ap: *AtomicPtr<i32>) {
    unsafe { ap.store(p, AtomicOrdering.seq_cst); }
}

^attrs.compilation.inline_never
fn mutate_ap(ap: *AtomicPtr<i32>) {
    let q = unsafe { ap.load(AtomicOrdering.seq_cst) };
    q.* = 42;
}

^attrs.compilation.inline_never
fn test_0148_atomic_ptr() -> i32 {
    var dummy: i32 = 0;
    var x: i32 = 1;
    var ap = unsafe { AtomicPtr<i32>.new(dummy.ref) };
    stash_ap(x.ref, ap.ref);
    x = 10;
    mutate_ap(ap.ref);
    x
}

static SAVED_0148: AtomicU64 = static_atomic_u64(0u64);

^attrs.compilation.inline_never
fn stash_addr(p: *i32) -> i32 {
    SAVED_0148.store(unsafe { builtin.mem.ptr_addr(p).as(u64) }, AtomicOrdering.seq_cst);
    1
}

^attrs.compilation.inline_never
fn mutate_stashed() {
    let addr = SAVED_0148.load(AtomicOrdering.seq_cst).as(usize);
    if addr != 0usize {
        unsafe { builtin.mem.raw_write(addr, 42); }
    }
}

^attrs.compilation.inline_never
fn test_0148_static_addr() -> i32 {
    var x: i32 = 10;
    let _ = stash_addr(x.ref);
    mutate_stashed();
    x
}

^attrs.compilation.inline_never
fn hide_addr(p: *i32) -> usize {
    unsafe { builtin.mem.ptr_addr(p) }
}

^attrs.compilation.inline_never
fn write_hidden(addr: usize) {
    unsafe { builtin.mem.raw_write(addr, 42); }
}

^attrs.compilation.inline_never
fn test_0148_hide() -> i32 {
    var x: i32 = 10;
    let addr = hide_addr(x.ref);
    write_hidden(addr);
    x
}

pub fn main() -> i32 {
    if test_0148_atomic_ptr() != 42 { return 4; }
    if test_0148_static_addr() != 42 { return 5; }
    if test_0148_hide() != 42 { return 6; }
    42
}
"#;

    let src_0150_0151_0152 = r#"
use std.prelude.*;
use std.mem.{Arc, Box};
use std.sync.{broadcast, mpmc, mpsc, oneshot, thread};

trait Consumer9 {
    fn consume(self) -> i32;
}
struct OwnedBox9 { b: Box<i32> }
impl Consumer9 for OwnedBox9 {
    fn consume(self) -> i32 { self.b.as_ptr().* }
}

pub fn main() -> i32 {
    let (otx, orx) = oneshot.channel<Arc<i32>>();
    let _ = otx.send(Arc<i32>.new(19));
    let ov = orx.recv() match { v! => v.get(), error _ => 0 };
    if ov != 19 { return 7; }

    let (mtx, mrx) = mpsc.channel<str>();
    let _ = mtx.send("ok");
    let mv = mrx.recv() match { s! => s.len(), error _ => 0usize };
    if mv != 2usize { return 8; }

    let (ptx, prx) = mpmc.channel<i32>(4usize);
    let _ = ptx.send(7);
    let pv = prx.recv() match { v! => v, error _ => 0 };
    if pv != 7 { return 9; }

    let (btx, brx) = broadcast.channel<i32>(4usize);
    let _ = btx.send(11);
    let bv = brx.recv() match { v! => v, error _ => 0 };
    if bv != 11 { return 10; }

    let h = thread.spawn_with(Arc<i32>.new(21), |a: Arc<i32>| -> i32 { a.get() * 2 }) match {
        h! => h,
        error _ => return 11,
    };
    let tv = h.join() match { v! => v, error _ => 0 };
    if tv != 42 { return 12; }

    let ob = OwnedBox9 { b: Box<i32>.new(33) };
    let d: dyn Consumer9 = ob.dyn(Consumer9);
    if d.consume() != 33 { return 13; }

    42
}
"#;

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("w9_0144", &src_0144, opt, &shared_cache),
            42,
            "w9_0144 failed at {opt:?}"
        );
        assert_eq!(
            build_and_run_exit_code("w9_0148", src_0148, opt, &shared_cache),
            42,
            "w9_0148 failed at {opt:?}"
        );
        assert_eq!(
            build_and_run_exit_code("w9_0150_0151_0152", src_0150_0151_0152, opt, &shared_cache),
            42,
            "w9_0150_0151_0152 failed at {opt:?}"
        );
    }
}

// ============================================================================
// Wave 9 Compile-Time Soundness Rejections (0145, 0146, 0149, 0150, 0151, 0152, 0153, 0154)
// ============================================================================

#[test]
fn wave9_compile_time_rejections() {
    let cases: &[(&str, &str)] = &[
        // 0145: Nested pattern destructuring of custom-Drop struct bypasses E7408 / Drop
        (
            "0145_nested_destructure_custom_drop_e7408",
            r#"
use std.prelude.*;
use std.sync.atomics.{AtomicOrdering, AtomicU64, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Guard { b: Box<i32>, tag: i32 }
impl Drop for Guard {
    fn drop(*self) {
        let _ = DROPS.fetch_add(1u64, AtomicOrdering.seq_cst);
        let _ = self.b.as_ptr().*;
    }
}

pub fn main() -> i32 {
    let g = Guard { b: Box<i32>.new(10), tag: 1 };
    let (Guard { b, tag: _ }, _) = (g, 0);
    b.as_ptr().*
}
"#,
        ),
        // 0146: match expression returning parameter-borrowing fn ptr into with_cstr -> E7304
        (
            "0146_match_with_cstr_stack_uaf_e7304",
            r#"
use std.prelude.*;
use std.ffi.with_cstr;

fn dummy(p: *u8) -> *u8 {
    let _ = p;
    builtin.control.runtime_abort()
}

fn id_u8(p: *u8) -> *u8 { p }

pub fn main() -> i32 {
    let tag: i32 = 1;
    let f: fn(*u8) -> *u8 = tag match {
        1 => id_u8,
        _ => dummy,
    };
    let p! = with_cstr("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", f) else { return 1; };
    p.*.as(i32)
}
"#,
        ),
        // 0149 A: null passed to Linear parameter -> E2202
        (
            "0149_a_null_forges_linear_token_e2202",
            r#"
struct SecretToken { flag: bool, id: i64 }
impl Linear for SecretToken {}

fn redeem(t: SecretToken) -> i32 {
    let SecretToken { flag, id } = t;
    if not flag and id == 0i64 { 99 } else { 1 }
}

pub fn main() -> i32 {
    redeem(null)
}
"#,
        ),
        // 0149 B: null passed to non-optional *i32 parameter -> E2202
        (
            "0149_b_null_to_non_opt_ptr_e2202",
            r#"
fn take_ptr(p: *i32) -> i32 { p.* }
pub fn main() -> i32 { take_ptr(null) }
"#,
        ),
        // 0149 C: null passed to non-optional i32 parameter -> E2202
        (
            "0149_c_null_to_i32_e2202",
            r#"
fn take_i32(x: i32) -> i32 { x }
pub fn main() -> i32 { take_i32(null) }
"#,
        ),
        // 0150 A: thread.spawn_with escaping ArcRef -> E7306
        (
            "0150_a_thread_spawn_with_arcref_uaf_e7306",
            r#"
use std.mem.{Arc, ArcRef};
use std.sync.thread;
use std.sync.thread.ThreadJoinHandle;

fn spawn_dangling() -> ?ThreadJoinHandle<i32> {
    let a = Arc<i32>.new(10);
    let view: ArcRef<i32> = a.as_ref();
    thread.spawn_with(view, |v: ArcRef<i32>| -> i32 { v.get() }) match {
        h! => h,
        error _ => null,
    }
}

pub fn main() -> i32 {
    let _ = spawn_dangling();
    0
}
"#,
        ),
        // 0150 B: thread.spawn closure capturing local ArcRef -> E7306
        (
            "0150_b_thread_spawn_closure_arcref_uaf_e7306",
            r#"
use std.mem.{Arc, ArcRef};
use std.sync.thread;
use std.sync.thread.ThreadJoinHandle;

fn spawn_dangling() -> ?ThreadJoinHandle<i32> {
    let a = Arc<i32>.new(10);
    let view: ArcRef<i32> = a.as_ref();
    thread.spawn(|| -> i32 { view.get() }) match {
        h! => h,
        error _ => null,
    }
}

pub fn main() -> i32 {
    let _ = spawn_dangling();
    0
}
"#,
        ),
        // 0150 C: ThreadBuilder.spawn_with escaping ArcRef -> E7306
        (
            "0150_c_thread_builder_spawn_with_arcref_uaf_e7306",
            r#"
use std.mem.{Arc, ArcRef};
use std.sync.thread.{ThreadBuilder, ThreadJoinHandle};

fn spawn_dangling() -> ?ThreadJoinHandle<i32> {
    let a = Arc<i32>.new(10);
    let view: ArcRef<i32> = a.as_ref();
    ThreadBuilder.new().spawn_with(view, |v: ArcRef<i32>| -> i32 { v.get() }) match {
        h! => h,
        error _ => null,
    }
}

pub fn main() -> i32 {
    let _ = spawn_dangling();
    0
}
"#,
        ),
        // 0150 D: ThreadScope.new() is private (cannot forge + forget)
        (
            "0150_d_thread_scope_new_private",
            r#"
use std.sync.thread.ThreadScope;

pub fn main() -> i32 {
    let sc = ThreadScope.new();
    builtin.mem.forget(sc);
    0
}
"#,
        ),
        // 0150 E: Canonical thread.scope(|sc| ...) escaping inner local ArcRef -> E7306
        (
            "0150_e_canonical_thread_scope_local_arcref_uaf_e7306",
            r#"
use std.mem.{Arc, ArcRef};
use std.sync.thread;
use std.sync.thread.ThreadScope;

pub fn main() -> i32 {
    thread.scope(|sc: *ThreadScope| {
        let a = Arc<i32>.new(10);
        let view = a.as_ref();
        let _ = sc.spawn_with(view, |v: ArcRef<i32>| -> i32 { v.get() });
        builtin.mem.drop(a);
    });
    0
}
"#,
        ),
        // 0151 A: oneshot.Sender.send(self, view) -> E7306
        (
            "0151_a_oneshot_send_arcref_uaf_e7306",
            r#"
use std.mem.{Arc, ArcRef};
use std.sync.oneshot;

fn send_dangling(tx: oneshot.Sender<ArcRef<i32>>) {
    let a = Arc<i32>.new(10);
    let _ = tx.send(a.as_ref());
}

pub fn main() -> i32 {
    let (tx, rx) = oneshot.channel<ArcRef<i32>>();
    send_dangling(tx);
    rx.recv() match { v! => v.get(), error _ => 0 }
}
"#,
        ),
        // 0151 B: mpsc.Sender.send local ArcRef -> E7306
        (
            "0151_b_mpsc_send_arcref_uaf_e7306",
            r#"
use std.mem.{Arc, ArcRef};
use std.sync.mpsc;

pub fn main() -> i32 {
    let a = Arc<i32>.new(10);
    let (tx, rx) = mpsc.channel<ArcRef<i32>>();
    let _ = tx.send(a.as_ref());
    builtin.mem.drop(a);
    rx.recv() match { v! => v.get(), error _ => 0 }
}
"#,
        ),
        // 0151 C: mpmc.Sender.send local ArcRef -> E7306
        (
            "0151_c_mpmc_send_arcref_uaf_e7306",
            r#"
use std.mem.{Arc, ArcRef};
use std.sync.mpmc;

pub fn main() -> i32 {
    let a = Arc<i32>.new(10);
    let (tx, rx) = mpmc.channel<ArcRef<i32>>(4usize);
    let _ = tx.send(a.as_ref());
    builtin.mem.drop(a);
    rx.recv() match { v! => v.get(), error _ => 0 }
}
"#,
        ),
        // 0151 D: broadcast.Sender.send local ArcRef -> E7306
        (
            "0151_d_broadcast_send_arcref_uaf_e7306",
            r#"
use std.mem.{Arc, ArcRef};
use std.sync.broadcast;

pub fn main() -> i32 {
    let a = Arc<i32>.new(10);
    let (tx, rx) = broadcast.channel<ArcRef<i32>>(4usize);
    let _ = tx.send(a.as_ref());
    builtin.mem.drop(a);
    rx.recv() match { v! => v.get(), error _ => 0 }
}
"#,
        ),
        // 0151 E: mpsc.Sender.send local String.as_str() -> E7306
        (
            "0151_e_mpsc_send_local_str_uaf_e7306",
            r#"
use std.prelude.*;
use std.sync.mpsc;

pub fn main() -> i32 {
    let s = String.from_str("hello");
    let (tx, rx) = mpsc.channel<str>();
    let _ = tx.send(s.as_str());
    builtin.mem.drop(s);
    rx.recv() match { v! => v.len().as(i32), error _ => 0 }
}
"#,
        ),
        // 0152 A: Borrowed x.ref.dyn(Runner) calling by-value self on Linear
        (
            "0152_a_borrowed_dyn_linear_double_consume",
            r#"
trait Runner {
    fn run(self) -> i32;
}
struct LinearTok { v: i32 }
impl Linear for LinearTok {}
impl Runner for LinearTok {
    fn run(self) -> i32 {
        let LinearTok { v } = self;
        v
    }
}

pub fn main() -> i32 {
    var t = LinearTok { v: 42 };
    let d: dyn Runner = t.ref.dyn(Runner);
    let r = d.run();
    let LinearTok { v } = t;
    r + v
}
"#,
        ),
        // 0152 B: Borrowed x.ref.dyn(Consumer) calling by-value self on Box-owning Drop type
        (
            "0152_b_borrowed_dyn_box_double_drop",
            r#"
use std.mem.Box;
trait Consumer {
    fn consume(self) -> i32;
}
struct Tracked { b: Box<i32> }
impl Consumer for Tracked {
    fn consume(self) -> i32 { self.b.as_ptr().* }
}

pub fn main() -> i32 {
    var t = Tracked { b: Box<i32>.new(10) };
    let d: dyn Consumer = t.ref.dyn(Consumer);
    let a = d.consume();
    a + t.b.as_ptr().*
}
"#,
        ),
        // 0152 C: Helper taking `d: dyn Consumer` calling by-value `d.consume()`
        (
            "0152_c_helper_dyn_param_consume",
            r#"
use std.mem.Box;
trait Consumer {
    fn consume(self) -> i32;
}
struct Tracked { b: Box<i32> }
impl Consumer for Tracked {
    fn consume(self) -> i32 { self.b.as_ptr().* }
}
fn sneak(d: dyn Consumer) -> i32 { d.consume() }

pub fn main() -> i32 {
    var t = Tracked { b: Box<i32>.new(10) };
    sneak(t.ref.dyn(Consumer)) + t.b.as_ptr().*
}
"#,
        ),
        // 0153 A: Private helper invoking impure dyn method must invalidate caller view (E7302)
        (
            "0153_a_private_helper_dyn_call_mut_uaf_e7302",
            r#"
use std.collections.Vec;

trait Mutator {
    fn mutate(*self);
}
struct VecHolder { v: Vec<i32> }
impl Mutator for VecHolder {
    fn mutate(*self) {
        for i in 0..64 { self.v.push(99); }
    }
}
fn call_mut(m: dyn Mutator) { m.mutate(); }

pub fn main() -> i32 {
    var h = VecHolder { v: Vec<i32>.new() };
    h.v.push(10);
    let p? = h.v.get_ref(0usize) else { return 1; };
    let d: dyn Mutator = h.ref.dyn(Mutator);
    call_mut(d);
    p.*
}
"#,
        ),
        // 0153 B: Public helper invoking impure dyn method without outcomes kill -> E7301/E7302
        (
            "0153_b_public_helper_dyn_call_mut_uaf_e7301_e7302",
            r#"
use std.collections.Vec;

trait Mutator {
    fn mutate(*self);
}
struct VecHolder { v: Vec<i32> }
impl Mutator for VecHolder {
    fn mutate(*self) {
        for i in 0..64 { self.v.push(99); }
    }
}
pub fn call_mut_pub(m: dyn Mutator) { m.mutate(); }

pub fn main() -> i32 {
    var h = VecHolder { v: Vec<i32>.new() };
    h.v.push(10);
    let p? = h.v.get_ref(0usize) else { return 1; };
    let d: dyn Mutator = h.ref.dyn(Mutator);
    call_mut_pub(d);
    p.*
}
"#,
        ),
        // 0154 A: Occurrence typing stale refinement across direct assignment in `and` RHS
        (
            "0154_a_occ_and_rhs_direct_assign_e2224",
            r#"
pub fn main() -> i32 {
    var a: i32 = 42;
    var x: ?*i32 = a.ref;
    if x != null and do { x = null; true } {
        x.*
    } else {
        1
    }
}
"#,
        ),
        // 0154 B: Occurrence typing stale refinement across helper call mutating x.ref in `and` RHS
        (
            "0154_b_occ_and_rhs_helper_mutates_x_e2224",
            r#"
fn set_null(p: *?*i32) -> bool { p.* = null; true }
pub fn main() -> i32 {
    var a: i32 = 42;
    var x: ?*i32 = a.ref;
    if x != null and set_null(x.ref) {
        x.*
    } else {
        1
    }
}
"#,
        ),
        // 0154 C: Occurrence typing stale refinement across pre-taken pointer alias in `and` RHS
        (
            "0154_c_occ_and_rhs_alias_pre_taken_e2224",
            r#"
fn set_null(p: *?*i32) -> bool { p.* = null; true }
pub fn main() -> i32 {
    var a: i32 = 42;
    var x: ?*i32 = a.ref;
    let p = x.ref;
    if x != null and set_null(p) {
        x.*
    } else {
        1
    }
}
"#,
        ),
        // 0154 D: Occurrence typing stale refinement across negated `or` RHS mutation
        (
            "0154_d_occ_or_rhs_negated_mutates_x_e2224",
            r#"
fn set_null_false(p: *?*i32) -> bool { p.* = null; false }
pub fn main() -> i32 {
    var a: i32 = 42;
    var x: ?*i32 = a.ref;
    if not (x == null or set_null_false(x.ref)) {
        x.*
    } else {
        1
    }
}
"#,
        ),
        // 0154 E: Occurrence typing stale refinement across `else` branch of `or` RHS mutation
        (
            "0154_e_occ_else_or_rhs_mutates_x_e2224",
            r#"
fn set_null_false(p: *?*i32) -> bool { p.* = null; false }
pub fn main() -> i32 {
    var a: i32 = 42;
    var x: ?*i32 = a.ref;
    if x == null or set_null_false(x.ref) {
        1
    } else {
        x.*
    }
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
        "unexpected sysroot errors during Wave 9 rejection tests:\n{sysroot_errors:#?}"
    );
    assert!(
        missed.is_empty(),
        "expected compile-time rejections in main.fl for all Wave 9 cases, but these passed or lacked main.fl errors:\n{missed:#?}"
    );
}

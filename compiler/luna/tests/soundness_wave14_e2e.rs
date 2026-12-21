//! Wave 14 Soundness E2E Regression Suite (`issues/0164`, `0165`, `0166`, `0167`):
//! - `0164`: Early exits (`return`, `break`, `continue`, `!`) inside `match` arm bodies or guards
//!   must flush synthetic temporary scrutinee `CleanupScope`s and active guard wildcard drops in
//!   LIFO order without double-dropping on normal fallthrough or guard failure.
//! - `0165`: Non-local `return` inside direct-passing effect handler arms must deduplicate arm
//!   locals already dropped by `val`'s `CleanupScope` so every arm local drops exact once (fixing
//!   `RwLockReadGuard` exclusivity breach), while still dropping synthetic temporaries (0164+0165).
//! - `0166`: Non-local `break`, `continue`, and capturing-handler `return`/`!` in outlined effect
//!   handler thunks (and capturing computation bodies) must transfer control cleanly via the
//!   unified `NonLocalExitTarget` with exact LIFO cleanup (fixing silent no-op `Box` UAF,
//!   continuation pointer type confusion `SIGILL`, and LLVM verification ICEs).
//! - `0167`: Outer effect aborts (capturing OSDCU unwind, direct-passing unwind, and non-local
//!   handler exits) must abort any live unconsumed inner `builtin.Continuation` (`unconsumed_k_slot`)
//!   exact once so suspended-stack `MutexGuard`s / custom-allocator `Box`es / stacks never deadlock
//!   or leak, while resumed continuations complete normally.

mod common;

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu};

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
            "luna_soundness_w14_{tag}_{}_{id}",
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

#[test]
fn wave14_0164_match_early_exit_scrutinee_and_guard_drops() {
    let cache_holder = TempCase::new("shared_0164");
    let shared_cache = cache_holder.cache_dir();

    let src = r#"
use std.sync.Mutex;
use std.sync.MutexGuard;
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};
use std.mem.{Allocator, AllocErr, Box, DefaultAllocator, Layout, RawBlock};

static DROPS: AtomicU64 = static_atomic_u64(0u64);
static DEALLOCS: AtomicU64 = static_atomic_u64(0u64);

struct Tracked { id: i32 }
impl Drop for Tracked {
    fn drop(*self) {
        let _ = DROPS.fetch_add(1u64, AtomicOrdering.seq_cst);
    }
}

struct TrackAlloc {}
unsafe impl Allocator for TrackAlloc {
    spec fn alloc_state_view(*self) -> MemoryView {
        DEALLOCS'cell
    }
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.allocate(layout)
    }
    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.allocate_zeroed(layout)
    }
    unsafe fn deallocate(*self, block: RawBlock) {
        let _ = DEALLOCS.fetch_add(1u64, AtomicOrdering.seq_cst);
        unsafe { DefaultAllocator.default.deallocate(block); }
    }
    unsafe fn reallocate(*self, block: RawBlock, layout: Layout) -> !AllocErr RawBlock {
        unsafe { DefaultAllocator.default.reallocate(block, layout) }
    }
}

enum MyErr { Boom }

fn fail_now() -> !MyErr i32 {
    error MyErr.Boom
}

fn fail_bool() -> !MyErr bool {
    error MyErr.Boom
}

fn get_opt(m: *Mutex<i32>) -> ?MutexGuard<i32> {
    m.lock()
}

fn make_pair() -> Tuple<Tracked, Tracked> {
    (Tracked { id: 1 }, Tracked { id: 2 })
}

fn arm_ret_try_lock(m: *Mutex<i32>) -> i32 {
    m.try_lock() match {
        _! => { return 7; },
        error _ => 0,
    }
}

fn arm_ret_opt_some(m: *Mutex<i32>) -> i32 {
    get_opt(m) match {
        _? => { return 7; },
        null => 0,
    }
}

fn arm_ret_whole(m: *Mutex<i32>) -> i32 {
    m.lock() match {
        _ => { return 7; },
    }
}

fn arm_ret_tuple_wild(m: *Mutex<i32>) -> i32 {
    (m.lock(), 2) match {
        (_, b) => { return b; },
    }
}

fn arm_try_tuple_wild(m: *Mutex<i32>) -> !MyErr i32 {
    (m.lock(), 2) match {
        (_, b) => {
            let x = fail_now()!;
            b + x
        },
    }
}

fn arm_break_tuple_wild(m: *Mutex<i32>) -> i32 {
    var i: i32 = 0;
    while i < 3 {
        (m.lock(), 2) match {
            (_, _) => {
                i = i + 1;
                break;
            },
        };
    }
    i
}

fn arm_continue_whole(m: *Mutex<i32>) -> i32 {
    var i: i32 = 0;
    while i < 3 {
        i = i + 1;
        m.lock() match {
            _ => { continue; },
        };
    }
    i
}

fn arm_ret_custom_box(a: *TrackAlloc) -> i32 {
    Box<i32, .A = TrackAlloc, .allocator = a>.new(42) match {
        _! => { return 7; },
        error _ => 0,
    }
}

fn guard_ret_whole(m: *Mutex<i32>) -> i32 {
    m.lock() match {
        _ if (if true { return 7; } else { true }) => 1,
        _ => 2,
    }
}

fn guard_ret_tuple_wild(m: *Mutex<i32>) -> i32 {
    (m.lock(), 2) match {
        (_, b) if (if b == 2 { return 7; } else { true }) => 1,
        _ => 2,
    }
}

fn guard_try_tuple_wild(m: *Mutex<i32>) -> !MyErr i32 {
    (m.lock(), 2) match {
        (_, b) if fail_bool()! => b,
        _ => 0,
    }
}

fn guard_ret_pair() -> i32 {
    make_pair() match {
        (_, b) if (if b.id == 2 { return 7; } else { true }) => 1,
        _ => 2,
    }
}

fn guard_break_pair() -> i32 {
    var i: i32 = 0;
    while i < 2 {
        i = i + 1;
        let _ = make_pair() match {
            (_, b) if (if b.id == 2 { break; } else { true }) => 1,
            _ => 2,
        };
    }
    i
}

fn guard_continue_pair() -> i32 {
    var i: i32 = 0;
    while i < 2 {
        i = i + 1;
        let _ = make_pair() match {
            (_, b) if (if b.id == 2 { continue; } else { true }) => 1,
            _ => 2,
        };
    }
    i
}

fn guard_fallthrough_control() -> i32 {
    make_pair() match {
        (_, b) if b.id == 999 => 1,
        _ => 2,
    }
}

fn check_unlocked(m: *Mutex<i32>) -> bool {
    m.try_lock() match {
        _! => true,
        error _ => false,
    }
}

fn main() -> i32 {
    var m = Mutex<i32>.new(1);

    if arm_ret_try_lock(m.ref) != 7 or not check_unlocked(m.ref) { return 1; }
    if arm_ret_opt_some(m.ref) != 7 or not check_unlocked(m.ref) { return 2; }
    if arm_ret_whole(m.ref) != 7 or not check_unlocked(m.ref) { return 3; }
    if arm_ret_tuple_wild(m.ref) != 2 or not check_unlocked(m.ref) { return 4; }
    let tr = arm_try_tuple_wild(m.ref) match {
        _! => 0,
        error _ => 1,
    };
    if tr != 1 or not check_unlocked(m.ref) { return 5; }
    if arm_break_tuple_wild(m.ref) != 1 or not check_unlocked(m.ref) { return 6; }
    if arm_continue_whole(m.ref) != 3 or not check_unlocked(m.ref) { return 7; }

    let alloc = TrackAlloc {};
    if arm_ret_custom_box(alloc.ref) != 7 { return 8; }
    if DEALLOCS.load(AtomicOrdering.seq_cst) != 1u64 { return 9; }

    if guard_ret_whole(m.ref) != 7 or not check_unlocked(m.ref) { return 10; }
    if guard_ret_tuple_wild(m.ref) != 7 or not check_unlocked(m.ref) { return 11; }
    let gt = guard_try_tuple_wild(m.ref) match {
        _! => 0,
        error _ => 1,
    };
    if gt != 1 or not check_unlocked(m.ref) { return 12; }

    DROPS.store(0u64, AtomicOrdering.seq_cst);
    if guard_ret_pair() != 7 { return 13; }
    if DROPS.load(AtomicOrdering.seq_cst) != 2u64 { return 14; }

    DROPS.store(0u64, AtomicOrdering.seq_cst);
    if guard_break_pair() != 1 { return 15; }
    if DROPS.load(AtomicOrdering.seq_cst) != 2u64 { return 16; }

    DROPS.store(0u64, AtomicOrdering.seq_cst);
    if guard_continue_pair() != 2 { return 17; }
    if DROPS.load(AtomicOrdering.seq_cst) != 4u64 { return 18; }

    -- Guard failure falling through to second arm must drop exact once (2 Trackeds, not 4!).
    DROPS.store(0u64, AtomicOrdering.seq_cst);
    if guard_fallthrough_control() != 2 { return 19; }
    if DROPS.load(AtomicOrdering.seq_cst) != 2u64 { return 20; }

    42
}
"#;

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("0164", src, opt, &shared_cache);
        assert_eq!(code, 42, "0164 failed at {opt:?}: exit code {code}");
    }
}

#[test]
fn wave14_0165_direct_handler_arm_return_single_drop() {
    let cache_holder = TempCase::new("shared_0165");
    let shared_cache = cache_holder.cache_dir();

    let src = r#"
use std.sync.{Mutex, RwLock};
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Tracked { id: i32 }
impl Drop for Tracked {
    fn drop(*self) {
        let _ = DROPS.fetch_add(1u64, AtomicOrdering.seq_cst);
    }
}

effect ping() -> i32;

fn rwlock_read_return(rw: *RwLock<i32>) -> i32 {
    do {
        ping()#
    }# {
        ping() => {
            let r2 = rw.read();
            return r2.get();
        },
    }
}

fn single_tracked_return() -> i32 {
    do {
        ping()#
    }# {
        ping() => {
            let t = Tracked { id: 1 };
            return t.id;
        },
    }
}

fn nested_block_return(flag: bool) -> i32 {
    do {
        ping()#
    }# {
        ping() => {
            let t1 = Tracked { id: 1 };
            if flag {
                let t2 = Tracked { id: 2 };
                return t1.id + t2.id;
            }
            0
        },
    }
}

-- Combined 0164 + 0165: non-local `return` inside `match` on rvalue `Mutex` inside direct handler
-- arm must drop arm local `t` exact once AND drop synthetic `match` scrutinee `m.lock()` exact once!
fn combined_match_in_handler(m: *Mutex<i32>) -> i32 {
    do {
        ping()#
    }# {
        ping() => {
            let t = Tracked { id: 5 };
            m.try_lock() match {
                _! => { return t.id; },
                error _ => 0,
            }
        },
    }
}

fn main() -> i32 {
    -- Repro 1 (w40_65): RwLock exclusivity must be preserved!
    var rw = RwLock<i32>.new(42);
    let r1 = rw.read();
    let v = rwlock_read_return(rw.ref);
    if v != 42 { return 1; }
    let write_blocked = rw.try_write() match {
        w! => {
            w.as_ptr().* = 99;
            false
        },
        error _ => true,
    };
    if not write_blocked { return 2; }
    if r1.get() != 42 { return 3; }

    -- Repro 2 (w40_60): single arm local dropped exact once.
    DROPS.store(0u64, AtomicOrdering.seq_cst);
    if single_tracked_return() != 1 { return 4; }
    if DROPS.load(AtomicOrdering.seq_cst) != 1u64 { return 5; }

    -- Repro 3 (w40_64): nested block locals dropped exact once each.
    DROPS.store(0u64, AtomicOrdering.seq_cst);
    if nested_block_return(true) != 3 { return 6; }
    if DROPS.load(AtomicOrdering.seq_cst) != 2u64 { return 7; }

    -- Combined 0164 + 0165.
    var m = Mutex<i32>.new(10);
    DROPS.store(0u64, AtomicOrdering.seq_cst);
    if combined_match_in_handler(m.ref) != 5 { return 8; }
    if DROPS.load(AtomicOrdering.seq_cst) != 1u64 { return 9; }
    let unlocked = m.try_lock() match {
        _! => true,
        error _ => false,
    };
    if not unlocked { return 10; }

    42
}
"#;

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("0165", src, opt, &shared_cache);
        assert_eq!(code, 42, "0165 failed at {opt:?}: exit code {code}");
    }
}

#[test]
fn wave14_0166_nonlocal_break_continue_and_capturing_return() {
    let cache_holder = TempCase::new("shared_0166");
    let shared_cache = cache_holder.cache_dir();

    let src = r#"
use std.mem.Box;
use std.sync.Mutex;
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static READ_SUM: AtomicU64 = static_atomic_u64(0u64);
static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Tracked { id: i32 }
impl Drop for Tracked {
    fn drop(*self) {
        let _ = DROPS.fetch_add(1u64, AtomicOrdering.seq_cst);
    }
}

enum MyErr { Boom }
fn fail_now() -> !MyErr i32 {
    error MyErr.Boom
}

effect d_void() -> void;
effect d_i32() -> i32;
effect cap_i32(catch k: builtin.Continuation) -> i32;

fn eat_box(b: Box<i32>) {
    let v = b.get();
    let _ = READ_SUM.fetch_add(v.as(u64), AtomicOrdering.seq_cst);
}

-- Repro 1 (w41_10): direct handler `break` after moving `Box<i32>` must exit loop cleanly!
fn test_box_break() -> i32 {
    READ_SUM.store(0u64, AtomicOrdering.seq_cst);
    let b = Box<i32>.new(42);
    var i: i32 = 0;
    while i < 2 {
        i = i + 1;
        do {
            d_void()#;
        }# {
            d_void() => {
                eat_box(b);
                break;
            },
        };
        let _s1 = Box<i32>.new(88);
        let _s2 = Box<i32>.new(88);
    }
    READ_SUM.load(AtomicOrdering.seq_cst).as(i32)
}

-- Repro 2 (w41_1b): capturing handler returning pointer must NOT confuse continuation runtime!
fn cap_return_ptr(p: *i32) -> &p *i32 {
    let _ = do {
        cap_i32()#
    }# {
        cap_i32(k) => {
            let _ = k;
            return p;
        },
    };
    p
}

-- Repro 4a (w41_1): capturing handler returning i32 with arm local + suspended-stack Mutex + outer Mutex!
fn cap_return_i32(m_body: *Mutex<i32>) -> i32 {
    var m_outer = Mutex<i32>.new(10);
    let _ = do {
        let g_outer = m_outer.lock();
        let g_body = m_body.lock();
        let v = cap_i32()#;
        v + g_outer.as_ptr().* + g_body.as_ptr().*
    }# {
        cap_i32(k) => {
            let t = Tracked { id: 7 };
            let _ = k;
            return t.id + 35;
        },
    };
    0
}

-- Repro 4b (w41_1e): capturing handler `?`/`!` error propagation returning `!MyErr i32`!
fn cap_try_prop(m_body: *Mutex<i32>) -> !MyErr i32 {
    let _ = do {
        let g = m_body.lock();
        let v = cap_i32()#;
        v + g.as_ptr().*
    }# {
        cap_i32(k) => {
            let x = fail_now()!;
            let _ = k;
            x
        },
    };
    0
}

-- Repro 3a (w41_5b): direct handler `break` exits loop after 1 iteration.
fn test_direct_break() -> i32 {
    var n: i32 = 0;
    while n < 5 {
        n = n + 1;
        do {
            d_void()#;
        }# {
            d_void() => { break; },
        };
    }
    n
}

-- Repro 3b (w41_1g): capturing handler `break` exits loop after 1 iteration and aborts `k`.
fn test_capturing_break(m: *Mutex<i32>) -> i32 {
    var n: i32 = 0;
    while n < 5 {
        n = n + 1;
        let _ = do {
            let g = m.lock();
            let v = cap_i32()#;
            v + g.as_ptr().*
        }# {
            cap_i32(k) => {
                let _ = k;
                break;
            },
        };
    }
    n
}

-- Repro 3c (w41_5c): direct handler `continue` skips post-handle code on every iteration.
fn test_direct_continue() -> i32 {
    var i: i32 = 0;
    var acc: i32 = 0;
    while i < 3 {
        i = i + 1;
        acc = acc + 1;
        do {
            d_void()#;
        }# {
            d_void() => { continue; },
        };
        acc = acc + 10;
    }
    acc
}

-- Repro 4c (w41_5): non-void direct effect `break` must NOT return undef/continue body, and must
-- unwind body locals (including `MutexGuard`) cleanly!
fn test_nonvoid_direct_break(m: *Mutex<i32>) -> i32 {
    var acc: i32 = 0;
    while acc < 5 {
        var m_loop = Mutex<i32>.new(1);
        let _ = do {
            let g_ext = m.lock();
            let g_loop = m_loop.lock();
            let v = d_i32()#;
            acc = acc + 100 + v + g_ext.as_ptr().* + g_loop.as_ptr().*;
            0
        }# {
            d_i32() => {
                acc = acc + 1;
                break;
            },
        };
    }
    acc
}

-- Capturing computation body non-local `return` & `break`!
fn test_cap_body_return(m: *Mutex<i32>, early: bool) -> i32 {
    let _ = do {
        let g = m.lock();
        if early {
            return g.as_ptr().* + 32;
        }
        cap_i32()# + g.as_ptr().*
    }# {
        cap_i32(k) => {
            let _ = k;
            0
        },
    };
    0
}

fn test_cap_body_break(m: *Mutex<i32>, early: bool) -> i32 {
    var n: i32 = 0;
    while n < 5 {
        n = n + 1;
        let _ = do {
            let g = m.lock();
            if early {
                let _ = g.as_ptr().*;
                break;
            }
            cap_i32()# + g.as_ptr().*
        }# {
            cap_i32(k) => {
                let _ = k;
                0
            },
        };
    }
    n
}

fn check_unlocked(m: *Mutex<i32>) -> bool {
    m.try_lock() match {
        _! => true,
        error _ => false,
    }
}

fn main() -> i32 {
    if test_box_break() != 42 { return 1; }

    var x: i32 = 42;
    let q = cap_return_ptr(x.ref);
    if q.* != 42 { return 2; }

    var m = Mutex<i32>.new(10);
    DROPS.store(0u64, AtomicOrdering.seq_cst);
    if cap_return_i32(m.ref) != 42 { return 3; }
    if DROPS.load(AtomicOrdering.seq_cst) != 1u64 { return 4; }
    if not check_unlocked(m.ref) { return 5; }

    let tp = cap_try_prop(m.ref) match {
        _! => 0,
        error _ => 1,
    };
    if tp != 1 or not check_unlocked(m.ref) { return 6; }

    if test_direct_break() != 1 { return 7; }
    if test_capturing_break(m.ref) != 1 or not check_unlocked(m.ref) { return 8; }
    if test_direct_continue() != 3 { return 9; }
    if test_nonvoid_direct_break(m.ref) != 1 or not check_unlocked(m.ref) { return 10; }
    if test_cap_body_return(m.ref, true) != 42 or not check_unlocked(m.ref) { return 11; }
    if test_cap_body_break(m.ref, true) != 1 or not check_unlocked(m.ref) { return 12; }

    42
}
"#;

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("0166", src, opt, &shared_cache);
        assert_eq!(code, 42, "0166 failed at {opt:?}: exit code {code}");
    }
}

#[test]
fn wave14_0167_outer_effect_abort_aborts_inner_continuation() {
    let cache_holder = TempCase::new("shared_0167");
    let shared_cache = cache_holder.cache_dir();

    let src = r#"
use std.sync.Mutex;
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};
use std.mem.{Allocator, AllocErr, Box, DefaultAllocator, Layout, RawBlock};

static DROPS: AtomicU64 = static_atomic_u64(0u64);
static DEALLOCS: AtomicU64 = static_atomic_u64(0u64);

struct Tracked { id: i32 }
impl Drop for Tracked {
    fn drop(*self) {
        let _ = DROPS.fetch_add(1u64, AtomicOrdering.seq_cst);
    }
}

struct TrackAlloc {}
unsafe impl Allocator for TrackAlloc {
    spec fn alloc_state_view(*self) -> MemoryView {
        DEALLOCS'cell
    }
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.allocate(layout)
    }
    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.allocate_zeroed(layout)
    }
    unsafe fn deallocate(*self, block: RawBlock) {
        let _ = DEALLOCS.fetch_add(1u64, AtomicOrdering.seq_cst);
        unsafe { DefaultAllocator.default.deallocate(block); }
    }
    unsafe fn reallocate(*self, block: RawBlock, layout: Layout) -> !AllocErr RawBlock {
        unsafe { DefaultAllocator.default.reallocate(block, layout) }
    }
}

effect inner_eff(catch k: builtin.Continuation) -> i32;
effect outer_bail(catch k: builtin.Continuation) -> i32;
effect outer_direct() -> i32;

-- Repro 1 (w42_35b): two-effect capturing abort unwinds inner `k` via OSDCU DropFrame.
fn two_effect_cap_abort(m1: *Mutex<i32>) -> i32 {
    do {
        do {
            let g1 = m1.lock();
            let v = inner_eff()#;
            v + g1.as_ptr().*
        }# {
            inner_eff(k) => {
                let t_arm = Tracked { id: 1 };
                let x = outer_bail()#;
                let _ = k;
                x + t_arm.id
            },
        }
    }# {
        outer_bail(k) => {
            let _ = k;
            40
        },
    }
}

-- Repro 2 (w42_35c): outer direct-passing non-local `return` aborts inner `k` via emit_abort_unwind.
fn outer_direct_abort(m1: *Mutex<i32>) -> i32 {
    do {
        do {
            let g1 = m1.lock();
            let v = inner_eff()#;
            v + g1.as_ptr().*
        }# {
            inner_eff(k) => {
                let t_arm = Tracked { id: 2 };
                let x = outer_direct()#;
                let _ = k;
                x + t_arm.id
            },
        }
    }# {
        outer_direct() => { return 40; },
    }
}

-- Direct handler nested INSIDE capturing handler arm doing non-local `return`: must abort `k`
-- AND drop outer function local `t_outer` exact once!
fn nested_direct_in_cap_arm_return(m1: *Mutex<i32>) -> i32 {
    let t_outer = Tracked { id: 3 };
    let _ = do {
        let g1 = m1.lock();
        let v = inner_eff()#;
        v + g1.as_ptr().*
    }# {
        inner_eff(k) => {
            let t_arm = Tracked { id: 4 };
            let r = do {
                outer_direct()#
            }# {
                outer_direct() => { return 41; },
            };
            let _ = k;
            r + t_arm.id
        },
    };
    t_outer.id
}

-- Repro 3 (w42_35): shadowed capturing effect abort drops both `m2` (arm local) and `m1` (in `k`).
fn shadowed_cap_abort(m1: *Mutex<i32>, m2: *Mutex<i32>) -> i32 {
    do {
        do {
            let g1 = m1.lock();
            let v = inner_eff()#;
            v + g1.as_ptr().*
        }# {
            inner_eff(k) => {
                let g2 = m2.lock();
                let x = inner_eff()#;
                let _ = k;
                x + g2.as_ptr().*
            },
        }
    }# {
        inner_eff(k) => {
            let _ = k;
            40
        },
    }
}

-- Repro 4 (w42_35e): custom-allocator `Box` inside `k` is deallocated on outer capturing abort.
fn box_in_k_abort(a: *TrackAlloc) -> i32 {
    do {
        do {
            let b = Box<i32, .A = TrackAlloc, .allocator = a>.new(99) match {
                v! => v,
                error _ => { return 0; },
            };
            let v = inner_eff()#;
            v + b.get()
        }# {
            inner_eff(k) => {
                let x = outer_bail()#;
                let _ = k;
                x
            },
        }
    }# {
        outer_bail(k) => {
            let _ = k;
            40
        },
    }
}

-- Control: normal resume of `k` completes normally without aborting `k`!
fn normal_resume_control(m1: *Mutex<i32>) -> i32 {
    do {
        do {
            let g1 = m1.lock();
            let v = inner_eff()#;
            v + g1.as_ptr().*
        }# {
            inner_eff(k) => {
                let x = outer_bail()#;
                resume x;
            },
        }
    }# {
        outer_bail(k) => {
            resume 32;
        },
    }
}

fn check_unlocked(m: *Mutex<i32>) -> bool {
    m.try_lock() match {
        _! => true,
        error _ => false,
    }
}

fn main() -> i32 {
    var m1 = Mutex<i32>.new(10);
    var m2 = Mutex<i32>.new(20);

    -- Repro 1 (w42_35b)
    DROPS.store(0u64, AtomicOrdering.seq_cst);
    if two_effect_cap_abort(m1.ref) != 40 { return 1; }
    if not check_unlocked(m1.ref) { return 2; }
    if DROPS.load(AtomicOrdering.seq_cst) != 1u64 { return 3; }

    -- Repro 2 (w42_35c)
    DROPS.store(0u64, AtomicOrdering.seq_cst);
    if outer_direct_abort(m1.ref) != 40 { return 4; }
    if not check_unlocked(m1.ref) { return 5; }
    if DROPS.load(AtomicOrdering.seq_cst) != 1u64 { return 6; }

    -- Nested direct handler inside capturing arm doing return
    DROPS.store(0u64, AtomicOrdering.seq_cst);
    if nested_direct_in_cap_arm_return(m1.ref) != 41 { return 7; }
    if not check_unlocked(m1.ref) { return 8; }
    if DROPS.load(AtomicOrdering.seq_cst) != 2u64 { return 9; }

    -- Repro 3 (w42_35)
    if shadowed_cap_abort(m1.ref, m2.ref) != 40 { return 10; }
    if not check_unlocked(m1.ref) { return 11; }
    if not check_unlocked(m2.ref) { return 12; }

    -- Repro 4 (w42_35e)
    let alloc = TrackAlloc {};
    DEALLOCS.store(0u64, AtomicOrdering.seq_cst);
    if box_in_k_abort(alloc.ref) != 40 { return 13; }
    if DEALLOCS.load(AtomicOrdering.seq_cst) != 1u64 { return 14; }

    -- Normal resume control
    if normal_resume_control(m1.ref) != 42 { return 15; }
    if not check_unlocked(m1.ref) { return 16; }

    42
}
"#;

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("0167", src, opt, &shared_cache);
        assert_eq!(code, 42, "0167 failed at {opt:?}: exit code {code}");
    }
}

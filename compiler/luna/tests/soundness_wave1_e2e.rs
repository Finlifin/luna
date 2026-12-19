//! Wave 1 Soundness E2E Regression Suite (`issues/0060`, `issues/0061`):
//! - `0060`: `dyn Trait` and `%c dyn Trait` vtable thunks & `DynCall` sites faithfully
//!   thread `^attrs.effects.direct_passing` evidence pointers and Zero-TLS OSDCU `exec_ctx`
//!   at both `-O0` and `-O2` without devirtualization masking.
//! - `0061`: Owned non-escaping `x.dyn(Trait)` runs `Drop.drop` exactly once at scope exit
//!   (and for temporary rvalue `x.dyn(Trait).method()`), while borrowed `x.ref.dyn(Trait)`
//!   gets a null vtable drop slot (0 drops inside `DropTraitObject`, 1 drop at owner exit),
//!   with distinct vtables when the same concrete type is used both owned and borrowed.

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
            "luna_soundness_w1_{tag}_{}_{id}",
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

fn build_and_run_exit_code(tag: &str, src: &str, opt_level: OptimizationLevel) -> i32 {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", src);
    let exe = case.root.join("prog");
    let cache = case.cache_dir();
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        &cache,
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

fn assert_check_rejects(tag: &str, src: &str) {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", src);
    let cache = case.cache_dir();
    let report = check_path_fcu(&entry, &sysroot_dir(), &cache, 2)
        .unwrap_or_else(|e| panic!("[{tag}] check_path_fcu failed unexpectedly: {e}"));
    assert!(
        report.error_count > 0,
        "[{tag}] expected compile-time rejection, but check succeeded with 0 errors!\nsource:\n{src}"
    );
}

#[test]
fn issue_0060_dyn_trait_direct_passing_effect_o0_and_o2() {
    let src = r#"
^attrs.effects.direct_passing
effect get_bias() -> i32;

trait Worker {
    fn work(*self, v: i32) -> #get_bias i32;
}

struct Adder {
    k: i32,
}

impl Worker for Adder {
    fn work(*self, v: i32) -> #get_bias i32 {
        get_bias()# + self.k.* + v
    }
}

struct Scaler {
    factor: i32,
}

impl Worker for Scaler {
    fn work(*self, v: i32) -> #get_bias i32 {
        get_bias()# + self.factor.* * v
    }
}

struct PureWorker {
    fixed: i32,
}

impl Worker for PureWorker {
    fn work(*self, v: i32) -> #get_bias i32 {
        self.fixed.* + v
    }
}

fn call_dyn(w: *dyn Worker, v: i32) -> #get_bias i32 {
    w.work(v)#
}

fn run_step(sel: i32, a: *Adder, s: *Scaler, p: *PureWorker, v: i32) -> #get_bias i32 {
    if sel == 0i32 {
        call_dyn(a.dyn(Worker), v)#
    } else if sel == 1i32 {
        call_dyn(s.dyn(Worker), v)#
    } else {
        call_dyn(p.dyn(Worker), v)#
    }
}

pub fn main() -> i32 {
    let a = Adder { k: 10i32 };
    let s = Scaler { factor: 3i32 };
    let p = PureWorker { fixed: 100i32 };
    let r = do {
        var acc: i32 = 0i32;
        var i: i32 = 0i32;
        while i < 3i32 {
            acc = acc + run_step(i, a.ref, s.ref, p.ref, 5i32)#;
            i = i + 1i32;
        }
        acc
    }# {
        get_bias() => 27i32,
    };
    -- step 0: 27 + 10 + 5 = 42
    -- step 1: 27 + 3 * 5  = 42
    -- step 2: 100 + 5     = 105
    -- total = 189
    if r == 189i32 { 0i32 } else { r }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("0060_direct_passing", src, opt);
        assert_eq!(code, 0, "0060 direct_passing dyn Trait failed at {opt:?}");
    }
}

#[test]
fn issue_0060_dyn_trait_resumable_osdc_effect_o0_and_o2() {
    let src = r#"
effect add_bias(x: i32) -> i32;

trait Worker {
    fn work(*self, v: i32) -> #add_bias i32;
}

struct Adder {
    k: i32,
}

impl Worker for Adder {
    fn work(*self, v: i32) -> #add_bias i32 {
        add_bias(self.k.* + v)#
    }
}

struct Doubler {
    k: i32,
}

impl Worker for Doubler {
    fn work(*self, v: i32) -> #add_bias i32 {
        let first = add_bias(self.k.*)#;
        add_bias(first + v)#
    }
}

fn call_dyn(w: *dyn Worker, v: i32) -> #add_bias i32 {
    w.work(v)#
}

fn dispatch(flag: i32, a: *Adder, d: *Doubler, v: i32) -> #add_bias i32 {
    if flag == 0i32 {
        call_dyn(a.dyn(Worker), v)#
    } else {
        call_dyn(d.dyn(Worker), v)#
    }
}

pub fn main() -> i32 {
    let a = Adder { k: 10i32 };
    let d = Doubler { k: 4i32 };
    let r = do {
        let r1 = dispatch(0i32, a.ref, d.ref, 5i32)#;
        let r2 = dispatch(1i32, a.ref, d.ref, 6i32)#;
        r1 + r2
    }# {
        add_bias(x) => resume(x + 27i32),
    };
    -- r1 = (10 + 5) + 27 = 42
    -- r2 = ((4 + 27) + 6) + 27 = 64
    -- total = 106
    if r == 106i32 { 0i32 } else { r }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("0060_osdc_resumable", src, opt);
        assert_eq!(code, 0, "0060 resumable OSDCU dyn Trait failed at {opt:?}");
    }
}

#[test]
fn issue_0060_contextual_dyn_trait_with_effects_o0_and_o2() {
    let src = r#"
^attrs.effects.direct_passing
effect dp_bias() -> i32;

effect osdc_bias(x: i32) -> i32;

trait CtxWorker {
    fn run_dp(*self, v: i32) -> #dp_bias i32;
    fn run_osdc(*self, v: i32) -> #osdc_bias i32;
}

struct Cal {
    offset: i32,
}

struct Sensor
where quote cal: lift *Cal
{
    base: i32,
}

impl CtxWorker for Sensor<cal>
where quote cal: lift *Cal
{
    fn run_dp(*self, v: i32) -> #dp_bias i32 {
        dp_bias()# + self.base.* + cal.offset.* + v
    }

    fn run_osdc(*self, v: i32) -> #osdc_bias i32 {
        osdc_bias(self.base.* + cal.offset.* + v)#
    }
}

fn call_ctx_dp(w: %c *dyn CtxWorker, v: i32) -> #dp_bias i32
where c: Type.vars.Closure
{
    w.run_dp(v)#
}

fn call_ctx_osdc(w: %c *dyn CtxWorker, v: i32) -> #osdc_bias i32
where c: Type.vars.Closure
{
    w.run_osdc(v)#
}

pub fn main() -> i32 {
    let c = Cal { offset: 8i32 };
    let s = Sensor<c.ref> { base: 10i32 };
    let a = do {
        call_ctx_dp(s.ref.dyn(CtxWorker), 4i32)#
    }# {
        dp_bias() => 20i32,
    };
    let b = do {
        call_ctx_osdc(s.ref.dyn(CtxWorker), 5i32)#
    }# {
        osdc_bias(x) => resume(x + 19i32),
    };
    -- a = 20 + 10 + 8 + 4 = 42
    -- b = (10 + 8 + 5) + 19 = 42
    if a == 42i32 and b == 42i32 { 0i32 } else { 1i32 }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("0060_contextual_effects", src, opt);
        assert_eq!(
            code, 0,
            "0060 contextual %c dyn Trait effects failed at {opt:?}"
        );
    }
}

#[test]
fn issue_0061_dyn_trait_owned_vs_borrowed_drop_semantics_o0_and_o2() {
    let src = r#"
struct Counter {
    drops: i32,
}

struct Tracked {
    c: *Counter,
    id: i32,
}

impl Drop for Tracked {
    fn drop(*self) -> () {
        self.c.*.drops.* = self.c.*.drops.* + 1i32;
    }
}

trait Ping {
    fn id(*self) -> i32;
}

impl Ping for Tracked {
    fn id(*self) -> i32 = self.id.*;
}

fn take_dyn(p: dyn Ping) -> i32 {
    p.id()
}

pub fn main() -> i32 {
    -- Case 1: owned `t.dyn(Ping)` passed to callee must drop exactly once.
    var c1 = Counter { drops: 0i32 };
    var v1: i32 = 0i32;
    do {
        let t = Tracked { c: c1.ref, id: 7i32 };
        v1 = take_dyn(t.dyn(Ping));
    };
    if v1 != 7i32 or c1.drops != 1i32 {
        return 10i32 + c1.drops;
    }

    -- Case 2: borrowed `t.ref.dyn(Ping)` must NOT be dropped by `take_dyn`
    -- (0 drops inside callee, 1 drop at caller scope exit).
    var c2 = Counter { drops: 0i32 };
    var mid_drops: i32 = -1i32;
    do {
        let t = Tracked { c: c2.ref, id: 9i32 };
        let r = take_dyn(t.ref.dyn(Ping));
        mid_drops = c2.drops;
        if r != 9i32 {
            return 20i32;
        }
    };
    if mid_drops != 0i32 or c2.drops != 1i32 {
        return 30i32 + c2.drops;
    }

    -- Case 3: mixed borrowed + owned for the SAME concrete type in the same function
    -- (verifies `owns_payload` separates the two vtables).
    var c3 = Counter { drops: 0i32 };
    var c3_after_borrow: i32 = -1i32;
    do {
        let a = Tracked { c: c3.ref, id: 1i32 };
        let b = Tracked { c: c3.ref, id: 2i32 };
        let _ = take_dyn(a.ref.dyn(Ping));
        c3_after_borrow = c3.drops;
        let _ = take_dyn(b.dyn(Ping));
        if c3.drops != 1i32 {
            return 40i32 + c3.drops;
        }
    };
    if c3_after_borrow != 0i32 or c3.drops != 2i32 {
        return 50i32 + c3.drops;
    }

    -- Case 4: local `let d = t.dyn(Ping)` supports repeated `*self` calls and drops once.
    var c4 = Counter { drops: 0i32 };
    var v4: i32 = 0i32;
    do {
        let t = Tracked { c: c4.ref, id: 11i32 };
        let d = t.dyn(Ping);
        v4 = d.id() + d.id();
    };
    if v4 != 22i32 or c4.drops != 1i32 {
        return 60i32 + c4.drops;
    }

    -- Case 5: rvalue temporary `t.dyn(Ping).id()` drops once; `t.ref.dyn(Ping).id()` drops 0 in call.
    var c5 = Counter { drops: 0i32 };
    var c5_mid: i32 = -1i32;
    var x5: i32 = 0i32;
    var y5: i32 = 0i32;
    do {
        let a = Tracked { c: c5.ref, id: 3i32 };
        let b = Tracked { c: c5.ref, id: 4i32 };
        x5 = a.ref.dyn(Ping).id();
        c5_mid = c5.drops;
        y5 = b.dyn(Ping).id();
    };
    if x5 != 3i32 or y5 != 4i32 or c5_mid != 0i32 or c5.drops != 2i32 {
        return 80i32 + c5.drops;
    }

    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("0061_dyn_drop", src, opt);
        assert_eq!(
            code, 0,
            "0061 owned vs borrowed dyn Trait drop failed at {opt:?}"
        );
    }
}

#[test]
fn issue_0063_slice_is_neither_send_nor_sync() {
    // 1. Repro from issues/0063: Copy + safe-mutable `Slice<i32>` must NOT be `Send`
    //    (cannot be moved into `std.sync.thread.spawn`).
    let send_repro = r#"
use std.collections.Vec;
use std.collections.Slice;
use std.sync.thread;

fn spawn_race() -> i32 {
    var v = Vec<i32>.new();
    v.push(1i32);
    v.push(2i32);
    let s: Slice<i32> = v.as_slice();
    let s2: Slice<i32> = s;
    let h = thread.spawn(|| -> i32 {
        s.fill(42i32);
        0i32
    })! {
        _ => return 1i32,
    };
    s2.fill(77i32);
    let _ = h.join();
    0i32
}

pub fn main() -> i32 {
    spawn_race()
}
"#;
    assert_check_rejects("0063_slice_send_reject", send_repro);

    // 2. `Slice<i32>` must NOT satisfy `std.sync.Sync` either.
    let sync_repro = r#"
use std.collections.Vec;
use std.collections.Slice;
use std.sync.Sync;

fn require_sync(x: T) -> i32
where T :- Sync
{
    let _ = x;
    0i32
}

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(1i32);
    require_sync(v.as_slice())
}
"#;
    assert_check_rejects("0063_slice_sync_reject", sync_repro);
}

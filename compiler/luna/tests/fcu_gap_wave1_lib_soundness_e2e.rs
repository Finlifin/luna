//! End-to-end soundness and API paradigm tests for Wave 1A (`std-conc`):
//! - `SND-09-01`: Allocator-parameterized containers require `A :- Allocator + Sync` for `Send`
//! - `SND-09-02` & `GAP-09-14`: `thread.spawn` enforces `Send`, safe `spawn_with`, and futex-backed `park`/`unpark`/`park_timeout`
//! - `SND-09-03`: `Arc` safe read-only `ArcRef` / `get_mut` and `unsafe`-gated `as_ptr` / `with_ref`
//! - `SND-08-01`: `Slice.space_apply` out-of-bounds aborts cleanly (no `assumes false` UB)
//! - `SND-08-02`: `ByteWriter.write_raw_bytes` overflow aborts cleanly (no silent `null => src` fallback)
//! - `GAP-09-07`: `std.fmt.comptime_format` `{format: .debug}` (`ComptimeDebug`) and `!DecideAllocErr` zero-`AllocErr` paradigm

mod common;

use common::shared_cache_dir;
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
}

impl TempCaseDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "luna-fcu-gap-w1-lib-sound-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempCaseDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn check_case(dir: &Path, name: &str, src: &str) -> (usize, String) {
    let path = dir.join(format!("{name}.fl"));
    fs::write(&path, src).unwrap();
    match check_path_fcu(&path, &sysroot_dir(), shared_cache_dir(), 2) {
        Ok(rep) => (rep.error_count, rep.diagnostics.join("\n")),
        Err(err) => (1, err),
    }
}

fn build_and_run_output(dir: &Path, name: &str, src: &str, opt_level: OptimizationLevel) -> Output {
    let path = dir.join(format!("{name}.fl"));
    let bin = dir.join(format!("{name}_bin"));
    fs::write(&path, src).unwrap();
    build_path_fcu(
        &path,
        &sysroot_dir(),
        shared_cache_dir(),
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
        .current_dir(dir)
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

fn assert_aborted_nonzero(out: &Output, ctx: &str) {
    assert!(
        !out.status.success(),
        "{ctx}: expected non-zero / signal abort, but exited cleanly with {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

#[test]
fn snd_09_01_allocator_containers_require_sync_allocator_for_send() {
    let dir = TempCaseDir::new("snd0901");

    // Helper preamble defining a `Send`-only (non-`Sync`) static allocator so
    // the type term uses `RuntimeGlobal` (note: local runtime `Hole` subjects
    // hit a separate compiler bug in `fcu_elab/src/exprs.rs:20289,27557`).
    let non_sync_alloc_preamble = r#"
use std.mem.{AllocErr, Allocator, Layout, RawBlock};
use std.sync.Send;

struct NonSyncAlloc {}

unsafe impl Send for NonSyncAlloc {}

unsafe impl Allocator for NonSyncAlloc {
    fn allocate(*self, _layout: Layout) -> !AllocErr RawBlock {
        error AllocErr.OutOfMemory
    }

    fn allocate_zeroed(*self, _layout: Layout) -> !AllocErr RawBlock {
        error AllocErr.OutOfMemory
    }

    unsafe fn deallocate(*self, _block: RawBlock) {}

    unsafe fn reallocate(*self, _block: RawBlock, _new_layout: Layout) -> !AllocErr RawBlock {
        error AllocErr.OutOfMemory
    }
}

static NON_SYNC_ALLOC: NonSyncAlloc = NonSyncAlloc {};

fn require_send(v: T) where T :- Send {
    let _ = v;
}
"#;

    // Negative 1: Vec backed by Send-only (non-Sync) allocator must NOT be Send.
    let neg_vec = format!(
        r#"{non_sync_alloc_preamble}
use std.collections.Vec;

pub fn main() -> i32 {{
    let v = Vec<i32, .A = NonSyncAlloc, .allocator = NON_SYNC_ALLOC.ref>.new();
    require_send(v);
    0
}}
"#
    );
    let (errs, _) = check_case(dir.path(), "neg_vec_nonsync_send", &neg_vec);
    assert!(
        errs > 0,
        "SND-09-01: Vec<i32, NonSyncAlloc> must NOT satisfy Send, got 0 errors"
    );

    // Negative 2: Box backed by Send-only (non-Sync) allocator must NOT be Send.
    let neg_box = format!(
        r#"{non_sync_alloc_preamble}
use std.mem.Box;

pub fn main() -> i32 {{
    let b = Box<i32, .A = NonSyncAlloc, .allocator = NON_SYNC_ALLOC.ref>.new(7)! {{
        _ => return 1,
    }};
    require_send(b);
    0
}}
"#
    );
    let (errs, _) = check_case(dir.path(), "neg_box_nonsync_send", &neg_box);
    assert!(
        errs > 0,
        "SND-09-01: Box<i32, NonSyncAlloc> must NOT satisfy Send, got 0 errors"
    );

    // Negative 3: String backed by Send-only (non-Sync) allocator must NOT be Send.
    let neg_str = format!(
        r#"{non_sync_alloc_preamble}
use std.string.String;

pub fn main() -> i32 {{
    let s = String<.A = NonSyncAlloc, .allocator = NON_SYNC_ALLOC.ref>.new();
    require_send(s);
    0
}}
"#
    );
    let (errs, _) = check_case(dir.path(), "neg_str_nonsync_send", &neg_str);
    assert!(
        errs > 0,
        "SND-09-01: String<NonSyncAlloc> must NOT satisfy Send, got 0 errors"
    );

    // Negative 4: FixedBufferAllocator itself must NOT satisfy Sync.
    let neg_fba_sync = r#"
use std.mem.{FixedBufferAllocator, Layout, RawBlock};
use std.sync.Sync;

fn require_sync(v: *T) where T :- Sync {
    let _ = v;
}

pub fn main() -> i32 {
    var backing = Array<u64, 32>.from_repeat(0u64);
    let layout = Layout.new(256, 8).unwrap();
    let block = unsafe { RawBlock.from_raw_parts(backing.as_ptr().addr(), layout) };
    var fba = unsafe { FixedBufferAllocator.from_raw_block(block) };
    require_sync(fba.ref);
    0
}
"#;
    let (errs, _) = check_case(dir.path(), "neg_fba_sync", neg_fba_sync);
    assert!(
        errs > 0,
        "SND-09-01: FixedBufferAllocator must NOT satisfy Sync, got 0 errors"
    );

    // Positive: DefaultAllocator (SystemAllocator) implements Sync, so containers with it are Send.
    let pos = r#"
use std.collections.Vec;
use std.mem.{Box, DefaultAllocator, SystemAllocator};
use std.string.String;
use std.sync.{Send, Sync};

fn require_send(v: T) where T :- Send {
    let _ = v;
}

fn require_sync(v: *T) where T :- Sync {
    let _ = v;
}

pub fn main() -> i32 {
    let sys = SystemAllocator {};
    require_sync(sys.ref);
    require_sync(DefaultAllocator.default);
    var v = Vec<i32>.new();
    v.push(11);
    require_send(v);
    let b = Box<i32>.new(22);
    require_send(b);
    let s = String.from_str("ok");
    require_send(s);
    0
}
"#;
    let out = build_and_run_output(
        dir.path(),
        "pos_default_alloc_send",
        pos,
        OptimizationLevel::O2,
    );
    assert_exit_zero(&out, "pos_default_alloc_send");
}

#[test]
fn snd_09_02_thread_spawn_send_enforcement_and_futex_park_unpark() {
    let dir = TempCaseDir::new("snd0902");

    // Negative 1: thread.spawn rejects capturing a non-Send Rc<i32>.
    let neg_spawn_rc = r#"
use std.mem.Rc;
use std.sync.thread;

pub fn main() -> i32 {
    let rc = Rc<i32>.new(5);
    let h = thread.spawn(|| -> i32 {
        rc.get()
    })! {
        _ => return 1,
    };
    let _ = h.join();
    0
}
"#;
    let (errs, _) = check_case(dir.path(), "neg_spawn_rc", neg_spawn_rc);
    assert!(
        errs > 0,
        "SND-09-02: thread.spawn capturing Rc<i32> must be rejected at compile time"
    );

    // Negative 2: thread.spawn_with rejects non-Send Rc<i32> argument.
    let neg_spawn_with_rc = r#"
use std.mem.Rc;
use std.sync.thread;

fn worker(r: Rc<i32>) -> i32 {
    r.get()
}

pub fn main() -> i32 {
    let rc = Rc<i32>.new(5);
    let h = thread.spawn_with(rc, worker)! {
        _ => return 1,
    };
    let _ = h.join();
    0
}
"#;
    let (errs, _) = check_case(dir.path(), "neg_spawn_with_rc", neg_spawn_with_rc);
    assert!(
        errs > 0,
        "SND-09-02: thread.spawn_with with non-Send Rc<i32> must be rejected at compile time"
    );

    // Positive: captureless spawn, safe spawn_with(Arc<AtomicUsize>), and real futex park/unpark + park_timeout!
    let pos = r#"
use std.mem.Arc;
use std.sync.atomics.{AtomicOrdering, AtomicUsize};
use std.sync.thread;
use std.time.Duration;

fn abort() -> NoReturn {
    builtin.control.runtime_abort()
}

struct WakeTask {
    peer: thread.Thread,
    flag: Arc<AtomicUsize>,
}

unsafe impl std.sync.Send for WakeTask {}

fn waker_entry(task: WakeTask) -> i32 {
    thread.sleep(Duration.from_millis(10u64));
    unsafe { task.flag.as_ptr() }.store(1usize, AtomicOrdering.release);
    task.peer.unpark();
    7
}

fn child_park_entry(flag: Arc<AtomicUsize>) -> i32 {
    -- Child parks until parent calls `handle.thread().unpark()`.
    while unsafe { flag.as_ptr() }.load(AtomicOrdering.acquire) == 0usize {
        thread.park();
    }
    9
}

pub fn main() -> i32 {
    -- 1. Captureless thread.spawn satisfies `fn() -> i64 :- Send`.
    let h0 = thread.spawn(|| -> i64 { 42i64 })! { _ => abort() };
    let v0 = h0.join()! { _ => abort() };
    if v0 != 42i64 {
        return 1;
    }

    -- 2. Pre-unpark token on current thread is consumed immediately by park().
    let me = thread.current();
    me.unpark();
    thread.park();

    -- 3. Cross-thread park() woken by worker calling main_thread.unpark().
    let flag1 = Arc<AtomicUsize>.new(AtomicUsize.new(0usize));
    let task = WakeTask { peer: thread.current(), flag: flag1.clone() };
    let h1 = thread.spawn_with(task, waker_entry)! { _ => abort() };
    while unsafe { flag1.as_ptr() }.load(AtomicOrdering.acquire) == 0usize {
        thread.park();
    }
    let v1 = h1.join()! { _ => abort() };
    if v1 != 7 {
        return 2;
    }

    -- 4. Parent unparks spawned child via `handle.thread().unpark()`.
    let flag2 = Arc<AtomicUsize>.new(AtomicUsize.new(0usize));
    let h2 = thread.spawn_with(flag2.clone(), child_park_entry)! { _ => abort() };
    thread.sleep(Duration.from_millis(10u64));
    unsafe { flag2.as_ptr() }.store(1usize, AtomicOrdering.release);
    h2.thread().unpark();
    let v2 = h2.join()! { _ => abort() };
    if v2 != 9 {
        return 3;
    }

    -- 5. park_timeout returns after timeout without deadlock.
    thread.park_timeout(Duration.from_millis(5u64));

    0
}
"#;
    let out = build_and_run_output(
        dir.path(),
        "pos_spawn_and_park_unpark",
        pos,
        OptimizationLevel::O2,
    );
    assert_exit_zero(&out, "pos_spawn_and_park_unpark");
}

#[test]
fn snd_09_03_arc_blocks_safe_mutable_ptr_escape_and_provides_safe_views() {
    let dir = TempCaseDir::new("snd0903");

    // Negative 1: safe code calling Arc.as_ptr() must be rejected.
    let neg_as_ptr = r#"
use std.mem.Arc;

pub fn main() -> i32 {
    let a = Arc<i32>.new(10);
    let p = a.as_ptr();
    p.* = 20;
    0
}
"#;
    let (errs, _) = check_case(dir.path(), "neg_arc_as_ptr_safe", neg_as_ptr);
    assert!(
        errs > 0,
        "SND-09-03: calling Arc.as_ptr() in safe code must fail to compile"
    );

    // Negative 2: safe code calling Arc.with_ref() must be rejected.
    let neg_with_ref = r#"
use std.mem.Arc;

pub fn main() -> i32 {
    let a = Arc<i32>.new(10);
    let v = a.with_ref(|p: *i32| -> i32 {
        p.* = 99;
        p.*
    });
    v
}
"#;
    let (errs, _) = check_case(dir.path(), "neg_arc_with_ref_safe", neg_with_ref);
    assert!(
        errs > 0,
        "SND-09-03: calling Arc.with_ref() in safe code must fail to compile"
    );

    // Positive: ArcRef safe read-only view, get_mut exclusive check, and explicit unsafe escape.
    let pos = r#"
use std.mem.{Arc, ArcRef};
use std.sync.atomics.{AtomicOrdering, AtomicUsize};

pub fn main() -> i32 {
    var a = Arc<i32>.new(10);
    if a.get() != 10 {
        return 1;
    }

    -- Unique owner can safely obtain mutable pointer via get_mut().
    a.get_mut() match {
        p? => { p.* = 25; },
        null => return 2,
    };
    if a.as_ref().get() != 25 {
        return 3;
    }

    -- Shared Arc (strong_count == 2) denies get_mut(), permits safe read-only ArcRef.
    let b = a.clone();
    if a.strong_count() != 2usize {
        return 4;
    }
    a.get_mut() match {
        _? => return 5,
        null => {},
    };
    let read_via_view = b.with_view(|view: ArcRef<i32>| -> i32 { view.get() });
    if read_via_view != 25 or b.clone_inner() != 25 {
        return 6;
    }

    -- Explicit unsafe escape works for interior-mutable AtomicUsize.
    let counter = Arc<AtomicUsize>.new(AtomicUsize.new(1usize));
    let _ = unsafe { counter.as_ptr() }.fetch_add(4usize, AtomicOrdering.acq_rel);
    let val = unsafe { counter.with_ref(|p: *AtomicUsize| -> usize { p.load(AtomicOrdering.acquire) }) };
    if val != 5usize {
        return 7;
    }
    0
}
"#;
    let out = build_and_run_output(dir.path(), "pos_arc_safe_views", pos, OptimizationLevel::O2);
    assert_exit_zero(&out, "pos_arc_safe_views");
}

#[test]
fn snd_08_01_slice_space_apply_bounds_abort_cleanly() {
    let dir = TempCaseDir::new("snd0801");

    // Positive: valid bounds return exact subslice.
    let pos = r#"
use builtin.mem.{Slice, SliceBounds};

pub fn main() -> i32 {
    var arr = [10i32, 20i32, 30i32, 40i32];
    let sl = unsafe { Slice<i32>.from_raw_parts(builtin.mem.ptr_addr(arr.ref), 4usize) };
    let sub = sl.space_apply(SliceBounds.new(1usize, 3usize));
    if sub.len() != 2usize {
        return 1;
    }
    if sub[0usize].* != 20i32 or sub[1usize].* != 30i32 {
        return 2;
    }
    0
}
"#;
    let out = build_and_run_output(
        dir.path(),
        "pos_slice_space_apply",
        pos,
        OptimizationLevel::O2,
    );
    assert_exit_zero(&out, "pos_slice_space_apply");

    // Negative runtime: end > len must abort cleanly even under -O2.
    let oob_end = r#"
use builtin.mem.{Slice, SliceBounds};

pub fn main() -> i32 {
    var arr = [10i32, 20i32, 30i32, 40i32];
    let sl = unsafe { Slice<i32>.from_raw_parts(builtin.mem.ptr_addr(arr.ref), 4usize) };
    let sub = sl.space_apply(SliceBounds.new(1usize, 10usize));
    sub.len().as(i32)
}
"#;
    let out = build_and_run_output(
        dir.path(),
        "oob_end_slice_space_apply",
        oob_end,
        OptimizationLevel::O2,
    );
    assert_aborted_nonzero(&out, "oob_end_slice_space_apply");

    // Negative runtime: start > end must abort cleanly even under -O2.
    let oob_inverted = r#"
use builtin.mem.{Slice, SliceBounds};

pub fn main() -> i32 {
    var arr = [10i32, 20i32, 30i32, 40i32];
    let sl = unsafe { Slice<i32>.from_raw_parts(builtin.mem.ptr_addr(arr.ref), 4usize) };
    let sub = sl.space_apply(SliceBounds.new(3usize, 1usize));
    sub.len().as(i32)
}
"#;
    let out = build_and_run_output(
        dir.path(),
        "oob_inverted_slice_space_apply",
        oob_inverted,
        OptimizationLevel::O2,
    );
    assert_aborted_nonzero(&out, "oob_inverted_slice_space_apply");
}

#[test]
fn snd_08_02_byte_writer_write_raw_bytes_overflow_aborts() {
    let dir = TempCaseDir::new("snd0802");

    // Positive: default ByteWriter.write_raw_bytes writes valid bytes and allows 0-length at usize_max.
    let pos = r#"
use builtin.fmt.ByteWriter;
use builtin.mem.usize_max;

enum SinkErr {
    Full,
}

struct SmallSink {
    buf: Array<u8, 8>,
    len: usize,
}

impl ByteWriter for SmallSink {
    assoc Err: Type = SinkErr;

    fn write_byte(*self, byte: u8) -> !SinkErr void {
        let idx = self.len.*;
        if idx >= 8usize {
            return error SinkErr.Full;
        }
        self.buf[idx].* = byte;
        self.len.* = idx + 1usize;
    }
}

pub fn main() -> i32 {
    var sink = SmallSink {
        buf: Array<u8, 8>.from_repeat(0u8),
        len: 0usize,
    };
    var src = [65u8, 66u8, 67u8];
    let res = unsafe { sink.ref.as(ByteWriter).write_raw_bytes(builtin.mem.ptr_addr(src.ref), 3usize) };
    res match {
        _! => {},
        error _ => return 1,
    };
    -- Zero-length write at usize_max() is a safe no-op.
    let noop = unsafe { sink.ref.as(ByteWriter).write_raw_bytes(usize_max(), 0usize) };
    noop match {
        _! => {},
        error _ => return 2,
    };
    if sink.len != 3usize or sink.buf[0usize].* != 65u8 or sink.buf[2usize].* != 67u8 {
        return 3;
    }
    0
}
"#;
    let out = build_and_run_output(
        dir.path(),
        "pos_byte_writer_raw_bytes",
        pos,
        OptimizationLevel::O2,
    );
    assert_exit_zero(&out, "pos_byte_writer_raw_bytes");

    // Negative runtime: overflowing src + len must abort instead of silently reading src!
    let overflow = r#"
use builtin.fmt.ByteWriter;
use builtin.mem.usize_max;

enum SinkErr {
    Full,
}

struct SmallSink {
    count: usize,
}

impl ByteWriter for SmallSink {
    assoc Err: Type = SinkErr;

    fn write_byte(*self, _byte: u8) -> !SinkErr void {
        self.count.* = self.count.* + 1usize;
    }
}

pub fn main() -> i32 {
    var sink = SmallSink { count: 0usize };
    let res = unsafe { sink.ref.as(ByteWriter).write_raw_bytes(usize_max() - 1usize, 4usize) };
    res match {
        _! => 0,
        error _ => 0,
    }
}
"#;
    let out = build_and_run_output(
        dir.path(),
        "overflow_byte_writer_raw_bytes",
        overflow,
        OptimizationLevel::O2,
    );
    assert_aborted_nonzero(&out, "overflow_byte_writer_raw_bytes");
}

#[test]
fn gap_09_07_std_fmt_comptime_debug_and_zero_alloc_err_paradigm() {
    let dir = TempCaseDir::new("gap0907");

    // Negative: custom FixedBufferAllocator format() retains !AllocErr and cannot be used as bare String.
    let neg_custom_alloc = r#"
use std.fmt;
use std.mem.{FixedBufferAllocator, Layout, RawBlock};
use std.string.String;

pub fn main() -> i32 {
    var backing = Array<u64, 16>.from_repeat(0u64);
    let layout = Layout.new(128, 8).unwrap();
    let block = unsafe { RawBlock.from_raw_parts(backing.as_ptr().addr(), layout) };
    var fba = unsafe { FixedBufferAllocator.from_raw_block(block) };
    let s: String<.A = FixedBufferAllocator, .allocator = fba.ref> =
        fmt.format<.A = FixedBufferAllocator, .allocator = fba.ref>("x={}", 1u32);
    let _ = s;
    0
}
"#;
    let (errs, _) = check_case(dir.path(), "neg_fmt_custom_alloc_bare", neg_custom_alloc);
    assert!(
        errs > 0,
        "GAP-09-07: std.fmt.format with custom FixedBufferAllocator must retain !AllocErr"
    );

    // Positive: comptime_format {format: .debug} + default-allocator zero-AllocErr + custom-allocator !AllocErr.
    let pos = r#"
use std.fmt;
use std.mem.{AllocErr, FixedBufferAllocator, Layout, RawBlock};
use std.string.String;

const CT_DBG: str = fmt.comptime_format(
    "s={format: .debug}, n={format: .debug}, pad={format: .debug, len: 6, align_to: .right}",
    "hi",
    42u32,
    "ab",
);

pub fn main() -> i32 {
    if CT_DBG != "s=\"hi\", n=42, pad=  \"ab\"" {
        return 1;
    }

    -- Default allocator: zero AllocErr (returns String / void directly without `!`).
    var s: String = fmt.format("val={}", 42u32);
    fmt.format_into(s.ref, " + {}", 8u32);
    if not s.equals_str("val=42 + 8") {
        return 2;
    }

    let n = 99u32;
    let dbg: String = fmt.format_debug(n.ref);
    if not dbg.equals_str("99") {
        return 3;
    }

    -- Custom allocator: retains `!AllocErr`, succeeds in budget and surfaces OutOfMemory when exhausted.
    var backing = Array<u64, 32>.from_repeat(0u64);
    let layout = Layout.new(256, 8).unwrap();
    let block = unsafe { RawBlock.from_raw_parts(backing.as_ptr().addr(), layout) };
    var fba = unsafe { FixedBufferAllocator.from_raw_block(block) };
    var cs = fmt.format<.A = FixedBufferAllocator, .allocator = fba.ref>("ok={}", 7u32)! {
        _ => return 4,
    };
    fmt.format_into(cs.ref, "!")! {
        _ => return 5,
    };
    if not cs.equals_str("ok=7!") {
        return 6;
    }

    -- Tiny custom buffer triggers recoverable AllocErr.OutOfMemory.
    var tiny_buf = Array<u8, 4>.from_repeat(0u8);
    let tiny_layout = Layout.new(4, 1).unwrap();
    let tiny_block = unsafe { RawBlock.from_raw_parts(tiny_buf.as_ptr().addr(), tiny_layout) };
    var tiny_fba = unsafe { FixedBufferAllocator.from_raw_block(tiny_block) };
    let oom_res = fmt.format<.A = FixedBufferAllocator, .allocator = tiny_fba.ref>(
        "this string definitely exceeds four bytes {}",
        123456u32,
    );
    oom_res match {
        _! => return 7,
        error AllocErr.OutOfMemory => {},
        error _ => return 8,
    };

    0
}
"#;
    let out = build_and_run_output(
        dir.path(),
        "pos_fmt_comptime_debug_and_alloc_err",
        pos,
        OptimizationLevel::O2,
    );
    assert_exit_zero(&out, "pos_fmt_comptime_debug_and_alloc_err");
}

#[test]
fn format_fields_must_not_borrow_the_output_buffer() {
    let dir = TempCaseDir::new("fmt-output-separation");
    let independent = r#"use std.prelude.*;
use builtin.fmt.{ByteWriter, Display}

struct Adapter { ptr: *Vec<u8> }
impl Display for Adapter {
    fn fmt(*self, output: *W, comptime .format: str = "") -> !W.Err void where W :- ByteWriter {
        output.write_byte(self.ptr.*.get(0usize).unwrap())
    }
}

pub fn main() -> i32 {
    var data = Vec<u8>.new();
    data.push(65u8);
    var target = Vec<u8>.new();
    std.fmt.write_fmt(target.ref, "<{}>", Adapter { ptr: data.ref }).unwrap();
    std.panic.assert_eq(target.get(1usize).unwrap(), 65u8);
    var text = String.new();
    std.fmt.format_into(text.ref, "<{}>", Adapter { ptr: data.ref });
    std.panic.assert_eq(text.as_str(), "<A>");
    0
}
"#;
    let out = build_and_run_output(
        dir.path(),
        "independent",
        independent,
        OptimizationLevel::O2,
    );
    assert_exit_zero(&out, "formatting from an independent buffer");
    let aliased = independent.replace("write_fmt(target.ref", "write_fmt(data.ref");
    let (errors, diag) = check_case(dir.path(), "aliased", &aliased);
    assert!(
        errors > 0 && diag.contains("E7307"),
        "growing the output may invalidate its own borrowed field:\n{diag}"
    );
}

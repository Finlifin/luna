//! End-to-end tests for Wave 3C (`w3-std-stm-net-builtin`):
//! - `GAP-09-15`: `std.sync.stm` (`TVar`, `Tx`/`Transaction`, `StmErr`, `retry`, `or_else`,
//!   `atomically`, `atomically_bounded`) — multi-threaded bank-transfer conservation,
//!   conflict retry, `or_else` rollback, futex-backed `retry()` wakeup, and non-`Copy`
//!   `Drop`-tracked payload.
//! - `CMP-09`: Cross-platform `std.net` type-check & target dispatch across
//!   `aarch64 macos 64`, `x86_64 windows 64`, and `x86_64 linux 64`.
//! - `CMP-08-03`: Half-precision (`f16` / `bf16`) transcendental & scalar math execution
//!   (`sin`, `cos`, `tan`, `exp`, `exp2`, `ln`, `log2`, `log10`, `sqrt`, `pow`,
//!   `floor`, `ceil`, `round`, `trunc`, `abs`, `fma`).
//! - `CMP-08-04` / `ROB-08-02`: 32-bit `wasm32 wasi 32` `builtin` type-check safety
//!   (`raw.fl`, `int_methods.fl`, `range.fl`, `slice.fl`) and acyclic sysroot DAG preservation.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, emit_artifact_path_fcu};
use luna::host::fcu_codegen::SingleModuleArtifact;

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

fn luna_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_luna"))
}

struct TempCaseDir {
    path: PathBuf,
}

impl TempCaseDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = repo_root().join("tmp").join(format!(
            "luna-fcu-gap-w3-stm-net-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp case dir");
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

fn build_and_run_output(dir: &Path, name: &str, src: &str, opt_level: OptimizationLevel) -> Output {
    let path = dir.join(format!("{name}.fl"));
    let bin = dir.join(format!("{name}_bin"));
    let cache = dir.join(".fcu_cache");
    fs::create_dir_all(&cache).expect("create cache dir");
    fs::write(&path, src).expect("write test source");
    build_path_fcu(
        &path,
        &sysroot_dir(),
        &cache,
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

#[test]
fn stm_multithreaded_bank_transfer_conservation_and_retry_e2e() {
    let tmp = TempCaseDir::new("stm_bank");
    let src = r#"
use std.sync.atomics.{AtomicOrdering, AtomicUsize};
use std.sync.{Send, Sync};
use std.sync.stm.{StmErr, TVar, Transaction, Tx, atomically, atomically_bounded, or_else, retry};
use std.sync.thread;

fn abort() -> NoReturn {
    builtin.control.runtime_abort()
}

-- Non-`Copy` `Clone + Send + Sync + Drop` payload to verify leak-free rollback & commit drops.
struct TrackedVal {
    id: u64,
    live_counter_addr: usize,
}

impl TrackedVal {
    fn new(id: u64, live_counter: *AtomicUsize) -> Self {
        let _ = live_counter.fetch_add(1usize, AtomicOrdering.acq_rel);
        TrackedVal {
            id: id,
            live_counter_addr: unsafe { builtin.mem.ptr_addr(live_counter) },
        }
    }
}

impl Clone for TrackedVal {
    fn clone(*self) -> Self {
        let addr = self.live_counter_addr.*;
        if addr != 0usize {
            let counter = unsafe { builtin.mem.raw_ptr(AtomicUsize, addr) };
            let _ = counter.fetch_add(1usize, AtomicOrdering.acq_rel);
        }
        TrackedVal {
            id: self.id.*,
            live_counter_addr: addr,
        }
    }
}

impl Drop for TrackedVal {
    fn drop(*self) {
        let addr = self.live_counter_addr.*;
        if addr != 0usize {
            self.live_counter_addr.* = 0usize;
            let counter = unsafe { builtin.mem.raw_ptr(AtomicUsize, addr) };
            let _ = counter.fetch_sub(1usize, AtomicOrdering.acq_rel);
        }
    }
}

unsafe impl Send for TrackedVal {}
unsafe impl Sync for TrackedVal {}

pub fn main() -> i32 {
    -- 1. Single-threaded read-your-own-writes, write-after-write, and Drop-tracked `TVar`.
    var live = AtomicUsize.new(0usize);
    let live_ptr = live.ref;
    var a = TVar<i64>.new(1000i64);
    var b = TVar<i64>.new(1000i64);
    var c = TVar<i64>.new(1000i64);
    var d = TVar<i64>.new(1000i64);

    do {
        var tracked = TVar<TrackedVal>.new(TrackedVal.new(10u64, live_ptr));
        let tracked_ptr = tracked.ref;
        let a_ptr_local = a.ref;

        let ryow = atomically(|tx: *Transaction| -> !StmErr i64 {
            tx.write(a_ptr_local, 1234i64)!;
            let first = tx.read(a_ptr_local)!;
            tx.write(a_ptr_local, 1000i64)!;
            let second = tx.read(a_ptr_local)!;
            tx.write(tracked_ptr, TrackedVal.new(20u64, live_ptr))!;
            tx.write(tracked_ptr, TrackedVal.new(30u64, live_ptr))!;
            let seen = tx.read(tracked_ptr)!;
            first + second + seen.id.as(i64)
        });
        if ryow != 2264i64 {
            return 1;
        }
        let snap = tracked.read_atomic();
        if snap.id != 30u64 {
            return 2;
        }
    }
    -- After `tracked` and `snap` drop, every cloned/overwritten/staged `TrackedVal` must be dropped.
    if live.load(AtomicOrdering.acquire) != 0usize {
        return 12;
    }

    let a_ptr = a.ref;
    let b_ptr = b.ref;
    let c_ptr = c.ref;
    let d_ptr = d.ref;

    -- 2. `or_else` must roll back primary writes when primary invokes `retry()`.
    let alt_res = atomically(|tx: *Tx| -> !StmErr i64 {
        or_else(
            tx,
            |inner: *Tx| -> !StmErr i64 {
                inner.write(a_ptr, 99999i64)!;
                let _never: NoReturn = retry()!;
                0i64
            },
            |inner: *Tx| -> !StmErr i64 {
                let cur_a = inner.read(a_ptr)!;
                cur_a + 1i64
            },
        )
    });
    if alt_res != 1001i64 or a.read_atomic() != 1000i64 {
        return 3;
    }

    -- 3. `atomically_bounded` returns `StmErr.MaxRetries` when retries are exhausted.
    let bounded_ok = atomically_bounded(2usize, |tx: *Tx| -> !StmErr i64 {
        let _ = tx.read(a_ptr)!;
        error StmErr.Conflict
    }) match {
        _! => false,
        error err => err matches StmErr.MaxRetries,
    };
    if not bounded_ok {
        return 4;
    }

    -- 4. Multi-threaded `retry()` blocking wakeup across OS threads.
    var gate = TVar<i64>.new(0i64);
    let gate_ptr = gate.ref;
    let waiter = unsafe {
        thread.spawn_unchecked(|| -> i64 {
            atomically(|tx: *Tx| -> !StmErr i64 {
                let g = tx.read(gate_ptr)!;
                if g < 42i64 {
                    let _never: NoReturn = tx.retry()!;
                }
                tx.write(gate_ptr, g + 8i64)!;
                g
            })
        })
    }! { _ => abort() };

    let waker = unsafe {
        thread.spawn_unchecked(|| -> i32 {
            thread.yield_now();
            let _ = atomically(|tx: *Tx| -> !StmErr i32 {
                tx.write(gate_ptr, 42i64)!;
                0
            });
            0
        })
    }! { _ => abort() };

    let observed_gate = waiter.join()! { _ => abort() };
    let _ = waker.join()! { _ => abort() };
    if observed_gate != 42i64 or gate.read_atomic() != 50i64 {
        return 5;
    }

    -- 5. Multi-threaded concurrent bank-transfer conservation under heavy contention.
    --    4 threads x 200 transfers each across overlapping pairs in opposite directions
    --    (testing deadlock-free sorted lock acquisition + optimistic conflict retry).
    let t1 = unsafe {
        thread.spawn_unchecked(|| -> i32 {
            var i: usize = 0usize;
            while i < 200usize {
                let amt: i64 = 7i64;
                let _ = atomically(|tx: *Tx| -> !StmErr i32 {
                    let va = tx.read(a_ptr)!;
                    let vb = tx.read(b_ptr)!;
                    if va >= amt {
                        tx.write(a_ptr, va - amt)!;
                        tx.write(b_ptr, vb + amt)!;
                    }
                    0
                });
                i = i + 1usize;
            }
            0
        })
    }! { _ => abort() };

    let t2 = unsafe {
        thread.spawn_unchecked(|| -> i32 {
            var i: usize = 0usize;
            while i < 200usize {
                let amt: i64 = 5i64;
                let _ = atomically(|tx: *Tx| -> !StmErr i32 {
                    let vb = tx.read(b_ptr)!;
                    let vc = tx.read(c_ptr)!;
                    if vb >= amt {
                        tx.write(b_ptr, vb - amt)!;
                        tx.write(c_ptr, vc + amt)!;
                    }
                    0
                });
                i = i + 1usize;
            }
            0
        })
    }! { _ => abort() };

    let t3 = unsafe {
        thread.spawn_unchecked(|| -> i32 {
            var i: usize = 0usize;
            while i < 200usize {
                let amt: i64 = 3i64;
                let _ = atomically(|tx: *Tx| -> !StmErr i32 {
                    let vc = tx.read(c_ptr)!;
                    let vd = tx.read(d_ptr)!;
                    if vc >= amt {
                        tx.write(c_ptr, vc - amt)!;
                        tx.write(d_ptr, vd + amt)!;
                    }
                    0
                });
                i = i + 1usize;
            }
            0
        })
    }! { _ => abort() };

    let t4 = unsafe {
        thread.spawn_unchecked(|| -> i32 {
            var i: usize = 0usize;
            while i < 200usize {
                let amt: i64 = 11i64;
                let _ = atomically(|tx: *Tx| -> !StmErr i32 {
                    -- Reverse lock order (d -> a) to stress deadlock freedom.
                    let vd = tx.read(d_ptr)!;
                    let va = tx.read(a_ptr)!;
                    if vd >= amt {
                        tx.write(d_ptr, vd - amt)!;
                        tx.write(a_ptr, va + amt)!;
                    }
                    0
                });
                i = i + 1usize;
            }
            0
        })
    }! { _ => abort() };

    let _ = t1.join()! { _ => abort() };
    let _ = t2.join()! { _ => abort() };
    let _ = t3.join()! { _ => abort() };
    let _ = t4.join()! { _ => abort() };

    -- Verify strict total conservation atomically across all 4 accounts.
    let total = atomically(|tx: *Tx| -> !StmErr i64 {
        let va = tx.read(a_ptr)!;
        let vb = tx.read(b_ptr)!;
        let vc = tx.read(c_ptr)!;
        let vd = tx.read(d_ptr)!;
        if va < 0i64 or vb < 0i64 or vc < 0i64 or vd < 0i64 {
            return -1i64;
        }
        va + vb + vc + vd
    });
    if total != 4000i64 {
        return 6;
    }

    0
}
"#;
    let out = build_and_run_output(tmp.path(), "stm_bank", src, OptimizationLevel::O2);
    assert_exit_zero(
        &out,
        "stm_multithreaded_bank_transfer_conservation_and_retry_e2e",
    );
}

#[test]
fn std_net_cross_target_macos_and_windows_check_e2e() {
    let tmp = TempCaseDir::new("std_net_cross");
    let sysroot = sysroot_dir();

    let src = r#"
use std.collections.Slice;
use std.net.{
    IpAddr,
    Ipv4Addr,
    NetErr,
    Shutdown,
    SocketAddr,
    TcpListener,
    TcpStream,
    UdpSocket,
    UnixListener,
    UnixStream,
};
use std.time.Duration;

pub fn exercise_net_api(addr: SocketAddr, buf: Slice<u8>) -> !NetErr usize {
    var listener = TcpListener.bind(addr)!;
    listener.set_nonblocking(true)!;
    let _local = listener.local_addr()!;
    let _ = listener.accept_nonblocking()!;
    var stream = TcpStream.connect_timeout(addr, Duration.from_millis(250u64))!;
    stream.set_nodelay(true)!;
    let _nd = stream.nodelay()!;
    stream.set_read_timeout(Duration.from_millis(100u64))!;
    let _rt = stream.read_timeout()!;
    stream.shutdown(Shutdown.both)!;
    let peeked = stream.peek(buf)!;

    var udp = UdpSocket.bind(addr)!;
    udp.set_broadcast(true)!;
    let sent = udp.send_to(buf, addr)!;

    var _u_listen = UnixListener.bind("/tmp/flurry_cross_test.sock")!;
    var _u_stream = UnixStream.connect("/tmp/flurry_cross_test.sock")!;

    peeked + sent
}

pub fn main() -> i32 {
    let addr = SocketAddr.new(IpAddr.v4(Ipv4Addr.new(127u8, 0u8, 0u8, 1u8)), 8080u16);
    let _ = addr;
    0
}
"#;
    let main_file = tmp.path().join("net_cross.fl");
    fs::write(&main_file, src).expect("write net_cross.fl");

    // 1. Type-check & emit LLVM IR for `aarch64 macos 64`.
    let mac_cache = tmp.path().join("cache_macos");
    fs::create_dir_all(&mac_cache).unwrap();
    let mac_out = Command::new(luna_bin())
        .args([
            "check",
            main_file.to_str().unwrap(),
            "--build-target",
            "aarch64",
            "macos",
            "64",
            "--sysroot",
            sysroot.to_str().unwrap(),
            "--cache-dir",
            mac_cache.to_str().unwrap(),
        ])
        .output()
        .expect("run luna check for aarch64 macos 64");
    assert!(
        mac_out.status.success(),
        "std.net check failed for aarch64 macos 64:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&mac_out.stdout),
        String::from_utf8_lossy(&mac_out.stderr)
    );

    let mac_ir_out = Command::new(luna_bin())
        .args([
            "dump",
            main_file.to_str().unwrap(),
            "--emit",
            "llvm",
            "--build-target",
            "aarch64",
            "macos",
            "64",
            "--sysroot",
            sysroot.to_str().unwrap(),
            "--cache-dir",
            mac_cache.to_str().unwrap(),
        ])
        .output()
        .expect("run luna dump --emit llvm for aarch64 macos 64");
    assert!(
        mac_ir_out.status.success(),
        "std.net LLVM dump failed for aarch64 macos 64:\n{}",
        String::from_utf8_lossy(&mac_ir_out.stderr)
    );
    let mac_ir = String::from_utf8_lossy(&mac_ir_out.stdout);
    assert!(
        mac_ir.contains("apple") || mac_ir.contains("darwin") || mac_ir.contains("macos"),
        "expected Apple/macOS target triple in aarch64 macos 64 LLVM IR, got:\n{}",
        &mac_ir[..mac_ir.len().min(800)]
    );
    assert!(
        !mac_ir.contains("asm sideeffect \"syscall\""),
        "macOS LLVM IR must never contain Linux x86-64 inline syscall assembly"
    );
    // Reclaim cache space before building the Windows target cache.
    let _ = fs::remove_dir_all(&mac_cache);

    // 2. Type-check & emit LLVM IR for `x86_64 windows 64`.
    let win_cache = tmp.path().join("cache_windows");
    fs::create_dir_all(&win_cache).unwrap();
    let win_out = Command::new(luna_bin())
        .args([
            "check",
            main_file.to_str().unwrap(),
            "--build-target",
            "x86_64",
            "windows",
            "64",
            "--sysroot",
            sysroot.to_str().unwrap(),
            "--cache-dir",
            win_cache.to_str().unwrap(),
        ])
        .output()
        .expect("run luna check for x86_64 windows 64");
    assert!(
        win_out.status.success(),
        "std.net check failed for x86_64 windows 64:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&win_out.stdout),
        String::from_utf8_lossy(&win_out.stderr)
    );

    let win_ir_out = Command::new(luna_bin())
        .args([
            "dump",
            main_file.to_str().unwrap(),
            "--emit",
            "llvm",
            "--build-target",
            "x86_64",
            "windows",
            "64",
            "--sysroot",
            sysroot.to_str().unwrap(),
            "--cache-dir",
            win_cache.to_str().unwrap(),
        ])
        .output()
        .expect("run luna dump --emit llvm for x86_64 windows 64");
    assert!(
        win_ir_out.status.success(),
        "std.net LLVM dump failed for x86_64 windows 64:\n{}",
        String::from_utf8_lossy(&win_ir_out.stderr)
    );
    let win_ir = String::from_utf8_lossy(&win_ir_out.stdout);
    assert!(
        win_ir.contains("windows"),
        "expected Windows target triple in x86_64 windows 64 LLVM IR, got:\n{}",
        &win_ir[..win_ir.len().min(800)]
    );
    assert!(
        !win_ir.contains("asm sideeffect \"syscall\""),
        "Windows LLVM IR must never contain Linux x86-64 inline syscall assembly"
    );
    let _ = fs::remove_dir_all(&win_cache);
}

#[test]
fn builtin_math_number_extrema_preserve_order_zeros_and_nans() {
    let tmp = TempCaseDir::new("math_extrema");
    let src = r#"
use std.sync.atomics.{AtomicOrdering, AtomicU64, static_atomic_u64};

static A: AtomicU64 = static_atomic_u64(0x4014000000000000u64);
static B: AtomicU64 = static_atomic_u64(0x3FF0000000000000u64);

const MIN_ZERO: f64 = meta.math.minimumnum(0.0f64, -0.0f64);
const MAX_ZERO: f32 = meta.math.maximumnum(-0.0f32, 0.0f32);

^attrs.compilation.inline_never
fn check_pair(a: f64, b: f64, lo: f64, hi: f64) -> i32 {
    if math.f64_to_bits(math.minimumnum(a, b)) != math.f64_to_bits(lo) { return 1; }
    if math.f64_to_bits(math.maximumnum(a, b)) != math.f64_to_bits(hi) { return 2; }
    if math.f32_to_bits(math.minimumnum(a.as(f32), b.as(f32))) != math.f32_to_bits(lo.as(f32)) { return 3; }
    if math.f32_to_bits(math.maximumnum(a.as(f32), b.as(f32))) != math.f32_to_bits(hi.as(f32)) { return 4; }
    if math.f16_to_bits(math.minimumnum(a.as(f16), b.as(f16))) != math.f16_to_bits(lo.as(f16)) { return 5; }
    if math.f16_to_bits(math.maximumnum(a.as(f16), b.as(f16))) != math.f16_to_bits(hi.as(f16)) { return 6; }
    if math.bf16_to_bits(math.minimumnum(a.as(bf16), b.as(bf16))) != math.bf16_to_bits(lo.as(bf16)) { return 7; }
    if math.bf16_to_bits(math.maximumnum(a.as(bf16), b.as(bf16))) != math.bf16_to_bits(hi.as(bf16)) { return 8; }
    0
}

pub fn main() -> i32 {
    let a = math.f64_from_bits(A.load(AtomicOrdering.relaxed));
    let b = math.f64_from_bits(B.load(AtomicOrdering.relaxed));
    let nan = math.f64_from_bits(0x7FF0000000000001u64);
    let inf = math.f64_from_bits(0x7FF0000000000000u64);
    if check_pair(a, b, b, a) != 0 { return 1; }
    if check_pair(b, a, b, a) != 0 { return 2; }
    if check_pair(-a, -b, -a, -b) != 0 { return 3; }
    if check_pair(0.0f64, -0.0f64, -0.0f64, 0.0f64) != 0 { return 4; }
    if check_pair(-0.0f64, 0.0f64, -0.0f64, 0.0f64) != 0 { return 5; }
    if check_pair(nan, a, a, a) != 0 or check_pair(a, nan, a, a) != 0 { return 6; }
    if check_pair(inf, -inf, -inf, inf) != 0 { return 7; }
    if not math.isnan(math.minimumnum(nan, nan)) or not math.isnan(math.maximumnum(nan, nan)) { return 8; }
    if not math.signbit(MIN_ZERO) or math.signbit(MAX_ZERO) { return 9; }
    0
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run_output(tmp.path(), "number_extrema", src, opt);
        assert_exit_zero(&out, &format!("number extrema {opt:?}"));
    }
}

#[test]
fn builtin_math_steps_scales_and_classifies_in_the_operand_format() {
    let tmp = TempCaseDir::new("math_steps");
    let src = r#"
const SMALL_F32: bool = meta.math.issubnormal(1.0e-40f32) and not meta.math.isnormal(1.0e-40f32);
const SMALL_F16: bool = meta.math.issubnormal(1.0e-6f16) and not meta.math.isnormal(1.0e-6f16);
const SMALL_BF16: bool = meta.math.issubnormal(1.0e-40bf16) and not meta.math.isnormal(1.0e-40bf16);
const HIGH: f64 = meta.math.ldexp(1.0e-300f64, 1500);
const LOW: f64 = meta.math.ldexp(1.0e300f64, -1500);
const HALF: f16 = meta.math.ldexp(1.0f16, -24);
const NEXT: f16 = meta.math.nextafter(1.0f16, 2.0f16);
const PREV: bf16 = meta.math.nextafter(-1.0bf16, 0.0bf16);
const NEG_ZERO: f32 = meta.math.nextafter(0.0f32, -0.0f32);

^attrs.compilation.inline_never
fn step(x: f16, y: f16) -> u16 {
    math.f16_to_bits(math.nextafter(x, y))
}

pub fn main() -> i32 {
    if not SMALL_F32 or not SMALL_F16 or not SMALL_BF16 { return 1; }
    if not math.issubnormal(1.0e-40f32) or math.isnormal(1.0e-6f16) { return 2; }
    if not math.isfinite(HIGH) or HIGH != math.ldexp(1.0e-300f64, 1500) { return 3; }
    if LOW == 0.0f64 or LOW != math.ldexp(1.0e300f64, -1500) { return 4; }
    if math.f16_to_bits(HALF) != 1u16 or not math.issubnormal(HALF) { return 5; }
    if math.f16_to_bits(NEXT) != 0x3C01u16 or step(1.0f16, 2.0f16) != 0x3C01u16 { return 6; }
    if math.bf16_to_bits(PREV) != 0xBF7Fu16 { return 7; }
    if math.bf16_to_bits(math.nextafter(1.0bf16, 2.0bf16)) != 0x3F81u16 { return 8; }
    if not math.signbit(NEG_ZERO) or step(0.0f16, -0.0f16) != 0x8000u16 { return 9; }
    if step(-0.0f16, 1.0f16) != 1u16 or step(0.0f16, -1.0f16) != 0x8001u16 { return 10; }
    if step(-HALF, 0.0f16) != 0x8000u16 or step(-1.0f16, -2.0f16) != 0xBC01u16 { return 11; }
    if step(math.f16_from_bits(0x7C00u16), 1.0f16) != 0x7BFFu16 { return 12; }
    if step(math.f16_from_bits(0x7BFFu16), math.f16_from_bits(0x7C00u16)) != 0x7C00u16 { return 13; }
    if not math.isnan(math.nextafter(1.0bf16, math.bf16_from_bits(0x7FC1u16))) { return 14; }
    if math.f32_to_bits(math.nextafter(1.0f32, 0.0f32)) != 0x3F7FFFFFu32 { return 15; }
    if math.f64_to_bits(math.nextafter(1.0f64, 2.0f64)) != 0x3FF0000000000001u64 { return 16; }
    0
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run_output(tmp.path(), "math_steps", src, opt);
        assert_exit_zero(&out, &format!("IEEE stepping and scaling {opt:?}"));
    }
}

#[test]
fn builtin_math_fma_rounds_once_against_exact_fraction_vectors() {
    let tmp = TempCaseDir::new("math_fma");
    // Reuse the exact rational oracle. Feed the executable raw words so
    // optimized code must perform the arithmetic on runtime operands.
    let mut vectors = Vec::new();
    for line in include_str!("../../comptime_runtime/tests/data/float16_fma.tsv")
        .lines()
        .filter(|line| !line.starts_with('#'))
    {
        let mut fields = line.split_whitespace();
        let tag = match fields.next().unwrap() {
            "f16" => 0u16,
            "bf16" => 1u16,
            _ => panic!("unexpected vector {line}"),
        };
        vectors.extend(tag.to_le_bytes());
        for field in fields {
            vectors.extend(u16::from_str_radix(field, 16).unwrap().to_le_bytes());
        }
    }
    for row in [
        [0u16, 0x1838, 0x83cb, 0x1000, 0x0fff],
        [1, 0xd9d6, 0x000c, 0x8080, 0x9921],
    ] {
        for word in row {
            vectors.extend(word.to_le_bytes());
        }
    }
    fs::write(tmp.path().join("fma.bin"), &vectors).unwrap();
    let src = r#"
use std.prelude.*;
use std.fs.read;

const CT16: f16 = meta.math.fma(1.0009765625f16, 1.5f16, -5.9604644775390625e-8f16);
const CTB: bf16 = meta.math.fma(1.0078125bf16, 1.5bf16, -1.0e-40bf16);
const CT32: f32 = meta.math.fma(1.00000011920928955078125f32, 1.5f32, -1.0e-30f32);

fn word(bytes: *Vec<u8>, i: usize) -> u16 {
    let lo = bytes.get(i) match { v? => v, null => 0u8, };
    let hi = bytes.get(i + 1usize) match { v? => v, null => 0u8, };
    hi.as(u16) * 256u16 + lo.as(u16)
}

pub fn main() -> i32 {
    let data = read("fma.bin") match {
        bytes! => bytes,
        error _ => return 1,
    };
    if data.len() != BYTE_COUNT { return 2; }
    var i = 0usize;
    while i < data.len() {
        let tag = word(data.ref, i);
        let a = word(data.ref, i + 2usize);
        let b = word(data.ref, i + 4usize);
        let c = word(data.ref, i + 6usize);
        let expected = word(data.ref, i + 8usize);
        if tag == 0u16 {
            let r = math.fma(math.f16_from_bits(a), math.f16_from_bits(b), math.f16_from_bits(c));
            if math.f16_to_bits(r) != expected { return 3; }
        } else {
            let r = math.fma(math.bf16_from_bits(a), math.bf16_from_bits(b), math.bf16_from_bits(c));
            if math.bf16_to_bits(r) != expected { return 4; }
        }
        i += 10usize;
    }
    if math.f16_to_bits(CT16) != 0x3E01u16 { return 5; }
    if math.bf16_to_bits(CTB) != 0x3FC1u16 { return 6; }
    if math.f32_to_bits(CT32) != 0x3FC00001u32 { return 7; }
    if math.fma(1.00000011920928955078125f32, 1.5f32, -1.0e-30f32) != CT32 { return 8; }
    0
}
"#.replace("BYTE_COUNT", &format!("{}usize", vectors.len()));
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run_output(tmp.path(), "math_fma", &src, opt);
        assert_exit_zero(&out, &format!("fused rounding {opt:?}"));
    }
}

#[test]
fn builtin_math_f16_and_bf16_transcendentals_e2e() {
    let tmp = TempCaseDir::new("half_math");
    let src = r#"
fn near_f32(actual: f32, expected: f32, tol: f32) -> bool {
    let diff = builtin.math.abs(actual - expected);
    diff <= tol
}

pub fn main() -> i32 {
    -- ── f16 scalar & transcendental math ─────────────────────────────────────
    let h_half: f16 = 0.5f32.as(f16);
    let h1: f16 = 1.0f32.as(f16);
    let h2: f16 = 2.0f32.as(f16);
    let h3: f16 = 3.0f32.as(f16);
    let h4: f16 = 4.0f32.as(f16);
    let h8: f16 = 8.0f32.as(f16);
    let h100: f16 = 100.0f32.as(f16);
    let h_neg: f16 = (-2.25f32).as(f16);

    if builtin.math.f16_to_bits(h1) != 15360u16 { return 100; }
    if not near_f32(builtin.math.sin(h_half).as(f32), 0.4794f32, 0.01f32) { return 1; }
    if not near_f32(builtin.math.cos(h_half).as(f32), 0.8776f32, 0.01f32) { return 2; }
    if not near_f32(builtin.math.tan(h_half).as(f32), 0.5463f32, 0.01f32) { return 3; }
    if not near_f32(builtin.math.exp(h1).as(f32), 2.7183f32, 0.02f32) { return 4; }
    if not near_f32(builtin.math.exp2(h3).as(f32), 8.0f32, 0.02f32) { return 5; }
    if not near_f32(builtin.math.ln(builtin.math.exp(h2)).as(f32), 2.0f32, 0.03f32) { return 6; }
    if not near_f32(builtin.math.log2(h8).as(f32), 3.0f32, 0.02f32) { return 7; }
    if not near_f32(builtin.math.log10(h100).as(f32), 2.0f32, 0.02f32) { return 8; }
    if not near_f32(builtin.math.sqrt(h4).as(f32), 2.0f32, 0.01f32) { return 9; }
    if not near_f32(builtin.math.pow(h2, h3).as(f32), 8.0f32, 0.02f32) { return 10; }
    if not near_f32(builtin.math.floor(h_neg).as(f32), -3.0f32, 0.01f32) { return 11; }
    if not near_f32(builtin.math.ceil(h_neg).as(f32), -2.0f32, 0.01f32) { return 12; }
    if not near_f32(builtin.math.round(h_neg).as(f32), -2.0f32, 0.01f32) { return 13; }
    if not near_f32(builtin.math.trunc(h_neg).as(f32), -2.0f32, 0.01f32) { return 14; }
    if not near_f32(builtin.math.abs(h_neg).as(f32), 2.25f32, 0.01f32) { return 15; }
    if not near_f32(builtin.math.fma(h2, h3, h4).as(f32), 10.0f32, 0.01f32) { return 16; }

    -- ── bf16 scalar & transcendental math ────────────────────────────────────
    let b_half: bf16 = 0.5f32.as(bf16);
    let b1: bf16 = 1.0f32.as(bf16);
    let b2: bf16 = 2.0f32.as(bf16);
    let b3: bf16 = 3.0f32.as(bf16);
    let b4: bf16 = 4.0f32.as(bf16);
    let b8: bf16 = 8.0f32.as(bf16);
    let b100: bf16 = 100.0f32.as(bf16);
    let b_neg: bf16 = (-2.25f32).as(bf16);

    if builtin.math.bf16_to_bits(b1) != 16256u16 { return 101; }
    if not near_f32(builtin.math.sin(b_half).as(f32), 0.4794f32, 0.02f32) { return 21; }
    if not near_f32(builtin.math.cos(b_half).as(f32), 0.8776f32, 0.02f32) { return 22; }
    if not near_f32(builtin.math.tan(b_half).as(f32), 0.5463f32, 0.02f32) { return 23; }
    if not near_f32(builtin.math.exp(b1).as(f32), 2.7183f32, 0.05f32) { return 24; }
    if not near_f32(builtin.math.exp2(b3).as(f32), 8.0f32, 0.05f32) { return 25; }
    if not near_f32(builtin.math.ln(builtin.math.exp(b2)).as(f32), 2.0f32, 0.08f32) { return 26; }
    if not near_f32(builtin.math.log2(b8).as(f32), 3.0f32, 0.05f32) { return 27; }
    if not near_f32(builtin.math.log10(b100).as(f32), 2.0f32, 0.05f32) { return 28; }
    if not near_f32(builtin.math.sqrt(b4).as(f32), 2.0f32, 0.02f32) { return 29; }
    if not near_f32(builtin.math.pow(b2, b3).as(f32), 8.0f32, 0.05f32) { return 30; }
    if not near_f32(builtin.math.floor(b_neg).as(f32), -3.0f32, 0.02f32) { return 31; }
    if not near_f32(builtin.math.ceil(b_neg).as(f32), -2.0f32, 0.02f32) { return 32; }
    if not near_f32(builtin.math.round(b_neg).as(f32), -2.0f32, 0.02f32) { return 33; }
    if not near_f32(builtin.math.trunc(b_neg).as(f32), -2.0f32, 0.02f32) { return 34; }
    if not near_f32(builtin.math.abs(b_neg).as(f32), 2.25f32, 0.02f32) { return 35; }
    if not near_f32(builtin.math.fma(b2, b3, b4).as(f32), 10.0f32, 0.02f32) { return 36; }

    0
}
"#;
    let out = build_and_run_output(tmp.path(), "half_math", src, OptimizationLevel::O2);
    assert_exit_zero(&out, "builtin_math_f16_and_bf16_transcendentals_e2e");
}

#[test]
fn builtin_32bit_wasm32_wasi_check_e2e() {
    let tmp = TempCaseDir::new("wasm32_builtin");
    let cache = tmp.path().join("cache_wasm32");
    fs::create_dir_all(&cache).unwrap();
    let sysroot = sysroot_dir();

    let src = r#"
use builtin.mem.{
    padding_offset,
    ptr_byte_offset_from,
    ptr_offset_from,
    ptr_wrapping_offset,
};

pub fn exercise_32bit_builtin() -> i32 {
    let bits: u32 = usize.BITS;
    let max_u: usize = usize.MAX;
    let min_i: isize = isize.MIN;
    let max_i: isize = isize.MAX;
    let lo: u32 = max_u.leading_ones();
    let to: u32 = max_u.trailing_ones();
    let s: isize = max_u.cast_signed();
    let u: usize = min_i.cast_unsigned();
    let _ = max_i;
    let _ = s;
    let _ = u;

    var arr: Array<u32, 4> = [4u32, 1u32, 3u32, 2u32];
    let p0 = unsafe { arr.ref.cast_ptr(u32) };
    let p1 = unsafe { ptr_wrapping_offset(p0, 2isize) };
    let p2 = unsafe { padding_offset(p0, 4isize) };
    let diff_e = unsafe { ptr_offset_from(p1, p0) };
    let diff_b = unsafe { ptr_byte_offset_from(p2, p0) };
    let _ = diff_e;
    let _ = diff_b;

    let root = 144u128.isqrt();
    if bits == 32u32 and lo == 32u32 and to == 32u32 and root == 12u128 {
        0
    } else {
        1
    }
}

pub fn main() -> i32 {
    exercise_32bit_builtin()
}
"#;
    let main_file = tmp.path().join("wasm32_builtin.fl");
    fs::write(&main_file, src).expect("write wasm32_builtin.fl");

    let out = Command::new(luna_bin())
        .args([
            "check",
            main_file.to_str().unwrap(),
            "--build-target",
            "wasm32",
            "wasi",
            "32",
            "--sysroot",
            sysroot.to_str().unwrap(),
            "--cache-dir",
            cache.to_str().unwrap(),
        ])
        .output()
        .expect("run luna check --build-target wasm32 wasi 32");
    assert!(
        out.status.success(),
        "32-bit wasm32 wasi 32 check of builtin failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn future_publishes_one_outcome_and_drops_late_results() {
    let tmp = TempCaseDir::new("future_publication");
    let src = r#"
use std.sync.atomics.{AtomicOrdering, AtomicU64, static_atomic_u64};
use std.task.{Future, FutureState, TaskErr};
use std.sync.{Barrier, thread};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Tracked {
    weight: u64,
}

impl Drop for Tracked {
    fn drop(*self) {
        let _ = DROPS.fetch_add(self.weight.*, AtomicOrdering.acq_rel);
    }
}

fn publish(target: *Future<Tracked>, request_cancel: bool) {
    var start = Barrier.new(3usize);
    let gate = start.ref;
    -- Both threads finish before the owner consumes the future or releases the barrier.
    let a = unsafe {
        thread.spawn_unchecked(|| -> i32 {
            let first: !TaskErr Tracked = Tracked { weight: 1u64 };
            let _ = gate.wait();
            target.complete_with(first);
            0
        })
    }! { _ => builtin.control.runtime_abort() };
    let b = unsafe {
        thread.spawn_unchecked(|| -> i32 {
            let second: !TaskErr Tracked = Tracked { weight: 10u64 };
            let _ = gate.wait();
            target.complete_with(second);
            0
        })
    }! { _ => builtin.control.runtime_abort() };
    let _ = start.wait();
    if request_cancel { target.cancel(); }
    let _ = a.join()! { _ => builtin.control.runtime_abort() };
    let _ = b.join()! { _ => builtin.control.runtime_abort() };
}

fn race(request_cancel: bool) -> i32 {
    DROPS.store(0u64, AtomicOrdering.release);
    var f = Future<Tracked>.new_pending();
    publish(f.ref, request_cancel);
    let outcome? = f.try_take() else { return 20; };
    outcome match {
        value! => {
            if value.weight != 1u64 and value.weight != 10u64 { return 21; }
            if DROPS.load(AtomicOrdering.acquire) + value.weight != 11u64 { return 22; }
        },
        error TaskErr.Cancelled => {
            if not request_cancel { return 23; }
        },
        error _ => return 24,
    };
    0
}

pub fn main() -> i32 {
    do {
        var f = Future<Tracked>.new_pending();
        if f.is_ready() or f.state() != FutureState.pending { return 1; }
        let first: !TaskErr Tracked = Tracked { weight: 1u64 };
        let second: !TaskErr Tracked = Tracked { weight: 10u64 };
        f.complete_with(first);
        f.complete_with(second);
        f.cancel();
        if DROPS.load(AtomicOrdering.acquire) != 10u64 { return 2; }
        if not f.is_ready() or f.state() != FutureState.completed { return 3; }
    };
    if DROPS.load(AtomicOrdering.acquire) != 11u64 { return 4; }

    var cancelled = Future<Tracked>.new_pending();
    cancelled.cancel();
    cancelled.cancel();
    let late: !TaskErr Tracked = Tracked { weight: 100u64 };
    cancelled.complete_with(late);
    if DROPS.load(AtomicOrdering.acquire) != 111u64 { return 5; }
    if not cancelled.is_ready() or cancelled.state() != FutureState.cancelled { return 6; }
    let result? = cancelled.try_take() else { return 7; };
    result match {
        error TaskErr.Cancelled => {},
        _ => return 8,
    };

    let initial: !TaskErr i64 = 42i64;
    var ready = Future<i64>.from_ready(initial);
    let replacement: !TaskErr i64 = 55i64;
    ready.complete_with(replacement);
    let outcome? = ready.try_take() else { return 9; };
    let value = outcome! { _ => -1i64, };
    if value != 42i64 { return 10; }

    var failed = Future<i64>.new_pending();
    let failure: !TaskErr i64 = error TaskErr.Panicked;
    failed.complete_with(failure);
    let other: !TaskErr i64 = 66i64;
    failed.complete_with(other);
    let taken? = failed.try_take() else { return 11; };
    taken match {
        error TaskErr.Panicked => {},
        _ => return 12,
    };
    if DROPS.load(AtomicOrdering.acquire) != 111u64 { return 13; }
    var i = 0usize;
    while i < 16usize {
        let rc = race(i >= 8usize);
        if rc != 0 { return rc; }
        if DROPS.load(AtomicOrdering.acquire) != 11u64 { return 25; }
        i = i + 1usize;
    }
    0
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run_output(tmp.path(), "future_publication", src, opt);
        assert_exit_zero(&out, &format!("single-assignment Future at {opt:?}"));
    }
}

// Issue 0226. Exercise the public page, slab and large allocation paths together.
const PAGE_REGIONS: &str = r#"
use std.mem.{Allocator, Layout, MimAllocator, PageAllocator};

fn resize(alloc: *A) -> i32
where A, requires A :- Allocator
{
    let large? = Layout.new(262144u64, 2097152u64) else { return 1; };
    let small? = Layout.new(65536u64, 8192u64) else { return 2; };
    let first = alloc.as(Allocator).allocate_zeroed(large) match {
        block! => block,
        error _ => return 3,
    };
    if builtin.math.bit_and(first.address(), 2097151usize) != 0 { return 4; }
    unsafe {
        if builtin.mem.raw_read(u8, first.address() + 65535usize) != 0 { return 5; }
        builtin.mem.raw_write(first.address(), 17u8);
        builtin.mem.raw_write(first.address() + 65535usize, 91u8);
        let shrunk = alloc.as(Allocator).reallocate(first, small) match {
            block! => block,
            error _ => return 6,
        };
        if builtin.math.bit_and(shrunk.address(), 8191usize) != 0 { return 7; }
        let grown = alloc.as(Allocator).reallocate(shrunk, large) match {
            block! => block,
            error _ => return 8,
        };
        if builtin.math.bit_and(grown.address(), 2097151usize) != 0 { return 9; }
        if builtin.mem.raw_read(u8, grown.address()) != 17 { return 10; }
        if builtin.mem.raw_read(u8, grown.address() + 65535usize) != 91 { return 11; }
        alloc.as(Allocator).deallocate(grown);
    }
    0
}

pub fn main() -> i32 {
    let page = resize(PageAllocator.default);
    if page != 0 { return page; }
    let layout? = Layout.new(64u64, 16u64) else { return 12; };
    let tiny = MimAllocator.default.as(Allocator).allocate(layout) match {
        block! => block,
        error _ => return 13,
    };
    unsafe { MimAllocator.default.as(Allocator).deallocate(tiny); }
    let first = resize(MimAllocator.default);
    if first != 0 { return first + 20; }
    let again = resize(MimAllocator.default);
    if again != 0 { return again + 40; }
    -- A warm large cache entry must stay intact on whole-reservation targets.
    let less? = Layout.new(131072u64, 8192u64) else { return 18; };
    let short = MimAllocator.default.as(Allocator).allocate(less) match {
        block! => block,
        error _ => return 19,
    };
    unsafe {
        MimAllocator.default.as(Allocator).deallocate(short);
        let one = std.mem.map_pages(1usize) match {
            a! => a,
            error _ => return 60,
        };
        if builtin.math.bit_and(one, std.mem.OS_PAGE_SIZE - 1usize) != 0 { return 61; }
        std.mem.unmap_pages(one, 1usize);
        let huge = builtin.mem.usize_max() - (std.mem.OS_PAGE_SIZE - 1usize);
        std.mem.map_aligned_region(huge, 2097152usize) match {
            _! => return 62,
            error .OutOfMemory => {},
            error _ => return 63,
        }
        std.mem.map_aligned_region(65536usize, 8193usize) match {
            _! => return 14,
            error .InvalidLayout => {},
            error _ => return 15,
        }
        let addr = std.mem.map_aligned_region(65536usize, 2097152usize) match {
            a! => a,
            error _ => return 16,
        };
        if builtin.math.bit_and(addr, 2097151usize) != 0 { return 17; }
        builtin.mem.raw_write(addr + 65535usize, 29u8);
        std.mem.unmap_pages(addr, 65536usize);
    }
    0
}
"#;

#[test]
fn slab_cross_thread_free_after_owner_exit() {
    let tmp = TempCaseDir::new("slab_remote");
    let src = r#"
use std.collections.Vec;
use std.mem.{Allocator, Layout, MimAllocator, RawBlock};
use std.sync.thread;

fn produce(count: usize) -> Vec<RawBlock> {
    var heap = MimAllocator {}
    let layout? = Layout.new(960u64, 64u64) else { builtin.control.runtime_abort(); };
    var blocks = Vec<RawBlock>.new();
    for i in 0usize..count {
        let block = heap.ref.as(Allocator).allocate_zeroed(layout)! {
            _ => builtin.control.runtime_abort(),
        };
        let addr = block.address();
        unsafe {
            if builtin.mem.raw_read(usize, addr) != 0usize or builtin.mem.raw_read(u8, addr + 959usize) != 0u8 {
                builtin.control.runtime_abort();
            }
            builtin.mem.raw_write(addr, i);
            builtin.mem.raw_write(addr + 959usize, 91u8);
        }
        blocks.push(block);
    }
    blocks
}

fn release(blocks: Vec<RawBlock>, parity: usize) -> i32 {
    var heap = MimAllocator {}
    let same? = Layout.new(1024u64, 64u64) else { return 1; };
    let larger? = Layout.new(1280u64, 64u64) else { return 2; };
    for i in 0usize..blocks.len() {
        let block? = blocks.get(i) else { return 3; };
        let addr = block.address();
        if builtin.math.bit_and(addr, 63usize) != 0usize { return 4; }
        unsafe {
            let resized = heap.ref.as(Allocator).reallocate(block, same)! {
                _ => builtin.control.runtime_abort(),
            };
            if resized.address() != addr { return 5; }
            let grown = heap.ref.as(Allocator).reallocate(resized, larger)! {
                _ => builtin.control.runtime_abort(),
            };
            if builtin.mem.raw_read(usize, grown.address()) != 2usize * i + parity { return 6; }
            if builtin.mem.raw_read(u8, grown.address() + 959usize) != 91u8 { return 7; }
            heap.ref.as(Allocator).deallocate(grown);
        }
    }
    0
}

fn release_odd(blocks: Vec<RawBlock>) -> i32 {
    release(blocks, 1usize)
}

pub fn main() -> i32 {
    for round in 0usize..4usize {
        -- Join the producer before splitting neighboring blocks across two consumers.
        let producer = thread.spawn_with(256usize + 2usize * round, produce)! {
            _ => builtin.control.runtime_abort(),
        };
        let blocks = producer.join()! { _ => builtin.control.runtime_abort() };
        var evens = Vec<RawBlock>.new();
        var odds = Vec<RawBlock>.new();
        for i in 0usize..blocks.len() {
            let block? = blocks.get(i) else { return 8; };
            if builtin.math.bit_and(i, 1usize) == 0usize { evens.push(block); } else { odds.push(block); }
        }
        let consumer = thread.spawn_with(odds, release_odd)! { _ => builtin.control.runtime_abort() };
        let even = release(evens, 0usize);
        let odd = consumer.join()! { _ => builtin.control.runtime_abort() };
        if even != 0 { return even; }
        if odd != 0 { return odd + 10; }
    }
    0
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run_output(tmp.path(), "slab_remote", src, opt);
        assert_exit_zero(&out, &format!("slab remote free at {opt:?}"));
    }
}

#[test]
fn page_regions_preserve_alignment_and_data_during_resize() {
    let tmp = TempCaseDir::new("page_regions");
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run_output(tmp.path(), "page_regions", PAGE_REGIONS, opt);
        assert_exit_zero(&out, &format!("page regions at {opt:?}"));
    }
}

#[test]
fn page_regions_use_matching_target_allocators() {
    let tmp = TempCaseDir::new("page_ir");
    let path = tmp.path().join("page.fl");
    fs::write(&path, PAGE_REGIONS).unwrap();
    for (target, split) in [
        ("x86_64-pc-windows-msvc", false),
        ("aarch64-unknown-linux-gnu", false),
        ("aarch64-apple-darwin", true),
        ("i686-unknown-linux-gnu", true),
        ("wasm32-wasip1", false),
    ] {
        let bytes = emit_artifact_path_fcu(
            &path,
            &sysroot_dir(),
            &tmp.path().join(".fcu_cache"),
            FcuBuildOptions {
                target_triple: Some(target.to_owned()),
                verify_modules: true,
                opt_level: OptimizationLevel::O0,
                jobs: 2,
                ..FcuBuildOptions::default()
            },
            SingleModuleArtifact::LlvmIr,
        )
        .unwrap_or_else(|e| panic!("emit {target} page IR: {e}"));
        let ir = String::from_utf8(bytes).unwrap();
        let pair = if target.contains("windows") {
            ("@VirtualAlloc(", "@VirtualFree(", "@HeapAlloc(")
        } else if target.contains("wasi") {
            ("@posix_memalign(", "@free(", "@munmap(")
        } else {
            ("@mmap(", "@munmap(", "@posix_memalign(")
        };
        let (alloc, release, forbidden) = pair;
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if target.contains("windows") && Command::new("clang").arg("--version").output().is_ok() {
            run_reservation_model(tmp.path(), &ir);
        }
        assert_eq!(
            ir.contains("large_cache_try_extend_in_place"),
            split,
            "{target} cache extension must respect the release granularity"
        );
        assert!(
            ir.contains(alloc) && ir.contains(release),
            "{target} requires {alloc} and {release}"
        );
        assert!(
            !ir.contains(forbidden),
            "{target} emitted {forbidden} for page allocations"
        );
    }
}

// Retarget the integer-only Win64 calls to a host shim. Check each MEM_RELEASE
// against a still-live VirtualAlloc base, including the reallocation paths.
// The global heap, empty slab segments and warm cache may outlive main.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn run_reservation_model(dir: &Path, ir: &str) {
    fs::write(dir.join("pages.ll"), ir).unwrap();
    fs::write(
        dir.join("model.c"),
        r#"
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

static void *live[128];
static int count, released;

uintptr_t VirtualAlloc(uintptr_t addr, size_t size, uint32_t kind, uint32_t prot) {
    if (addr || kind != 0x3000 || prot != 4 || count == 128) abort();
    void *p;
    if (posix_memalign(&p, 65536, size)) return 0;
    memset(p, 0, size);
    live[count++] = p;
    return (uintptr_t)p;
}

int VirtualFree(uintptr_t addr, size_t size, uint32_t kind) {
    if (!addr || size || kind != 0x8000) abort();
    for (int i = 0; i < count; ++i) {
        if ((uintptr_t)live[i] == addr) {
            free(live[i]);
            live[i] = NULL;
            ++released;
            return 1;
        }
    }
    abort();
}

__attribute__((destructor)) static void check(void) {
    if (released < 3) abort(); // PageAllocator and two explicit mappings.
}

int GetLastError(void) { abort(); }
int64_t GetStdHandle(int32_t tag) { abort(); }
int WriteFile(int64_t h, uintptr_t a, uint32_t n, void *p, uintptr_t o) { abort(); }
"#,
    )
    .unwrap();
    let link = Command::new("clang")
        .current_dir(dir)
        .args(["-O2", "pages.ll", "model.c", "-o", "check_release"])
        .output()
        .unwrap();
    assert_exit_zero(&link, "link the Win64 page reservation model");
    let out = Command::new(dir.join("check_release")).output().unwrap();
    assert_exit_zero(&out, "release whole reservations at the original base");
}

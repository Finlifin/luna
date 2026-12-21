//! End-to-end native execution tests for Proposal 0005 Phase 1 Tier 1 foundations:
//! - Real OS threads (`std.sync.thread.{spawn, scope, available_parallelism}`)
//! - Linux `epoll_create1` / `epoll_ctl` / `epoll_pwait` / `eventfd2` / `io_uring_setup` syscalls
//! - `std.net.TcpListener.{bind_reuseport, accept_nonblocking}` & `TcpStream`
//! - `GuardedStackPool` (`mmap` + `mprotect(PROT_NONE)` + `MADV_DONTNEED`) and
//!   `BoundedStackPool<1024usize>.new_default_slab()` under multi-threaded `.use(pool)`
//! - `fcu_elab` regressions: 64-bit struct field assignment (`s.field = 0`) and
//!   runtime `match` inside `inline if`.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu};

struct TempFcuProject {
    root: PathBuf,
    cache_dir: PathBuf,
}

impl TempFcuProject {
    fn new(tag: &str, main_source: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("luna-fcu-tier1-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("main.fl"), main_source).unwrap();
        let cache_dir = root.join(".fcu_cache");
        fs::create_dir_all(&cache_dir).unwrap();
        Self { root, cache_dir }
    }

    fn sysroot() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library")
    }

    fn build_and_run(&self, bin_name: &str, opt: OptimizationLevel) -> Output {
        let out = self.root.join(bin_name);
        build_path_fcu(
            &self.root.join("main.fl"),
            &Self::sysroot(),
            &self.cache_dir,
            &out,
            FcuBuildOptions {
                opt_level: opt,
                lto_mode: LtoMode::None,
                jobs: 1,
                ..FcuBuildOptions::default()
            },
        )
        .unwrap_or_else(|e| panic!("build_path_fcu failed for `{bin_name}`:\n{e}"));
        Command::new(&out)
            .current_dir(&self.root)
            .output()
            .unwrap_or_else(|e| panic!("failed to run `{bin_name}`: {e}"))
    }
}

impl Drop for TempFcuProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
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
fn real_os_threads_and_available_parallelism_e2e() {
    let src = r#"
use std.os.linux;
use std.sync.atomics.{AtomicOrdering, AtomicU64};
use std.sync.thread;

fn abort() -> NoReturn {
    builtin.control.runtime_abort()
}

pub fn main() -> i32 {
    -- 1. Verify available_parallelism() >= 1 via Linux sched_getaffinity.
    let cpus = thread.available_parallelism()! { _ => abort() };
    if cpus < 1usize {
        return 1;
    }

    -- 2. Verify real OS threads have distinct kernel TIDs and execute in parallel.
    let main_tid = linux.gettid();
    var shared = AtomicU64.new(0u64);
    let shared_ptr = shared.ref;

    -- SAFETY: `shared` is an `AtomicU64` outliving both joined worker threads.
    let h1 = unsafe {
        thread.spawn_unchecked(|| -> i64 {
            let _ = shared_ptr.fetch_add(10u64, AtomicOrdering.acq_rel);
            linux.gettid()
        })
    }! { _ => abort() };

    let h2 = unsafe {
        thread.spawn_unchecked(|| -> i64 {
            let _ = shared_ptr.fetch_add(20u64, AtomicOrdering.acq_rel);
            linux.gettid()
        })
    }! { _ => abort() };

    let tid1 = h1.join()! { _ => abort() };
    let tid2 = h2.join()! { _ => abort() };
    if tid1 <= 0 or tid2 <= 0 or tid1 == main_tid or tid2 == main_tid {
        return 2;
    }
    if shared.load(AtomicOrdering.acquire) != 30u64 {
        return 3;
    }

    -- 3. Verify ThreadScope auto-joins unjoined child threads before scope exit.
    var scoped_sum = AtomicU64.new(0u64);
    let scoped_ptr = scoped_sum.ref;
    thread.scope(|s: *thread.ThreadScope| -> void {
        -- SAFETY: `scoped_sum` is an `AtomicU64` outliving `thread.scope`.
        let joined = unsafe {
            s.spawn_unchecked(|| -> u64 {
                let _ = scoped_ptr.fetch_add(100u64, AtomicOrdering.acq_rel);
                7u64
            })
        }! { _ => abort() };
        let _unjoined = unsafe {
            s.spawn_unchecked(|| -> u64 {
                let _ = scoped_ptr.fetch_add(200u64, AtomicOrdering.acq_rel);
                9u64
            })
        }! { _ => abort() };
        let v = joined.join()! { _ => abort() };
        if v != 7u64 {
            abort();
        }
    });
    if scoped_sum.load(AtomicOrdering.acquire) != 300u64 {
        return 4;
    }

    -- 4. Verify 64-bit struct field assignment regression (`s.field = 0`) + inline if match.
    struct Wide {
        val: usize,
    }
    var w = Wide { val: 1311768467463790320usize };
    w.val = 0;
    if w.val != 0usize {
        return 5;
    }

    var opt_box: ?usize = 42usize;
    let opt_ptr = opt_box.ref;
    inline if build.target.is_linux() {
        let extracted = opt_ptr.* match {
            x? => x,
            null => 0usize,
        };
        if extracted != 42usize {
            return 6;
        }
    }

    0
}
"#;
    let proj = TempFcuProject::new("os-threads", src);
    let out = proj.build_and_run("os_threads_bin", OptimizationLevel::O2);
    assert_exit_zero(&out, "real_os_threads_and_available_parallelism_e2e");
}

#[test]
fn linux_epoll_eventfd_and_io_uring_probe_e2e() {
    let src = r#"
use std.os.linux;

pub fn main() -> i32 {
    let epfd_i64 = linux.epoll_create1(linux.EPOLL_CLOEXEC);
    if linux.is_syscall_err(epfd_i64) {
        return 1;
    }
    let epfd = epfd_i64'bitvec[0..32].as(i32);

    let efd_i64 = linux.eventfd2(0u32, linux.EFD_NONBLOCK + linux.EFD_CLOEXEC);
    if linux.is_syscall_err(efd_i64) {
        let _ = unsafe { linux.close(epfd) };
        return 2;
    }
    let efd = efd_i64'bitvec[0..32].as(i32);

    let magic: u64 = 1311768467463790320u64; -- 0x123456789abcdef0
    var reg_ev = linux.EpollEvent.new(linux.EPOLLIN, magic);
    let reg_rc = unsafe {
        linux.epoll_ctl(epfd, linux.EPOLL_CTL_ADD, efd, builtin.mem.ptr_addr(reg_ev.ref))
    };
    if linux.is_syscall_err(reg_rc) {
        let _ = unsafe { linux.close(efd) };
        let _ = unsafe { linux.close(epfd) };
        return 3;
    }

    var sig_val: u64 = 1u64;
    let wr = unsafe { linux.write_raw(efd, builtin.mem.ptr_addr(sig_val.ref), 8u64) };
    if wr != 8 {
        let _ = unsafe { linux.close(efd) };
        let _ = unsafe { linux.close(epfd) };
        return 4;
    }

    var out_ev = linux.EpollEvent.zeroed();
    let n = unsafe {
        linux.epoll_pwait(epfd, builtin.mem.ptr_addr(out_ev.ref), 1, 1000, 0usize, 0usize)
    };
    if n != 1 {
        let _ = unsafe { linux.close(efd) };
        let _ = unsafe { linux.close(epfd) };
        return 5;
    }
    if out_ev.data() != magic {
        let _ = unsafe { linux.close(efd) };
        let _ = unsafe { linux.close(epfd) };
        return 6;
    }
    if builtin.math.bit_and(out_ev.events(), linux.EPOLLIN) == 0u32 {
        let _ = unsafe { linux.close(efd) };
        let _ = unsafe { linux.close(epfd) };
        return 7;
    }

    let _ = unsafe { linux.close(efd) };
    let _ = unsafe { linux.close(epfd) };

    -- Probe io_uring_setup(8, zeroed 120-byte io_uring_params):
    -- Either succeeds with fd >= 0 (which we close) or returns -EPERM/-ENOSYS in restricted sandboxes.
    var params = unsafe { builtin.mem.zeroed(Array<u8, 120>) };
    let ring_fd = unsafe { linux.io_uring_setup(8u32, builtin.mem.ptr_addr(params.ref)) };
    if ring_fd >= 0 {
        let _ = unsafe { linux.close(ring_fd'bitvec[0..32].as(i32)) };
    } else if ring_fd != -1 and ring_fd != -38 and ring_fd != -13 {
        -- Unexpected errno (not EPERM=-1, ENOSYS=-38, EACCES=-13)
        return 8;
    }

    0
}
"#;
    let proj = TempFcuProject::new("epoll-uring", src);
    let out = proj.build_and_run("epoll_uring_bin", OptimizationLevel::O2);
    assert_exit_zero(&out, "linux_epoll_eventfd_and_io_uring_probe_e2e");
}

#[test]
fn tcp_reuseport_nonblocking_and_guarded_pool_multithread_e2e() {
    let src = r#"
use std.collections.Slice;
use std.net.{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std.runtime.{BoundedStackPool, GuardedStackPool};
use std.sync.thread;

fn abort() -> NoReturn {
    builtin.control.runtime_abort()
}

effect yield_val(v: u32, catch k: builtin.Continuation) -> u32;

fn coro_worker(seed: u32) -> #[yield_val] u32 {
    let a = yield_val(seed)#;
    let b = yield_val(a + 1u32)#;
    a + b
}

pub fn main() -> i32 {
    -- 1. SO_REUSEPORT: bind two listeners to the exact same loopback port!
    let bind_addr = SocketAddr.new(IpAddr.v4(Ipv4Addr.new(127u8, 0u8, 0u8, 1u8)), 0u16);
    var l1 = TcpListener.bind_reuseport(bind_addr, 128)! { _ => abort() };
    let actual_addr = l1.local_addr()! { _ => abort() };
    var l2 = TcpListener.bind_reuseport(actual_addr, 128)! { _ => abort() };

    l1.set_nonblocking(true)! { _ => abort() };
    l2.set_nonblocking(true)! { _ => abort() };

    -- Non-blocking accept with no pending peer must return null (EAGAIN).
    l1.accept_nonblocking()! { _ => abort() } match {
        _? => return 1,
        null => {},
    };

    -- Spawn client thread to connect & send 4 bytes; accept on whichever reuseport listener wins.
    let client_h = thread.spawn_with(actual_addr, |target_addr: SocketAddr| -> i32 {
        var stream = TcpStream.connect(target_addr)! { _ => abort() };
        stream.set_nodelay(true)! { _ => abort() };
        var msg = [70u8, 76u8, 85u8, 82u8];
        let s = unsafe { Slice<u8>.from_raw_parts(builtin.mem.ptr_addr(msg.ref), 4usize) };
        stream.write_all_slice(s)! { _ => abort() };
        0
    })! { _ => abort() };

    var accepted_ok = false;
    var spins: u32 = 0u32;
    while not accepted_ok and spins < 100000u32 {
        l1.accept_nonblocking()! { _ => abort() } match {
            pair? => {
                let (conn, _) = pair;
                var s_conn = conn;
                s_conn.set_nonblocking(false)! { _ => abort() };
                var buf = [0u8, 0u8, 0u8, 0u8];
                let s = unsafe { Slice<u8>.from_raw_parts(builtin.mem.ptr_addr(buf.ref), 4usize) };
                let n = s_conn.read(s)! { _ => abort() };
                if n == 4usize and buf[0].* == 70u8 and buf[3].* == 82u8 {
                    accepted_ok = true;
                }
            },
            null => {},
        };
        if not accepted_ok {
            l2.accept_nonblocking()! { _ => abort() } match {
                pair? => {
                    let (conn, _) = pair;
                    var s_conn = conn;
                    s_conn.set_nonblocking(false)! { _ => abort() };
                    var buf = [0u8, 0u8, 0u8, 0u8];
                    let s = unsafe { Slice<u8>.from_raw_parts(builtin.mem.ptr_addr(buf.ref), 4usize) };
                    let n = s_conn.read(s)! { _ => abort() };
                    if n == 4usize and buf[0].* == 70u8 and buf[3].* == 82u8 {
                        accepted_ok = true;
                    }
                },
                null => {},
            };
        }
        if not accepted_ok {
            thread.yield_now();
            spins = spins + 1u32;
        }
    }
    let client_rc = client_h.join()! { _ => abort() };
    if client_rc != 0 or not accepted_ok {
        return 2;
    }

    -- 2. Multi-threaded GuardedStackPool (mmap+mprotect+MADV_DONTNEED) & BoundedStackPool.new_default_slab!
    let t1 = thread.spawn(|| -> u32 {
        var gpool = GuardedStackPool.new(16384usize)! { _ => abort() };
        let res = (coro_worker(10u32)# {
            yield_val(v, _k) => { resume (v * 2u32); },
        }).use(gpool.ref);
        if gpool.active_slots() != 0usize {
            abort();
        }
        res
    })! { _ => abort() };

    let t2 = thread.spawn(|| -> u32 {
        var bpool = unsafe { BoundedStackPool<1024usize>.new_default_slab() }! { _ => abort() };
        let res = (coro_worker(5u32)# {
            yield_val(v, _k) => { resume (v * 2u32); },
        }).use(bpool.ref);
        if bpool.active_slots() != 0usize {
            abort();
        }
        res
    })! { _ => abort() };

    let r1 = t1.join()! { _ => abort() };
    let r2 = t2.join()! { _ => abort() };
    -- coro_worker(10): a=20, b=42 => 62; coro_worker(5): a=10, b=22 => 32
    if r1 != 62u32 or r2 != 32u32 {
        return 3;
    }

    0
}
"#;
    let proj = TempFcuProject::new("net-pools", src);
    let out = proj.build_and_run("net_pools_bin", OptimizationLevel::O2);
    assert_exit_zero(
        &out,
        "tcp_reuseport_nonblocking_and_guarded_pool_multithread_e2e",
    );
}

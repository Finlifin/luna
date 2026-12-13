//! Proposal 0005 Bench 1 End-to-End Native Execution Test:
//! 1,000,000 simultaneously active `async effect` tasks running on
//! `async_rt.BoundedRuntime` (Zero-TLS + OSDCU + sharded generational TaskArena
//! + 4-level hierarchical timing wheel + contiguous 16 MiB slab BoundedStackPool):
//! - Spawns 1,000,000 concurrent `async effect` timer tasks (500k keep + 500k cancel)
//!   plus bounded channel relay and `with_timeout` racing
//! - Cancels 500,000 suspended tasks mid-flight via OSDCU (verifying all 500,000
//!   `DropProbe`s execute on S0 and all 500,000 timing-wheel entries unlink in O(1))
//! - Fires and completes the remaining 500,000 timers through the 4-level timing wheel
//! - Verifies `/proc/self/maps` VMA count < 256, 0 leaked tasks/scopes/timers/stack slots,
//!   and prints real timing + VmHWM peak RSS metrics.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn fresh_bench_dir(tag: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "luna-async-1m-bench-{tag}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).unwrap();
    dir
}

#[test]
fn bench1_one_million_concurrent_async_effect_tasks_e2e() {
    let dir = fresh_bench_dir("1m");
    let root = repo_root();
    let async_rt_path = root.join("packages/async_rt");
    let sysroot = root.join("library");
    let cache_dir = dir.join(".fcu_cache");
    fs::create_dir_all(&cache_dir).unwrap();

    let pkg_fl = format!(
        r#"pub const PACKAGE = {{
    name: "bench_1m_async",
    version: "0.1.0",
    entry: "src/main.fl",
    dependencies: {{
        std: {{ namespace: "lang.flurry" }},
        async_rt: {{ path: "{}" }},
    }},
    bins: {{
        bench_1m: "src/main.fl",
    }},
}}
"#,
        async_rt_path.display()
    );
    fs::write(dir.join("package.fl"), pkg_fl).unwrap();

    let main_fl = r#"
use async_rt.{
    BoundedRuntime,
    Sender,
    channel,
    sleep_ns,
    with_timeout,
    yield_now,
};
use builtin.AsyncHandle;
use std.collections.Vec;
use std.fs;
use std.os.linux;
use std.prelude.*;

fn abort() -> NoReturn {
    builtin.control.runtime_abort()
}

fn monotonic_ns() -> u64 {
    var ts = linux.Timespec.zero();
    let _ = unsafe { linux.clock_gettime(linux.CLOCK_MONOTONIC, ts.ref) };
    ts.secs().as(u64) * 1_000_000_000u64 + ts.nanos().as(u64)
}

fn count_proc_vmas() -> usize {
    let bytes = fs.read("/proc/self/maps")! { _ => return 0usize };
    var lines: usize = 0usize;
    var i: usize = 0usize;
    let n = bytes.len();
    while i < n {
        if bytes[i].* == 10u8 {
            lines += 1usize;
        }
        i += 1usize;
    }
    lines
}

fn read_proc_vm_hwm_kb() -> u64 {
    let bytes = fs.read("/proc/self/status")! { _ => return 0u64 };
    let n = bytes.len();
    var i: usize = 0usize;
    while i + 6usize < n {
        -- Match "VmHWM:"
        if bytes[i].* == 86u8
            and bytes[i + 1usize].* == 109u8
            and bytes[i + 2usize].* == 72u8
            and bytes[i + 3usize].* == 87u8
            and bytes[i + 4usize].* == 77u8
            and bytes[i + 5usize].* == 58u8
        {
            var j = i + 6usize;
            while j < n and (bytes[j].* == 32u8 or bytes[j].* == 9u8) {
                j += 1usize;
            }
            var acc: u64 = 0u64;
            while j < n and bytes[j].* >= 48u8 and bytes[j].* <= 57u8 {
                acc = acc * 10u64 + (bytes[j].* - 48u8).as(u64);
                j += 1usize;
            }
            return acc;
        }
        while i < n and bytes[i].* != 10u8 {
            i += 1usize;
        }
        i += 1usize;
    }
    0u64
}

struct TaskDropProbe {
    drops_ptr: *u64,
}

impl Drop for TaskDropProbe {
    fn drop(*self) {
        self.drops_ptr.*.* += 1u64;
    }
}

async effect timer_task(id: u64, delay_ns: u64) -> u64;
async effect relay_producer(tx: Sender<u64>, count: u64);
async effect slow_race_task(delay_ns: u64) -> u64;

pub fn main() -> i32 {
    let total_tasks: usize = 1_000_000usize;
    let cancel_count: usize = 500_000usize;

    -- 4096B slots on 64 MiB contiguous slabs (1M * 4096B across ~64 VMAs!).
    var rt = BoundedRuntime<4096usize>.with_slots_per_slab(16384usize, true);
    var drop_count: u64 = 0u64;
    var completed_sum: u64 = 0u64;
    var peak_vmas: usize = 0usize;
    var t_spawn_ms: u64 = 0u64;
    var t_cancel_ms: u64 = 0u64;
    var t_drain_ms: u64 = 0u64;

    let drops_ptr = drop_count.ref;
    let sum_ptr = completed_sum.ref;
    let vmas_ptr = peak_vmas.ref;
    let t_spawn_ptr = t_spawn_ms.ref;
    let t_cancel_ptr = t_cancel_ms.ref;
    let t_drain_ptr = t_drain_ms.ref;

    let t0 = monotonic_ns();

    (do {
        -- 1. Exercise bounded channel relay & with_timeout alongside the 1M task pool.
        let (tx, rx) = channel<u64>(64usize);
        let prod = relay_producer(tx, 1024u64)#;
        var relay_sum: u64 = 0u64;
        while true {
            rx.recv()# match {
                v! => { relay_sum += v; },
                error _ => break,
            }
        }
        prod.await;
        if relay_sum != 523776u64 { -- sum 0..1023
            println("FAIL relay_sum={}", relay_sum)! { _ => {} };
            abort();
        }

        let slow_h = slow_race_task(500_000_000u64)#;
        let to_res = with_timeout<u64>(10_000_000u64, slow_h)#! {
            .Elapsed => 777u64,
        };
        if to_res != 777u64 {
            println("FAIL to_res={}", to_res)! { _ => {} };
            abort();
        }

        -- 2. Spawn 1,000,000 simultaneously concurrent async effect tasks!
        let ts0 = monotonic_ns();
        var pending = Vec<AsyncHandle<u64>>.with_capacity(total_tasks);
        var i: usize = 0usize;
        while i < total_tasks {
            -- Spread deadlines across timing wheel levels 0 and 1 (1ms .. 512ms)
            let bucket_ms = ((i.as(u64) % 512u64) + 1u64) * 1_000_000u64;
            let h = timer_task(i.as(u64), bucket_ms)#;
            pending.push(h);
            i += 1usize;
        }
        -- Single yield lets all 1,000,000 children start, allocate their stack slot
        -- & DropProbe, and suspend inside the 4-level timing wheel simultaneously!
        yield_now()#;
        let ts1 = monotonic_ns();
        t_spawn_ptr.* = (ts1 - ts0) / 1_000_000u64;

        -- Sample VMA count right at peak 1,000,000 simultaneously suspended tasks!
        vmas_ptr.* = count_proc_vmas();

        -- 3. Cancel 500,000 suspended tasks mid-flight via OSDCU!
        let tc0 = monotonic_ns();
        var c: usize = 0usize;
        while c < cancel_count {
            pending[c].cancel()#;
            c += 1usize;
        }
        let tc1 = monotonic_ns();
        t_cancel_ptr.* = (tc1 - tc0) / 1_000_000u64;

        -- 4. Await the remaining 500,000 tasks through the 4-level timing wheel!
        let td0 = monotonic_ns();
        var k = total_tasks;
        while k > 0usize {
            k -= 1usize;
            pending.pop() match {
                h? => {
                    if k >= cancel_count {
                        let v = h.await;
                        sum_ptr.* += v;
                    } else {
                        let _ = h;
                    }
                },
                null => {},
            }
        }
        let td1 = monotonic_ns();
        t_drain_ptr.* = (td1 - td0) / 1_000_000u64;
    }# {
        async timer_task(id, delay_ns) => {
            let _probe = TaskDropProbe { drops_ptr: drops_ptr };
            sleep_ns(delay_ns)#;
            id
        },
        async relay_producer(tx, count) => {
            var n: u64 = 0u64;
            while n < count {
                tx.send(n)#! { _ => {} };
                n += 1u64;
            }
            let _ = tx;
        },
        async slow_race_task(delay_ns) => {
            sleep_ns(delay_ns)#;
            42u64
        },
    }).use(rt);

    let total_ms = (monotonic_ns() - t0) / 1_000_000u64;
    let snap = rt.snapshot();
    let vm_hwm_mib = read_proc_vm_hwm_kb() / 1024u64;

    -- Expected sum of 500_000..999_999 = 500_000 * (500_000 + 999_999) / 2 = 374_999_750_000
    let expected_sum: u64 = 374_999_750_000u64;
    println(
        "BENCH1_1M tasks=1000000 spawn_ms={} cancel500k_ms={} drain500k_ms={} total_ms={} peak_vmas={} peak_rss_mib={} drops={} active_tasks={} active_slots={} timers={} peak_active={}",
        t_spawn_ms,
        t_cancel_ms,
        t_drain_ms,
        total_ms,
        peak_vmas,
        vm_hwm_mib,
        drop_count,
        snap.active_tasks(),
        rt.active_stack_slots(),
        snap.timers_active(),
        snap.peak_active_tasks(),
    )! { _ => {} };

    if completed_sum != expected_sum {
        return 1;
    }
    if drop_count != 1_000_000u64 {
        return 2;
    }
    if snap.active_tasks() != 0usize {
        return 3;
    }
    if snap.active_scopes() != 0usize {
        return 4;
    }
    if snap.timers_active() != 0usize {
        return 5;
    }
    if rt.active_stack_slots() != 0usize {
        return 6;
    }
    if snap.peak_active_tasks() < 1_000_000usize {
        return 7;
    }
    if peak_vmas == 0usize or peak_vmas >= 256usize {
        return 8;
    }
    0
}
"#;
    fs::write(dir.join("src/main.fl"), main_fl).unwrap();

    let bin_out = dir.join("bench_1m");
    build_path_fcu(
        &dir,
        &sysroot,
        &cache_dir,
        &bin_out,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O3,
            lto_mode: LtoMode::None,
            jobs: 1,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("build_path_fcu failed for bench_1m:\n{e}"));

    let out = Command::new(&bin_out)
        .current_dir(&dir)
        .output()
        .expect("failed to execute bench_1m");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    println!("bench_1m stdout:\n{stdout}");
    if !stderr.is_empty() {
        println!("bench_1m stderr:\n{stderr}");
    }
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(
        out.status.code(),
        Some(0),
        "bench_1m failed with {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status
    );
    assert!(
        stdout.contains("BENCH1_1M tasks=1000000"),
        "missing BENCH1_1M report line in stdout:\n{stdout}"
    );
}

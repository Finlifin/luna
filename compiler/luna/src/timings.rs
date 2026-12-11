//! Lightweight phase-timing instrumentation enabled via `LUNA_TIMINGS=1`.
//!
//! When disabled (default), every guard is a single `OnceLock<bool>` check with
//! zero heap allocation and no clock syscalls.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("LUNA_TIMINGS")
            .ok()
            .is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
    })
}

struct Recorder {
    process_start: Instant,
    phases: BTreeMap<&'static str, (Duration, u64)>,
}

fn recorder() -> &'static Mutex<Recorder> {
    static REC: OnceLock<Mutex<Recorder>> = OnceLock::new();
    REC.get_or_init(|| {
        Mutex::new(Recorder {
            process_start: Instant::now(),
            phases: BTreeMap::new(),
        })
    })
}

pub struct PhaseGuard {
    name: &'static str,
    start: Option<Instant>,
}

impl Drop for PhaseGuard {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            let elapsed = start.elapsed();
            if let Ok(mut rec) = recorder().lock() {
                let entry = rec.phases.entry(self.name).or_insert((Duration::ZERO, 0));
                entry.0 += elapsed;
                entry.1 += 1;
            }
        }
    }
}

/// Record a pre-measured duration in milliseconds when `LUNA_TIMINGS=1` is set.
#[inline]
pub fn record_ms(name: &'static str, ms: f64) {
    if enabled()
        && let Ok(mut rec) = recorder().lock()
    {
        let entry = rec.phases.entry(name).or_insert((Duration::ZERO, 0));
        entry.0 += Duration::from_secs_f64((ms / 1000.0).max(0.0));
        entry.1 += 1;
    }
}

/// Start timing a named compilation phase if `LUNA_TIMINGS=1` is set.
#[inline]
pub fn phase(name: &'static str) -> PhaseGuard {
    if enabled() {
        let _ = recorder();
        PhaseGuard {
            name,
            start: Some(Instant::now()),
        }
    } else {
        PhaseGuard { name, start: None }
    }
}

/// Initialize the process-start clock early if `LUNA_TIMINGS=1` is set.
#[inline]
pub fn init() {
    if enabled() {
        let _ = recorder();
    }
}

/// Print accumulated phase timings to stderr when `LUNA_TIMINGS=1` is set.
pub fn report_if_enabled() {
    if !enabled() {
        return;
    }
    let Ok(rec) = recorder().lock() else {
        return;
    };
    let total = rec.process_start.elapsed();
    let total_ms = total.as_secs_f64() * 1000.0;
    let mut rows: Vec<(&'static str, Duration, u64)> = rec
        .phases
        .iter()
        .map(|(&name, &(dur, count))| (name, dur, count))
        .collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1));
    let mut err = std::io::stderr().lock();
    let _ = writeln!(err, "\n=== LUNA_TIMINGS (total: {total_ms:.1} ms) ===");
    for (name, dur, count) in rows {
        let ms = dur.as_secs_f64() * 1000.0;
        let pct = if total_ms > 0.0 {
            (ms / total_ms) * 100.0
        } else {
            0.0
        };
        let _ = writeln!(err, "  {name:34} {ms:9.1} ms  ({pct:5.1}%)  x{count}");
    }
}

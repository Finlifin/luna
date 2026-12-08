//! Lightweight elaboration sub-phase profiler gated on `LUNA_ELAB_TIMINGS=1` or `LUNA_TIMINGS=1`.
//!
//! When disabled (default), every guard is a single `OnceLock<bool>` check with
//! zero heap allocation and no clock syscalls.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::Write;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

#[inline]
pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let check = |key: &str| {
            std::env::var(key)
                .ok()
                .map(|v| !v.is_empty() && v != "0" && v != "false")
        };
        if let Some(explicit) = check("LUNA_ELAB_TIMINGS") {
            return explicit;
        }
        check("LUNA_TIMINGS").unwrap_or(false)
    })
}

#[inline]
pub(crate) fn detail_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("LUNA_ELAB_TIMINGS")
            .ok()
            .is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
    })
}

#[inline]
pub(crate) fn slow_fns_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("LUNA_ELAB_SLOW_FNS")
            .ok()
            .is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
    })
}

struct ElabTimingState {
    depth: usize,
    root_start: Option<Instant>,
    phases: BTreeMap<&'static str, (Duration, u64)>,
    slow_fns: Vec<(&'static str, String, Duration)>,
    counters: BTreeMap<String, u64>,
}

impl ElabTimingState {
    fn new() -> Self {
        Self {
            depth: 0,
            root_start: None,
            phases: BTreeMap::new(),
            slow_fns: Vec::new(),
            counters: BTreeMap::new(),
        }
    }
}

thread_local! {
    static STATE: RefCell<ElabTimingState> = RefCell::new(ElabTimingState::new());
}

pub(crate) struct RootGuard {
    active: bool,
}

impl Drop for RootGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        STATE.with(|cell| {
            let mut state = cell.borrow_mut();
            state.depth = state.depth.saturating_sub(1);
            if state.depth == 0 {
                let total = state
                    .root_start
                    .take()
                    .map_or(Duration::ZERO, |s| s.elapsed());
                let total_ms = total.as_secs_f64() * 1000.0;
                if total_ms >= 5.0 {
                    let mut rows: Vec<(&'static str, Duration, u64)> = state
                        .phases
                        .iter()
                        .map(|(&name, &(dur, count))| (name, dur, count))
                        .collect();
                    rows.sort_by(|a, b| b.1.cmp(&a.1));
                    let mut err = std::io::stderr().lock();
                    let _ = writeln!(err, "\n=== LUNA_ELAB_TIMINGS (total: {total_ms:.1} ms) ===");
                    for (name, dur, count) in rows {
                        let ms = dur.as_secs_f64() * 1000.0;
                        let pct = if total_ms > 0.0 {
                            (ms / total_ms) * 100.0
                        } else {
                            0.0
                        };
                        let _ = writeln!(err, "  {name:38} {ms:9.1} ms  ({pct:5.1}%)  x{count}");
                    }
                    if !state.slow_fns.is_empty() {
                        state.slow_fns.sort_by(|a, b| b.2.cmp(&a.2));
                        let _ = writeln!(err, "--- Top 25 slowest functions ---");
                        for (kind, name, dur) in state.slow_fns.iter().take(25) {
                            let ms = dur.as_secs_f64() * 1000.0;
                            let _ = writeln!(err, "  [{kind:6}] {ms:8.1} ms  {name}");
                        }
                    }
                    if !state.counters.is_empty() {
                        let mut items: Vec<(&String, u64)> =
                            state.counters.iter().map(|(k, &v)| (k, v)).collect();
                        items.sort_by(|a, b| b.1.cmp(&a.1));
                        let _ = writeln!(err, "--- Top 35 diagnostic counters ---");
                        for (k, v) in items.into_iter().take(35) {
                            let _ = writeln!(err, "  {v:8}  {k}");
                        }
                    }
                }
                state.phases.clear();
                state.slow_fns.clear();
                state.counters.clear();
            }
        });
    }
}

#[inline]
pub(crate) fn root_scope() -> RootGuard {
    if !enabled() {
        return RootGuard { active: false };
    }
    STATE.with(|cell| {
        let mut state = cell.borrow_mut();
        if state.depth == 0 {
            state.phases.clear();
            state.slow_fns.clear();
            state.counters.clear();
            state.root_start = Some(Instant::now());
        }
        state.depth += 1;
    });
    RootGuard { active: true }
}

pub(crate) fn count(key: impl FnOnce() -> String) {
    if !slow_fns_enabled() {
        return;
    }
    let k = key();
    STATE.with(|cell| {
        *cell.borrow_mut().counters.entry(k).or_insert(0) += 1;
    });
}

pub(crate) fn record_fn_time(kind: &'static str, name: String, elapsed: Duration) {
    if !slow_fns_enabled() || elapsed < Duration::from_millis(5) {
        return;
    }
    STATE.with(|cell| {
        cell.borrow_mut().slow_fns.push((kind, name, elapsed));
    });
}

pub(crate) struct PhaseGuard {
    name: &'static str,
    start: Option<Instant>,
}

impl Drop for PhaseGuard {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            let elapsed = start.elapsed();
            STATE.with(|cell| {
                let mut state = cell.borrow_mut();
                let entry = state.phases.entry(self.name).or_insert((Duration::ZERO, 0));
                entry.0 += elapsed;
                entry.1 += 1;
            });
        }
    }
}

#[inline]
pub(crate) fn phase(name: &'static str) -> PhaseGuard {
    if enabled() {
        PhaseGuard {
            name,
            start: Some(Instant::now()),
        }
    } else {
        PhaseGuard { name, start: None }
    }
}

pub(crate) struct WorkerTimingsSnapshot {
    phases: BTreeMap<&'static str, (Duration, u64)>,
    slow_fns: Vec<(&'static str, String, Duration)>,
    counters: BTreeMap<String, u64>,
}

pub(crate) fn take_worker_timings() -> WorkerTimingsSnapshot {
    if !enabled() && !detail_enabled() && !slow_fns_enabled() {
        return WorkerTimingsSnapshot {
            phases: BTreeMap::new(),
            slow_fns: Vec::new(),
            counters: BTreeMap::new(),
        };
    }
    STATE.with(|cell| {
        let mut state = cell.borrow_mut();
        WorkerTimingsSnapshot {
            phases: std::mem::take(&mut state.phases),
            slow_fns: std::mem::take(&mut state.slow_fns),
            counters: std::mem::take(&mut state.counters),
        }
    })
}

pub(crate) fn merge_worker_timings(snapshot: WorkerTimingsSnapshot) {
    if snapshot.phases.is_empty() && snapshot.slow_fns.is_empty() && snapshot.counters.is_empty() {
        return;
    }
    STATE.with(|cell| {
        let mut state = cell.borrow_mut();
        for (name, (dur, count)) in snapshot.phases {
            let entry = state.phases.entry(name).or_insert((Duration::ZERO, 0));
            entry.0 += dur;
            entry.1 += count;
        }
        state.slow_fns.extend(snapshot.slow_fns);
        for (k, v) in snapshot.counters {
            *state.counters.entry(k).or_insert(0) += v;
        }
    });
}

#[inline]
pub(crate) fn detail(name: &'static str) -> PhaseGuard {
    if detail_enabled() {
        PhaseGuard {
            name,
            start: Some(Instant::now()),
        }
    } else {
        PhaseGuard { name, start: None }
    }
}

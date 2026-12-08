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

struct ElabTimingState {
    depth: usize,
    root_start: Option<Instant>,
    phases: BTreeMap<&'static str, (Duration, u64)>,
}

impl ElabTimingState {
    fn new() -> Self {
        Self {
            depth: 0,
            root_start: None,
            phases: BTreeMap::new(),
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
                }
                state.phases.clear();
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
            state.root_start = Some(Instant::now());
        }
        state.depth += 1;
    });
    RootGuard { active: true }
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

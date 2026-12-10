//! Tracks whether a formatted diagnostic has already been emitted to stderr for this CLI run.

use std::sync::atomic::{AtomicBool, Ordering};

static EMITTED: AtomicBool = AtomicBool::new(false);

pub fn reset_emitted_diagnostic() {
    EMITTED.store(false, Ordering::Relaxed);
}

pub fn mark_emitted_diagnostic() {
    EMITTED.store(true, Ordering::Relaxed);
}

pub fn has_emitted_diagnostic() -> bool {
    EMITTED.load(Ordering::Relaxed)
}

pub(crate) fn failure_summary(diag_ctx: &diagnostic::DiagnosticContext<'_>, stage: &str) -> String {
    if diag_ctx.has_errors() {
        mark_emitted_diagnostic();
    }
    diag_ctx.failure_summary(stage)
}

//! Agent-oriented CLI & MCP building blocks for `luna` (Proposal 0011).
//!
//! Provides unified structured diagnostics (`format`), modern test output
//! rendering (`test_render`), built-in diagnostic code explanations (`explain`),
//! in-memory file overlays (`overlay`), public API skeletons (`outline`),
//! semantic queries (`query`), and deep FCU inspection / macro expansion /
//! dump filtering / ad-hoc eval / deterministic rename (`inspect`).

pub mod explain;
pub mod format;
pub mod inspect;
pub mod outline;
pub mod overlay;
pub mod query;
pub mod test_render;

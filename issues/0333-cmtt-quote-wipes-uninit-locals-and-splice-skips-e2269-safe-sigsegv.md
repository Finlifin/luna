# Issue 0333: CMTT `quote` (`'(...)`) Wipes `elab.uninit_locals` While Mirroring Outer Locals and Splice Skips `E2269` — 100% Safe Uninitialized-Pointer `SIGSEGV`

- **Severity**: Sev-0 (100% safe dereference of uninitialized `undefined` pointer -> `SIGSEGV` at `-O0` and LLVM `undef` miscompilation at `-O2`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: Open on `dev@c0029b89` (`luna-s1-perf2`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/cmtt_elab.rs:192-234` (`elaborate_code_quote` mirrors outer runtime locals as `default_caller_local` ports while swapping `elab.uninit_locals` with an EMPTY `frag_uninit = FxHashSet::default()`)
  - `compiler/fcu_elab/src/cmtt_elab.rs:508-525` (`elaborate_code_splice` verifies `is_local_in_active_scope(dl)` for `default_caller_local` ports but NEVER calls `elab.check_local_initialized(dl, span)?`!)

## Authoritative Specification

- `docs/resource-management/moves-and-initialization.md`: Reading or dereferencing a variable initialized with `undefined` before definite assignment MUST be rejected (`E2269`).
- `docs/cmtt/contexts-and-substitution.md:57,147`:
  > 接入后的别名、移动、读写及清理检查仍以实际绑定为准。默认接入的方便程度不降低这些要求。

## Minimal Self-Contained Repro

### Repro — 100% safe 4-line `undefined` `*i32` dereference through CMTT `quote` + `splice` (`w98_1a_cmtt_quote_uninit_ptr_sigsegv.fl`)

```flurry
pub fn main() -> i32 {
    var p: *i32 = undefined;
    const c = '(p.*);
    ~<c>
}
```

## Expected vs Actual Output

- **Expected**: `luna check` MUST reject with `[E2269] use of uninitialized variable \`p\` (initialized with \`undefined\` and not definitely assigned before use)`.
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` -> `luna-s1-perf2`, `--sysroot library`):
  - `luna check`: **`exit 0`** (0 diagnostics!)
  - `--opt-level 0`: **`exit 139` (`SIGSEGV`)** — dereferences uninitialized stack garbage in `p`!
  - `--opt-level 2`: **`exit 232`** (LLVM `undef` UB divergence!)

## Root Cause Analysis

1. In `compiler/fcu_elab/src/cmtt_elab.rs:158-207`, `elaborate_code_quote` mirrors every outer runtime local (`p`) into `frag_locals` and records `FragmentPortEntry { fragment_local: body_idx, default_caller_local: LocalIdx(outer_idx) }`.
2. At lines `222-231`, it swaps `elab.uninit_locals` with an **empty** `FxHashSet`:
   ```rust
   let mut frag_uninit = rustc_hash::FxHashSet::default();
   ...
   std::mem::swap(&mut elab.uninit_locals, &mut frag_uninit);
   let quoted_res = elaborate_expr(exec, elab, file, quoted_expr, code_result_exp);
   ```
   Thus `p.*` inside `'(p.*)` sees `p` as initialized (zero `E2269` during quote elaboration).
3. At splice time (`cmtt_elab.rs:508-524`), `elaborate_code_splice` checks only `is_local_in_active_scope(dl)` for `default_caller_local` — **never calling `elab.check_local_initialized(dl, span)?`**! (And note that if the quote only *writes* to `p`, e.g. `'(p = x.ref)`, `default_caller_local` is still live; any read of `p` inside the spliced fragment must require `dl` to be initialized at the splice site!)

## Formal Z3 Verification

Proven in `tmp/formals/deep-audit/round-84a05d05/w98_wave38/verify_w98_soundness.py` (`T2a`/`T2b`):
- `T2a` (`SAT`): `outer_uninit = True, mirrored_as_default_port = True, checked_in_quote = False, checked_at_splice = False` yields uninitialized dereference.
- `T2b` (`UNSAT`): checking `check_local_initialized(dl)` at splice (or tracking read ports that require initialization) blocks the uninitialized read.

## Recommended Fix

In `compiler/fcu_elab/src/cmtt_elab.rs`:
- At `elaborate_code_splice` (`L508-529`), call `elab.check_local_initialized(dl, span)?;` for every `default_caller_local` (and every implicitly bound `cur_loc`) that is read by the spliced fragment (and similarly ensure `elab.uninit_locals` is not silently cleared by deferred/unexecuted quotes).

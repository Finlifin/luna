# Issue 0170: `str_match_emit` `if not matched and s == "..."` Run Lifter Ignores Prior Alias, Composite `AddressOf`, and Closure Mutation — Silent Control-Flow Miscompilation

- **Severity**: **Sev-0** (Silent Control-Flow Miscompilation in 100%-Safe Code at Both `-O0` and `-O2`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@24b55826` (`luna-s1-wave13`, `--sysroot library-s1-wave13`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/str_match_emit.rs`:
    - `extract_matched_str_if_item_rec` (`lines 1292-1300`) — only checks `self.subtree_takes_address_of(unit, then_br, matched_local)` on `then_br` alone, completely ignoring whether `matched_local` (or `key_local`) had its address taken **earlier in the function** (or was captured by a closure) before the `if not matched` run!
    - `subtree_takes_address_of` (`lines 1365-1439`) — incomplete AST/IIR walker (also called by `digit_chunk_emit.rs:1526-1528`!) that omits `Closure`, `Record`, `AnonRecord`, `Tuple`, `Array`, `Variant`, `WritePtr`, `EffectHandle`, `EffectRequest`, `OptionalPresent`, `ErrorWrap`, `PtrField`, `Field`, `AnonField`, `DropCall`, etc., so even `AddressOf(Local(matched))` **inside** `then_br` wrapped in a struct/tuple/closure is silently missed!
    - `then_branch_sets_matched_true_once` (`lines 1311-1357`) — assumes no call, write, closure, effect, or `Drop` inside `then_br` can reset `matched_local` via an existing pointer alias or closure capture!

---

## 1. Authoritative Specification Citations

1. `docs/statements-and-expressions/` (Sequential statement execution & mutable local aliasing):
   - Sequential `if` statements in a block execute strictly in source order; each `if not matched and s == "..."` condition must observe the live runtime values of `matched` and `s` after all side effects (including mutations through pointers, closures, or destructors) of preceding statements.
2. Optimization soundness contract (`AGENTS.md` §1):
   - Lifting consecutive `if not matched and s == "lit"` statements into a single mutually-exclusive `switch` (`emit_matched_str_run`) is sound **only** if `matched` is proven never reset to `false` by any execution of `then_br` (including indirect writes through any alias or closure capture created anywhere in the unit).

---

## 2. Minimal Self-Contained Repro (100% Safe — 3 Independent Vectors)

Saved at `tmp/formals/deep-audit/round-84a05d05/w44/w44_4a_str_matched_alias.fl`:
```flurry
struct RefBox {
    p: *bool,
}

-- Vector A: `mp` aliases `matched` BEFORE the `if not matched` run!
fn dispatch_alias(s_in: str) -> i32 {
    var matched: bool = false;
    var s: str = s_in;
    var out: i32 = 0;
    let mp: *bool = matched.ref;
    if not matched and s == "a" {
        matched = true;
        out = out + 10;
        mp.* = false;
        s = "b";
    }
    if not matched and s == "b" {
        matched = true;
        out = out + 32;
    }
    out
}

-- Vector B: `matched.ref` taken INSIDE `then_br` wrapped in a `Record`!
fn dispatch_record_ref(s_in: str) -> i32 {
    var matched: bool = false;
    var s: str = s_in;
    var out: i32 = 0;
    if not matched and s == "a" {
        matched = true;
        out = out + 10;
        let b = RefBox { p: matched.ref };
        b.p.* = false;
        s = "b";
    }
    if not matched and s == "b" {
        matched = true;
        out = out + 32;
    }
    out
}

-- Vector C: closure captures `matched` and resets it to `false` when called!
fn dispatch_closure_reset(s_in: str) -> i32 {
    var matched: bool = false;
    var s: str = s_in;
    var out: i32 = 0;
    let reset = || { matched = false; };
    if not matched and s == "a" {
        matched = true;
        out = out + 10;
        reset();
        s = "b";
    }
    if not matched and s == "b" {
        matched = true;
        out = out + 32;
    }
    out
}

fn main() -> i32 {
    let a: i32 = dispatch_alias("a");
    let b: i32 = dispatch_record_ref("a");
    let c: i32 = dispatch_closure_reset("a");
    if a == 42 and b == 42 and c == 42 {
        return 42;
    }
    a + b + c
}
```

---

## 3. Observed vs Expected Output & Generated LLVM IR

Commands run against `tmp/formals/deep-audit/luna-current` (`sound/fixes@24b55826`) with `--sysroot tmp/formals/deep-audit/library-s1-wave13`:
- **Expected**: Each of `dispatch_alias("a")`, `dispatch_record_ref("a")`, and `dispatch_closure_reset("a")` executes BOTH `if` bodies (`10 + 32 = 42`), so `main()` exits with **`42`**.
- **Actual**: **`O0=30 | O2=30`** (`10 + 10 + 10 = 30`) — **ALL THREE** functions silently skip the second `if` statement at both `-O0` and `-O2`!
- **LLVM IR evidence**: All three functions emit `str_mrun_disp_0` / `str_arm0_4` / `str_arm1_5` / `str_mrun_done_1`, routing arm 0 directly to `str_merge_2 -> str_mrun_done_1` and bypassing arm 1 completely!

---

## 4. Formal Z3 Proof

Script: `tmp/formals/deep-audit/round-84a05d05/w44/verify_w44_soundness.py`:
- **`[PASS 4 - 0170 str_match_emit Alias Miscompile SAT]`**: `s_init="a", matched_init=False, arm0_resets_matched=True, arm0_sets_s_to_b=True` yields `out_scalar = 42 != out_dag = 10`.

---

## 5. Root Cause Analysis

1. **Local-only check instead of whole-unit escape/capture check**:
   - `extract_matched_str_if_item_rec` (`str_match_emit.rs:1298`) checks `self.subtree_takes_address_of(unit, then_br, matched_local)` solely inside `then_br`. Any `matched.ref` taken before the `if` run (Vector A) or any closure capturing `matched` by reference/mutable capture (Vector C) escapes the check completely.
2. **Incomplete `subtree_takes_address_of` walker**:
   - `str_match_emit.rs:1365-1439` has a catch-all `_ => {}` at line 1435 that silently skips `Closure` captures, `Record`, `AnonRecord`, `Tuple`, `Array`, `Variant`, `WritePtr`, `ReadPtr`, `OptionalPresent`, `ErrorWrap`, `EffectHandle`, `EffectRequest`, `Field`, `PtrField`, etc.
   - Because `digit_chunk_emit.rs:1526-1528` also calls `subtree_takes_address_of`, that same incomplete walker weakens alias protection there too.

---

## 6. Recommended Fix

1. **Whole-unit escape & capture check for `matched_local` (and `key_local`)**:
   - Scan the entire `IirUnit` (`0..unit.ops.len()`) — or precompute an `escaped_or_captured_locals: FxHashSet<LocalIdx>` alongside `immutable_locals` in `FnEmitCtx` — marking any local that appears in:
     - `IirInstView::AddressOf(inner)` (walking through `Field` / `AnonField` / `Index` to the root `Local`), OR
     - `IirInstView::Closure { captures, .. }` (both `capture.source_local` and any `AddressOf` inside `capture.initializer`), OR
     - `IirInstView::EffectHandle` handler captures/arms!
   - Reject lifting `emit_matched_str_run` whenever `matched_local` is in `escaped_or_captured_locals`!
2. **Make `subtree_takes_address_of` (or whole-unit scan) exhaustive**:
   - Either replace `subtree_takes_address_of` with a flat scan over `unit.ops` (impossible to miss any wrapper variant!) or reuse a shared exhaustive IIR child visitor (`visit_inst_children`) with no `_ => {}` catch-all.
3. Also verify `then_branch_sets_matched_true_once` rejects any `EffectRequest` or indirect jump inside `then_br` that could re-enter or mutate `matched_local` via a handler when `matched_local` is captured.

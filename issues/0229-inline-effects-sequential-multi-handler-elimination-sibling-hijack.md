# Issue 0229: `inline_effects` Sequential Multi-Handler Elimination Causes Sibling Handler Hijacking (100%-Safe Silent Miscompilation)

- **Severity**: **Sev-0 (100%-Safe Silent Semantic Miscompilation at Both `-O0` and `-O2`)**
- **Status**: Resolved (checked closedness against the original `comp_id`, applied fixed-point sibling non-interference check against remaining handlers, and eliminated closed handlers in a single simultaneous pass)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/inline_effects.rs:355-370` (`RewriteCtx::rewrite_tree` — sequential per-handler `eliminate_handler_requests` loop over `new_handlers`)
- **Authoritative Citations**:
  - `docs/algebraic-effect-and-delimited-continuation/algebraic-effect.md` (handler arms of a multi-handler `expr# { eff_a => ..., eff_b => ... }` execute in the enclosing context outside that `EffectHandle`, never under sibling handlers in the same block)
  - `docs/algebraic-effect-and-delimited-continuation/effect-abi.md` (closed `inline effect` elimination must preserve exact handler scoping)

---

## Summary

When a single `EffectHandle` handles multiple `inline effect` operations (e.g. `eff_a` and `eff_b`), `compiler/fcu_iir/src/inline_effects.rs:355-370` eliminates them **sequentially one after another on the mutated `comp_id`**:

```rust
for hd in new_handlers {
    if hd.abi == EffectAbi::Direct
        && hd.is_inline
        && self.is_handler_closed(comp_id, hd.op_decl)
    {
        let eliminated_comp = self.eliminate_handler_requests(comp_id, &hd);
        comp_id = eliminated_comp;
        self.stats.handlers_eliminated += 1;
        *self.changed = true;
    } else {
        remaining_handlers.push(hd);
    }
}
```

If `eff_a`'s handler arm performs `eff_b()#` (which by algebraic effect semantics MUST be dispatched to an **outer enclosing** `eff_b` handler, NOT to the sibling `eff_b` handler in the same `EffectHandle`):
1. Iteration 1 (`hd = eff_a`) replaces `eff_a()#` inside `comp_id` with `eff_a`'s inlined arm body (which contains `eff_b()#`).
2. Iteration 2 (`hd = eff_b`) runs `eliminate_handler_requests(comp_id, &eff_b)` on the **already-rewritten `comp_id`**, mistaking the `eff_b()#` inside `eff_a`'s inlined arm for a request originating from `comp()` and **hijacking it into the sibling `eff_b` handler**!

---

## Minimal Self-Contained Repro

`w72_4a_sibling_handler_hijack.fl`:
```flurry
inline effect eff_a() -> void;
inline effect eff_b() -> void;

inline fn body_ab() -> #eff_a #eff_b void {
    eff_a()#;
}

-- Inner handler handles BOTH `eff_a` and `eff_b`.
-- `eff_a`'s arm performs `eff_b()#` which MUST hit the OUTER `eff_b` handler (+100),
-- NEVER the sibling `eff_b` handler (+1)!
inline fn inner_handle(out: *i32) -> #eff_b void {
    body_ab()# {
        eff_a() => {
            eff_b()#;
            resume ()
        },
        eff_b() => {
            out.* = out.* + 1;
            resume ()
        },
    };
}

pub fn main() -> i32 {
    var out: i32 = 0;
    inner_handle(out.ref)# {
        eff_b() => {
            out = out + 100;
            resume ()
        },
    };
    -- Expected: out == 100 -> exit 0!
    -- Actual (sibling hijack): out == 1 -> exit 1!
    if out == 100 { 0 } else { out }
}
```

---

## Exact Expected vs Actual Output

Commands:
```bash
luna check --sysroot library w72_4a_sibling_handler_hijack.fl
luna build --opt-level 0 --sysroot library -o /tmp/w72_4a_o0 w72_4a_sibling_handler_hijack.fl && /tmp/w72_4a_o0
luna build --opt-level 2 --sysroot library -o /tmp/w72_4a_o2 w72_4a_sibling_handler_hijack.fl && /tmp/w72_4a_o2
```

- **Expected**: `CHECK_RC=0`, `B0_RC=0`, `R0_RC=0` (`out == 100`), `B2_RC=0`, `R2_RC=0` (`out == 100`).
- **Actual**: `CHECK_RC=0`, `B0_RC=0`, **`R0_RC=1` (`out == 1`)**, `B2_RC=0`, **`R2_RC=1` (`out == 1`)** — sibling `eff_b` hijacked the request from `eff_a`'s arm!

---

## Formal Z3 SMT Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w72_wave12/verify_w72_soundness.py`:
- `[0229 Sibling Handler Hijacking] SAT`: `spec_out=100 vs impl_out=1`.

---

## Root Cause Analysis

Eliminating `new_handlers` sequentially in a `for hd in new_handlers` loop conflates requests originally inside `comp_id` with requests introduced by splicing earlier sibling handler arms into `comp_id`. In addition, note that the same sequential bug can also corrupt `is_handler_closed(comp_id, hd.op_decl)` for a later handler `hd` if an earlier handler arm performs an indirect call or outer effect, or if a handler arm for `eff_a` handles/shadows `eff_b`.

---

## Recommended Fix

1. Check `is_handler_closed` for all candidate `Direct` + `is_inline` handlers against the **original** `comp_id` before any handler arm is spliced in.
2. Perform **simultaneous single-pass elimination** (`eliminate_handlers_simultaneously(comp_id, &eliminated_handlers)`): walk `comp_id` once; at each `EffectRequest` matching any handler in `eliminated_handlers`, rewrite its arguments recursively first, then splice the matching handler's cloned arm body **without** recursively rewriting that spliced arm body against any sibling in `eliminated_handlers`!
3. Add regression tests where a multi-handler `EffectHandle { eff_a => { eff_b()#; ... }, eff_b => ... }` is nested inside an outer `eff_b` handler (in both orders: `eff_a` before `eff_b` and `eff_b` before `eff_a`) at both `-O0` and `-O2`.

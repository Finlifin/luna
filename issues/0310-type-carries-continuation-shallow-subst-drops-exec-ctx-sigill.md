# Issue 0310: `type_carries_continuation` Performs Only Shallow `Bound` Substitution (and Misses `Array`), Dropping `ptr %ctx` on Generic Continuation Wrappers — `SIGILL` Crash at `-O0` and `-O2`

- **Severity**: Sev-0 (Functions taking nested/compound generic types containing `builtin.Continuation` omit hidden `ptr %ctx`, silently losing caller's enclosing effect handlers and crashing with `SIGILL (132)` at both `-O0` and `-O2` upon resuming the continuation)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `a68d3be2`. Originally: Open on `luna-s1-upstream1` (`dev@6db02240`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/unit.rs:3516-3572` (`type_carries_continuation`: `subst` at lines 3542-3547 only replaces top-level `TermData::Bound { index, .. }` and leaves nested `Bound` inside `Nominal`, `Optional`, `Tuple`, `Record`, `ErrorResult` unsubstituted; `TermData::Array` is also completely unhandled)

## Authoritative Specification
- `docs/algebraic-effect-and-delimited-continuation/index.md` & `docs/proposal/0004-zero-tls-effect-abi-and-osdc-unwinding.md`:
  - Any function receiving a `builtin.Continuation` value — whether directly or stored inside a generic struct/enum/optional/tuple/array — MUST receive the caller's Zero-TLS execution context `ptr %ctx` so that resuming the continuation preserves enclosing effect handlers.

## Minimal Self-Contained Repro (`w92_2d_cont_nested_generic.fl`)
```flurry
use builtin.Continuation;

struct Inner where U {
    k: U,
}

struct Outer where T {
    inner: Inner<T>,
}

effect enum Yield {
    yield_val(x: i32, catch k: Continuation) -> i32,
}

effect enum OuterEff {
    get_secret() -> i32,
}

fn work() -> #[Yield, OuterEff] i32 {
    let a = Yield.yield_val(5);
    let b = OuterEff.get_secret();
    a + b
}

^attrs.compilation.inline_never
fn resume_direct(k: Continuation) -> i32 {
    var arg: i32 = 10;
    var out: i32 = 0;
    let _ = unsafe { k.resume_raw(builtin.mem.ptr_addr(arg.ref), builtin.mem.ptr_addr(out.ref)) };
    out
}

^attrs.compilation.inline_never
fn resume_nested(w: Outer<Continuation>) -> i32 {
    let k = w.inner.k;
    var arg: i32 = 10;
    var out: i32 = 0;
    let _ = unsafe { k.resume_raw(builtin.mem.ptr_addr(arg.ref), builtin.mem.ptr_addr(out.ref)) };
    out
}

fn run_test(use_nested: bool) -> i32 {
    ((work()# {
        Yield.yield_val(x, k) => {
            if use_nested {
                resume_nested(Outer<Continuation> { inner: Inner<Continuation> { k: k } })
            } else {
                resume_direct(k)
            }
        },
    })# {
        OuterEff.get_secret() => 32,
    })
}

fn main() -> i32 {
    let d = run_test(false);
    let n = run_test(true);
    if d == 42 and n == 42 { 0 } else { d * 100 + n }
}
```

## Exact Expected vs Actual Output (`luna-s1-upstream1`, `dev@6db02240`)
Commands:
```bash
luna-s1-upstream1 dump --emit llvm w92_2d_cont_nested_generic.fl --sysroot library-s1-upstream1 | grep 'define.*resume_'
luna-s1-upstream1 build w92_2d_cont_nested_generic.fl --sysroot library-s1-upstream1 --opt-level 0 -o w92_2d_o0 && ./w92_2d_o0
luna-s1-upstream1 build w92_2d_cont_nested_generic.fl --sysroot library-s1-upstream1 --opt-level 2 -o w92_2d_o2 && ./w92_2d_o2
```
- **Expected**: Both `resume_direct` and `resume_nested` take trailing `ptr %ctx`; both `d` and `n` evaluate to `42`; `main()` exits `0` at `-O0` and `-O2`.
- **Actual**:
  - `luna check`: exit `0`
  - Emitted LLVM IR:
    ```llvm
    define fastcc i32 @resume_direct(ptr %0, ptr %1) #1         ; HAS ptr %ctx -> returns 42!
    define fastcc i32 @resume_nested({ { ptr } } %0) #1         ; MISSING ptr %ctx!!
    ```
  - `--opt-level 0` execution: **`SIGILL` (exit `132`, `Illegal instruction`)**!
  - `--opt-level 2` execution: **`SIGILL` (exit `132`, `Illegal instruction`)**!

## Root Cause Analysis
In `compiler/fcu_iir/src/unit.rs:3538-3568`:
```rust
TermData::Nominal { decl, args } => {
    let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
        continue;
    };
    let subst = |ft: TermId| match fcu.pool.view(ft) {
        TermData::Bound { index, .. } => {
            args.get(index as usize).copied().unwrap_or(ft)
        }
        _ => ft,
    };
    for pair in fcu.pool.extra_slice(hdr.fields).chunks_exact(2) {
        pending.push(subst(TermId(pair[1])));
    }
    ...
}
```
1. `subst` only handles top-level `TermData::Bound { index, .. }`. For `Outer<Continuation>` whose field `inner` has template type `Nominal(Inner, [Bound(0)])` — or for `WrapOpt<Continuation>` (`?Bound(0)`), `WrapPair<Continuation>` (`Tuple(Bound(0), i32)`), `MaybeUninit<Continuation>` (`MaybeUninitStorage<Bound(0)>`), or generic enum payloads — `subst` returns the unsubstituted compound term containing `Bound(0)`!
2. When `pending` subsequently visits `Inner<Bound(0)>`, `Bound(0)` resolves to `Bound(0)` rather than `Continuation`, so `type_carries_continuation` returns `false`.
3. In addition, `TermData::Array { elem, .. }` is missing from the `match` arms at `unit.rs:3529-3568`, so fixed arrays `[Continuation; N]` also return `false`.
4. Because `unit_takes_exec_ctx` returns `false` for `resume_nested`, `resume_nested` drops caller's `%ctx` and allocates a brand-new empty `%root_exec_ctx`; when the resumed continuation invokes `OuterEff.get_secret()`, the handler lookup fails and traps with `SIGILL`.
5. **Fix**: Carry an active substitution environment `(TermId, SmallVec<[TermId; 4]>)` (or recursively substitute `Bound` indices through `Nominal` args, `Optional`, `Tuple`, `Record`, `Array`, `ErrorResult`) in `type_carries_continuation`, and add `TermData::Array { elem, .. }` traversal.

## Formal Verification (`verify_w92_soundness.py`)
- **SAT (bug)**: `field_depth >= 1` (`Outer<Continuation>` with `inner: Inner<T>`) with `arg_is_cont=True` yields `true_carries_cont=True` vs `buggy_carries_cont=False`.
- **UNSAT (fix)**: Full recursive generic substitution + `Array` handling makes `type_carries_continuation` exact at arbitrary generic nesting depth.

# Issue 0094: Match Decision DAG Serves Stale `view_caches` Across Mutating Guards (`SIGSEGV` / O0-vs-O2 Miscompilation / Tag Confusion) & `NoReturn` Variant PHI LLVM ICE

- **Severity**: Sev-0 (100%-Safe `SIGSEGV`, O0-vs-O2 Miscompilation, Tag/Payload Confusion, Heap UAF + LLVM Verifier ICE)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@5992ce01`, `luna-s1-w12`, `--sysroot tmp/formals/deep-audit/library-s1-w12`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/match_dag_emit.rs:126-150, 217-243, 1327-1380, 1722-2090` (`view_caches` allocated once per match, never invalidated on `GuardCheck::on_fail`, and `Switch` commits before `GuardCheck`)
  - `compiler/fcu_elab/src/patterns.rs:4967-4975` (`ListObservationMode::StableProtocol` / `StableVariantPatternView` DAG compilation with arbitrary side-effecting guards)
  - `compiler/fcu_iir/src/match_dag_emit.rs` (`NoReturn` payload arm emits `zeroinitializer` into non-void `%match_res = phi ...`)
- **Formal Z3 Proof**: `tmp/formals/deep-audit/round-84a05d05/verify_w11_soundness.py` (`0094/DR-0010-buggy` SAT / `0094/DR-0010-fixed` UNSAT)
- **Design Review Cross-Reference**: See `tmp/flurry-design-review/DR-0010-stable-pattern-view-safe-marker-and-list-element-safety.md` for the spec-level stability contract of `Stable*PatternView` vs mutating guards.

## Authoritative `docs/` Citations

- `docs/control-flow/pattern-matching/index.md` (L842, L955-L969): Pattern matching MUST preserve sequential arm semantics and memory safety when a guard fails (`on_fail`) and falls through to subsequent arms; Decision DAG caching (`CompactViewCall`) is an optimization that MUST NOT observe stale lengths/tags after a failing guard mutates backing state, nor cause OOB reads, tag/payload confusion, or O0-vs-O2 divergence.
- `docs/type/primitives.md`: `NoReturn` is the uninhabited bottom type coercible to any expected result type `T`; matching an arm whose body produces `NoReturn` MUST terminate/diverge cleanly rather than failing LLVM verification.

## Root Cause Analysis

### Part A: Stale `view_caches` and Pre-Guard `Switch` Decisions Across `GuardCheck`

In `compiler/fcu_iir/src/match_dag_emit.rs:126-150`, the Decision DAG emitter allocates one lazy cache slot (`dag_vc_flg*`, `dag_vc_val*`) per `ViewCallKey` at match entry. When lowering `CompactDagNodeView::Switch` (`ListLen`, `VariantTag`, etc.), the DAG executes the view call once, stores the result in `view_caches`, and branches into a subtree specialized for that observed length/tag.

When a `CompactDagNodeView::GuardCheck` (`match_dag_emit.rs:217-243`) executes `arms[ai].guard` and evaluates to `false`, the DAG:
1. **Never invalidates `view_caches`** (`dag_vc_flg*` remain `1`!).
2. **Branches directly to `on_fail` INSIDE the already-specialized `Switch` subtree** (e.g. assuming `len == 2` or `tag == .a` STILL holds after the guard ran!).

If the guard mutates the backing storage observed by the view — even through a completely `Copy` handle that is itself never moved or mutated (the exact canonical `NodeIndex<ir>` SoA design!) or on built-in `Vec<i32>`:
- **`VecHandle` (`StableListPatternView`, `p3e`)**: Arm 1 `[_, _]` observes `len == 2` (cached); guard replaces `h.v.* = Vec<i32>.new()` (freeing the old buffer and setting `raw_addr = 0, raw_len = 0`) and returns `false`. `on_fail` jumps straight into Arm 2 `[a, b]`, which calls `list_pattern_view_get_element(0)` on the **NULL** buffer!
  - At **`-O0`**: crashes with **`SIGSEGV (-11)`**.
  - At **`-O2`**: LLVM proves Arm 2 loads from `ptr null` (UB), replaces Arm 2 with `unreachable`, and **miscompiles the match to return `77`**!
- **`NodeHandle` (`StableVariantPatternView`, `p3c`)**: Arm 1 `.a(_)` observes `tag == MyTag.a` (cached); guard mutates `h.ir.t.* = MyTag.b; h.ir.x.* = 50;` and returns `false`. `on_fail` jumps straight into Arm 2 `.a(v)` even though `h.ir.t.* == MyTag.b` — returning `50` instead of `150` (tag/payload confusion!).
- **Built-in `Vec<i32>` direct match (`p2d`)**: Guard calls `v.clear(); v.shrink_to_fit();` and reallocates/poisons the freed slab; Arm 2 `[a, b]` reuses stale `len == 2` and reads freed heap memory, returning **O0 `33` vs O2 `5`** instead of `77`!

### Part B: `NoReturn` Enum Variant Arm Produces Malformed LLVM PHI (`p10c`)

When a match arm binds a `NoReturn` payload (`.impossible(n) => n`) and returns `n` as the arm value for an `i32`-typed `match`, `match_dag_emit.rs` fails to recognize that the `NoReturn` value terminates the arm (or lowers `NoReturn` to `PhysicalLlvmType::Void` -> `zeroinitializer`) and feeds `zeroinitializer` into `%match_res = phi i32 [ %load_2, %dag_arm0_4 ], [ zeroinitializer, %dag_arm1_5 ]`, crashing LLVM module verification at both O0 and O2.

## Minimal Self-Contained Repros

### Repro A1: `Copy` Handle + `StableListPatternView` Guard → O0 `SIGSEGV`, O2 `77` (`p3e_list_view_ptr_guard_sigsegv.fl`)

```flurry
use std.prelude.*;
use builtin.{ListPatternView, StableListPatternView};

pub struct VecHandle {
    v: *Vec<i32>,
}
derive Clone, Copy for VecHandle;

impl ListPatternView for VecHandle {
    assoc Element: Type = i32;
    assoc Rest: Type = Slice<i32>;

    fn list_pattern_view_get_len(*self) -> usize { self.v.*.len() }
    fn list_pattern_view_get_element(*self, comptime index: usize) -> i32 {
        self.v.*.as(ListPatternView).list_pattern_view_get_element(index)
    }
    fn list_pattern_view_rest(*self, comptime start: usize) -> Slice<i32> {
        self.v.*.as(ListPatternView).list_pattern_view_rest(start)
    }
}

impl StableListPatternView for VecHandle {}

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(10);
    v.push(20);
    let h = VecHandle { v: v.ref };
    h match {
        [_, _] if do {
            h.v.* = Vec<i32>.new();
            false
        } => 1,
        [a, b] => a + b,
        _ => 77,
    }
}
```

### Repro A2: `Copy` Handle + `StableVariantPatternView` Tag Confusion (`p3c_via_h_ir.fl`)

```flurry
use builtin.{VariantPatternView, StableVariantPatternView};

pub enum MyTag { a, b }
derive Clone, Copy, Eq for MyTag;

pub struct IR { t: MyTag, x: i32 }
pub struct NodeHandle { ir: *IR }
derive Clone, Copy for NodeHandle;

pure comptime fn node_view(tag: Symbol) -> Type {
    tag match { .a => i32, .b => i32, _ => NoReturn }
}

impl VariantPatternView for NodeHandle {
    assoc Tag: Type = MyTag;
    assoc View: pure comptime fn(Symbol) -> Type = node_view;
    fn variant_pattern_view_tag(*self) -> MyTag { self.ir.*.t.* }
    fn variant_pattern_view_payload(*self, comptime tag: Symbol) -> View(tag) {
        inline if tag is do { .a => self.ir.*.x.*, _ => self.ir.*.x.* + 100 }
    }
}
impl StableVariantPatternView for NodeHandle {}

pub fn main() -> i32 {
    var ir = IR { t: MyTag.a, x: 5 };
    let h = NodeHandle { ir: ir.ref };
    h match {
        .a(_) if do { h.ir.t.* = MyTag.b; h.ir.x.* = 50; false } => 1,
        .a(v) => v,
        .b(v) => v,
    }
}
```

### Repro A3: Built-in `Vec<i32>` Match Guard Heap UAF (`p2d_vec_guard_poison_uaf.fl`)

```flurry
use std.prelude.*;

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(10);
    v.push(20);
    v match {
        [_, _] if do {
            v.clear();
            v.shrink_to_fit();
            var p1 = Vec<i32>.with_capacity(4usize);
            p1.push(44); p1.push(55); p1.push(44); p1.push(55);
            var p2 = Vec<i32>.with_capacity(4usize);
            p2.push(44); p2.push(55); p2.push(44); p2.push(55);
            let _ = p1.len() + p2.len();
            false
        } => 1,
        [a, b] => a + b,
        _ => 77,
    }
}
```

### Repro B: `NoReturn` Enum Variant LLVM Verifier ICE (`p10c_enum_never_variant.fl`)

```flurry
pub enum OnlyA {
    a(i32),
    impossible(NoReturn),
}

pub fn main() -> i32 {
    let x = OnlyA.a(42);
    let sz = Type.size_of(OnlyA);
    let v = x match {
        .a(n) => n,
        .impossible(n) => n,
    };
    if v == 42 { sz.as(i32) } else { 99 }
}
```

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current --sysroot tmp/formals/deep-audit/library-s1-w12 --cache-dir tmp/formals/deep-audit/cache-s1-w12`:

- **Repro A1 (`p3e_list_view_ptr_guard_sigsegv.fl`)**:
  - **Expected**: Guard mutates `*h.v` to empty `Vec`; subsequent arms re-observe `len == 0` and take `_ => 77` cleanly at BOTH O0 and O2 (or compiler rejects mutating observed state inside a guard).
  - **Actual**: `check rc=0`; **O0 crashes with `SIGSEGV (-11)`**; **O2 exits `77`** (LLVM O2 IR emits `unreachable` for `dag_arm1` after proving NULL load UB!).
- **Repro A2 (`p3c_via_h_ir.fl`)**:
  - **Expected**: Re-observes `h.ir.t.* == MyTag.b` and returns **`150`** (or rejects guard mutation).
  - **Actual**: `check rc=0`; **O0 exits `50`**, **O2 exits `50`** (wrong arm `.a(v)` executed on `.b` value!).
- **Repro A3 (`p2d_vec_guard_poison_uaf.fl`)**:
  - **Expected**: Returns **`77`** (or rejects guard mutation on active scrutinee `v`).
  - **Actual**: `check rc=0`; **O0 exits `33`**, **O2 exits `5`** (divergent freed-heap reads!).
- **Repro B (`p10c_enum_never_variant.fl`)**:
  - **Expected**: Builds cleanly at O0 and O2, emitting `unreachable` for the `.impossible(n)` arm and returning `size_of(OnlyA)`.
  - **Actual**: `check rc=0`; `build --opt-level 0` and `--opt-level 2` BOTH crash with exit code `1`:
    ```text
    luna: error: CGU `pkg6_mod0_s0` direct LLVM-C emission failed: (emit-error sink "LLVM module verification failed (pre-opt): PHI node operands are not the same type as the result!
      %match_res = phi i32 [ %load_2, %dag_arm0_4 ], [ zeroinitializer, %dag_arm1_5 ]
    ")
    ```

## Recommended Fix

1. **Decision DAG guard safety**: Whenever a `match` contains an impure guard (purity `< P3`, i.e., may write memory through pointers, outer locals, or effects) alongside any custom pattern view (`ListPatternView`, `VariantPatternView`, `RangePatternView`, `ConcatPatternView`, `StructPatternView`, `MapPatternView`), do **not** assume pre-guard view observations remain valid on `GuardCheck::on_fail`: either disable cross-guard DAG specialization / fall back to sequential arm testing for arms following an impure guard, or clear `view_caches` and re-dispatch from fresh observations on `on_fail`.
2. **Direct scrutinee mutation in guards**: Ensure `fcu_verify` treats the match scrutinee `v` as actively borrowed/frozen across all pattern evaluations and guards (preventing `v.clear(); v.shrink_to_fit()` inside a guard from freeing the backing storage of `v` while subsequent arms match `v`).
3. **`NoReturn` arm termination**: When an arm's value expression has type `TermId::NEVER` (or binds a `NoReturn` pattern variable), emit `unreachable` (setting `ctx.terminated = true`) instead of adding a `zeroinitializer` incoming edge to the match merge `phi`.

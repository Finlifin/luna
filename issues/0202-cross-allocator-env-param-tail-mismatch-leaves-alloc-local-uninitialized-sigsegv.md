# Issue 0202: Cross-Allocator `lower.rs` Env-Param `tail` Fallback Mis-Maps Receiver Allocator to Static Method Allocator, Leaving `alloc` Local Uninitialized (`O0=139` `SIGSEGV`, `O2=99` UB)

- **Severity**: Sev-0 (Live hardware `SIGSEGV` at `-O0` and UB miscompilation at `-O2` on any cross-allocator method whose receiver carries a custom runtime allocator and whose method signature declares an unused/static `quote` allocator parameter, e.g. `std.sync.stm.Tx.write`)
- **Status**: `Resolved` (already fixed in `lower.rs` on `dev@08802892` via `ep_name` matching without `tail` fallback; regression-tested at O0/O2 in `fcu_backend_codegen_soundness_e2e`)
- **Affected Subsystem**: `compiler/fcu_iir/src/lower.rs` (`build_env_delivery_plan` lines 1041–1087 and 1115–1167)

## Authoritative `docs/` Citations

- `docs/memory-management/` & `AGENTS.md` §5:
  - Methods on runtime-dependent allocator types (`impl Tx<.A = A, .allocator = alloc>`) with additional method-level allocator parameters (`pub fn write(*self, tv: *TVar<T, .A = VA, .allocator = va>, value: T)`) must bind each runtime `quote` parameter to its exact corresponding clause argument, delivering `alloc` to `BodyIr`'s `alloc` local without conflating outer and inner allocator slots.

## Root Cause Analysis

In `compiler/fcu_iir/src/lower.rs:1041-1065`, when matching `self.body.env_params` against the method's `quote_tp_indices`:

```rust
let matched_tp_i = if self.body.env_params.len() == quote_tp_indices.len() {
    quote_tp_indices.get(i).map(|&(tp_i, _)| tp_i)
} else {
    let ep_name = self
        .body
        .locals
        .get(ep.local.0 as usize)
        .map(|l| l.name.0)
        .unwrap_or(u32::MAX);
    quote_tp_indices
        .iter()
        .find(|&&(_, name)| ep_name != u32::MAX && name == ep_name)
        .map(|&(tp_i, _)| tp_i)
        .or_else(|| {
            let tail = quote_tp_indices
                .len()
                .saturating_sub(self.body.env_params.len());
            quote_tp_indices.get(tail + i).map(|&(tp_i, _)| tp_i)
        })
};
```

For `Tx<.A = BudgetAlloc, .allocator = alloc>.write(tv: *TVar<i32, .A = SystemAllocator, .allocator = DefaultAllocator.default>, value: i32)`:
1. `quote_tp_indices` has 2 entries: `[alloc (index 0, *BudgetAlloc), va (index 1, DefaultAllocator.default)]`.
2. `self.body.env_params` has only 1 entry: `ep = { hole_id: 0, local: LocalIdx(3) }` (for `alloc`, because `va` is unused in the body of `Tx.write`).
3. `ep_name` fails to match by name (or is unnamed), so execution falls into `.or_else(...)` where `tail = 2 - 1 = 1`!
4. `quote_tp_indices.get(tail + 0)` returns **`va` (index 1, `DefaultAllocator.default`) instead of `alloc` (index 0, `Hole(0)`)**!
5. As a result, `prepared[0]` (`LocalIdx(3)`, `alloc`) is misclassified as `ParamTarget::DefaultAllocator`.
6. Then in loop `for slot in &self.shape.slots` (`lower.rs:1115-1166`), the real runtime slot `Hole(0): *BudgetAlloc` finds NO `ParamTarget::Hole(_)` in `prepared`, hits the `else` branch at line 1149, and creates a **brand-new orphan local `%local_19`** to receive LLVM parameter `%3` (`alloc.ref`)!
7. Meanwhile, the entire body of `Tx.write` still loads `alloc` from **`%local_3`** — which is **NEVER STORED TO** (uninitialized stack garbage)!

## Minimal Self-Contained Repro

File: `tmp/formals/deep-audit/round-84a05d05/w62_stm/w62_2f_stm_custom_alloc_min.fl`

```flurry
use std.mem.{AllocErr, Allocator, DefaultAllocator, Layout, RawBlock};
use std.sync.stm.{StmErr, TVar, Tx, atomically_bounded};

struct BudgetAlloc {
    remaining: usize,
}

impl Allocator for BudgetAlloc {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        if self.remaining.* == 0usize {
            return error AllocErr.OutOfMemory;
        }
        self.remaining.* = self.remaining.* - 1usize;
        DefaultAllocator.default.as(Allocator).allocate(layout)
    }

    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        if self.remaining.* == 0usize {
            return error AllocErr.OutOfMemory;
        }
        self.remaining.* = self.remaining.* - 1usize;
        DefaultAllocator.default.as(Allocator).allocate_zeroed(layout)
    }

    unsafe fn deallocate(*self, block: RawBlock) {
        DefaultAllocator.default.as(Allocator).deallocate(block);
    }

    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock {
        if self.remaining.* == 0usize {
            return error AllocErr.OutOfMemory;
        }
        self.remaining.* = self.remaining.* - 1usize;
        DefaultAllocator.default.as(Allocator).reallocate(block, new_layout)
    }
}

pub fn main() -> i32 {
    let tv0 = TVar<i32>.new(10);
    let p0 = tv0.ref;
    var alloc = BudgetAlloc { remaining: 100usize };
    let r = atomically_bounded<.A = BudgetAlloc, .allocator = alloc.ref>(
        0usize,
        |tx: *Tx<.A = BudgetAlloc, .allocator = alloc.ref>| -> !StmErr i32 {
            tx.write(p0, 42)!;
            42
        },
    ) match {
        v! => v,
        error _ => 99,
    };
    r
}
```

## Exact Expected vs Actual Output

On `luna-s1-wave18` (`dev@ba924ba9`):
- **Expected**: `BudgetAlloc` has `remaining = 100` (plenty of budget), `tx.write(p0, 42)` succeeds and commits, exiting with **`42`** at both `-O0` and `-O2`.
- **Actual**:
  - `CHECK=0`
  - Emitted LLVM IR of `Tx.write`:
    ```llvm
    define fastcc { i8, [1 x i8] } @_FL3MP3_stdM4_syncM3_stmI2_TxN5_write...(ptr %0, ptr %1, i32 %2, ptr nonnull %3) {
    entry:
      %local_19 = alloca ptr, align 8
      ...
      %local_3 = alloca ptr, align 8
      ...
      store ptr %3, ptr %local_19, align 8
      ...
    letpat_ok_1458:
      %load_318 = load ptr, ptr %local_3, align 8
      %call19 = call fastcc { i8, [3 x i64] } @...BudgetAlloc.allocate(ptr %load_318, { i64, i64 } %load_8)
    ```
  - Native execution:
    - **`O0=139` (`Segmentation fault`)** — dereferences uninitialized stack garbage in `%local_3`!
    - **`O2=99` (UB miscompilation)** — LLVM folds `load ptr, ptr %local_3` (`undef`/`poison`) into a false `error` return!

## Z3 Formal Proof Summary

Script: `tmp/formals/deep-audit/round-84a05d05/w62_union/verify_w62_soundness.py` (`check_0202_env_tail_mismatch`):
- Confirms `n_quote = 2, n_body_env = 1, i = 0 => tail + i = 1 != 0`, proving the tail heuristic maps outer `alloc` (index 0) onto inner `va` (index 1).

## Recommended Fix

1. Do **not** guess the `quote` type-parameter index using a `tail = quote_tp_indices.len() - body.env_params.len()` heuristic!
2. Record the exact clause parameter index (or `ep.hole_id` / `ep.decl` + param ordinal) directly on `body_ir::RuntimeEnvParam` during `fcu_elab` so `lower.rs` resolves `matched_tp_i` deterministically (and never confuses an outer `impl`'s `quote alloc` with an inner method's `quote va`).
3. Also add a `verify_iir_unit` invariant check asserting that no `IirInstView::LoadLocal` / `AddrOfLocal` references an `env_params`-originating local that is never initialized by an `IirEnvParam` or store!

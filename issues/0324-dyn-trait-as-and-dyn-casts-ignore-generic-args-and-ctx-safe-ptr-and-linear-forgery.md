# Issue 0324: `dyn Trait<...>` `.as(...)` and `.dyn(...)` Casts Ignore Generic Trait Arguments and `%c` Context Erasure (100%-Safe Arbitrary Pointer Forgery, `SIGSEGV`, and `Linear` Forgery)

- **Severity**: Sev-0 (Critical Type-System & Memory-Safety Soundness Breach)
- **Status**: Resolved on `swarm/fix-elab` (checked interface, generic trait arguments, and `%c` closure context preservation on `.as(...)` and `.dyn(...)` casts across `dyn Trait` / `*dyn Trait` / `%c *dyn Trait`, and removed unchecked `TraitObject` bypass in `validate_as_cast`)
- **Affected Subsystem**: `compiler/fcu_elab/src/exprs.rs:3767-3778` (`OwnedExprKind::Cast` / `already_same_dyn`) and `compiler/fcu_elab/src/exprs.rs:30259-30262` (`elaborate_dyn_cast_for_trait`)

## Authoritative `docs/` Citations

- `docs/traits/dynamic-interfaces.md:145-152`:
  > "c 为空时结果就是裸 dyn Reading；非空时环境随完整值交付。函数不能把返回类型无条件改为裸 dyn Reading。"
- `docs/traits/dynamic-interfaces.md:170-177`:
  > "1. 选择完整接口实例和主体实现，生成依赖替换。… 4. 检查主体交付方式及资源责任；若需额外环境，推导 `%c dyn Trait` 并交付它，拒绝悬空或目标擦除环境。… 6. 调用点使用同一描述检查实参与结果"

## Root Cause Analysis

1. **`.as(dyn Trait<...>)` (`compiler/fcu_elab/src/exprs.rs:3767-3778`)**:
   ```rust
   let already_same_dyn = match elab.pool().view(v_ty.core) {
       TermData::TraitObject { interface, .. } => interface == iface,
       TermData::ContextualClosure { signature, .. } => matches!(
           elab.pool().view(signature),
           TermData::TraitObject { interface, .. } if interface == iface
       ),
       _ => false,
   };
   if already_same_dyn {
       return Ok((v_e, target_ty));
   }
   ```
   `already_same_dyn` compares **only** `interface == iface` and:
   - **Completely ignores `trait_args`** (`args`): casting `dyn Producer<u64>` via `.as(dyn Producer<*i32>)` or `.as(dyn Producer<Ticket>)` is treated as a zero-cost identity cast and returns `(v_e, target_ty)` verbatim! Any subsequent dynamic method call executes the `Producer<u64>` vtable entry and reinterprets the returned `u64` bits as `*i32`, `Linear` `Ticket`, `str`, `dyn Other`, etc. in **100% safe Flurry**.
   - **Silently strips `%c` context**: casting `%c dyn Reading` (`TermData::ContextualClosure { signature: TraitObject { interface } }`) to bare `dyn Reading` (`TermData::TraitObject { interface }`) sets `already_same_dyn = true` and drops the capture environment qualifier.
2. **`.dyn(Trait<...>)` (`compiler/fcu_elab/src/exprs.rs:30259-30262`)**:
   ```rust
   && !matches!(
       elab.pool().view(subj_core),
       TermData::TraitObject { interface, .. } if interface == iface
   )
   ```
   When re-casting an existing `dyn Producer<u64>` via `d_u64.dyn(Producer<*i32>)`, the trait-goal discharge check is skipped solely because `interface == iface`, ignoring `trait_args`, causing `luna check` to falsely accept (`EXIT 0`) and `luna build` to ICE with `missing linked callee`.

## Minimal Self-Contained Repros

### Repro A: 100%-Safe Arbitrary 64-Bit Pointer Forgery + `SIGSEGV (139)` at `-O0` & `-O2`

(`tmp/formals/deep-audit/round-84a05d05/w96_wave36/w96_1a_dyn_as_generic_args_ptr_forgery.fl`)

```flurry
trait Producer where T {
    fn get(*self) -> T;
}

struct AddrSource {
    addr: u64,
}

impl Producer<u64> for AddrSource {
    fn get(*self) -> u64 {
        return self.*.addr;
    }
}

fn main() -> i32 {
    let src: AddrSource = AddrSource { addr: 0xDEAD_BEEFu64 };
    let d_u64: dyn Producer<u64> = src.dyn(Producer<u64>);
    let d_ptr: dyn Producer<*i32> = d_u64.as(dyn Producer<*i32>);
    let forged: *i32 = d_ptr.get();
    return forged.*;
}
```

### Repro B: 100%-Safe `Linear` Value Forgery

(`tmp/formals/deep-audit/round-84a05d05/w96_wave36/w96_1b_dyn_as_generic_args_linear_forgery.fl`)

```flurry
trait Producer where T {
    fn get(*self) -> T;
}

struct Ticket { code: u64 }
impl Linear for Ticket {}

fn consume(t: Ticket) -> i32 {
    let Ticket { code } = t;
    return code.as(i32);
}

struct RawU64 { val: u64 }
impl Producer<u64> for RawU64 {
    fn get(*self) -> u64 { return self.*.val; }
}

fn main() -> i32 {
    let s: RawU64 = RawU64 { val: 42u64 };
    let d_u64: dyn Producer<u64> = s.dyn(Producer<u64>);
    let d_lin: dyn Producer<Ticket> = d_u64.as(dyn Producer<Ticket>);
    let forged: Ticket = d_lin.get();
    return consume(forged);
}
```

### Repro C: `%c dyn Reading` Context Erasure via `.as(dyn Reading)`

(`tmp/formals/deep-audit/round-84a05d05/w96_wave36/w96_1e_ctx_dyn_as_plain_dyn_erasure.fl`)

```flurry
trait Reading { fn value(*self) -> i32; }

fn erase_context(r: %c dyn Reading) -> dyn Reading
where c: Type.vars.Closure
{
    return r.as(dyn Reading);
}
```

### Repro D: `.dyn(Producer<*i32>)` False Accept + LLVM Emitter ICE

(`tmp/formals/deep-audit/round-84a05d05/w96_wave36/w96_1c_dyn_op_generic_args_ptr_forgery.fl`): `d_u64.dyn(Producer<*i32>)` passes `luna check` (`EXIT 0`) and fails in CGU emission with `missing linked callee 1`.

## Exact Expected vs Actual Output

Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-perf2`, `dev@c0029b89`) with `--sysroot library`:

- **Expected**: All four repros MUST be rejected at `luna check` with a type-mismatch / invalid-cast diagnostic (generic trait arguments differ, or `%c` context cannot be erased to bare `dyn Trait`).
- **Actual**:
  - **Repro A (`w96_1a`)**: `luna check` -> `EXIT 0`; `luna build --opt-level 0` & `--opt-level 2` -> `EXIT 0`; execution: **`O0 = 139 (SIGSEGV)`**, **`O2 = 139 (SIGSEGV)`**.
  - **Repro B (`w96_1b`)**: `luna check` -> `EXIT 0`; execution: **`O0 = 42`**, **`O2 = 42`** (`Linear` `Ticket` fabricated from `u64`).
  - **Repro C (`w96_1e`)**: `luna check` -> `EXIT 0`; execution: **`O0 = 7`**, **`O2 = 7`** (`%c` silently erased).
  - **Repro D (`w96_1c`)**: `luna check` -> `EXIT 0`; `luna build` -> ICE `missing linked callee 1`.

## Formal Z3 Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w96_wave36/verify_w96_soundness.py` (`prove_0324_dyn_cast_ignores_trait_args_and_ctx`):
- Buggy rule (`src_iface == dst_iface`) admits **SAT** counterexamples for both `src_arg != dst_arg` and `src_has_ctx && !dst_has_ctx`.
- Fixed rule requiring exact `interface == iface`, equal/unifiable `trait_args`, and preserving `ContextualClosure` context (`src_has_ctx => dst_has_ctx` with matching context) is **UNSAT** for all unsound casts.

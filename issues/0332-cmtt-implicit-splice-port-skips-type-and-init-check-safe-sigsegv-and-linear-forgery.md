# Issue 0332: CMTT Implicit Splice Port Binding (`~<code>`) Skips Type Checking and `E2269` Init Checking — 100% Safe `u64 -> *i32` `SIGSEGV` and `Linear` Forgery

- **Severity**: Sev-0 (100% safe arbitrary type confusion — transmutes `u64` into `*i32` for arbitrary-address dereference `SIGSEGV` at both `-O0` and `-O2`, and transmutes `i32` into a `Linear` resource without constructing it!)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: Open on `dev@c0029b89` (`luna-s1-perf2`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/cmtt_elab.rs:502-541` (`elaborate_code_splice` implicit port lookup at line `525`: `else if let Some(cur_loc) = elab.locals.lookup_name(port.name)` binds ANY in-scope local matching `port.name` WITHOUT unifying `cur_loc`'s type against the declared port type in `expected_ctx` / `frag.context`, WITHOUT checking `check_local_initialized(cur_loc)`, and WITHOUT verifying that a valid default correspondence exists!)

## Authoritative Specification

- `docs/cmtt/contexts-and-substitution.md:28,45-52`:
  > 一致的局部改名不改变接口含义。但两个外部对象同型或同名，不意味着它们是同一个对象。替换必须保持接口声明的依赖，不能只逐项比较类型形状。
  > 默认接入按已经建立的绑定关联进行：引用保留的原绑定、模板授予的接口、pattern 成功上下文，以及 implicit quote 参数提供的对应。
  > 名字在相应接口作用域内用于解析。一旦身份确定，后来出现的同名变量不会自动替换它；相同类型也不提供这种替换依据。对应缺失或有歧义时必须补充显式映射，不能任选一个同型变量。
- `docs/program-verification/safety.md`: Safe CMTT code splicing MUST preserve strong typing and resource invariants for every bound port.

## Minimal Self-Contained Repros

### Repro A — `comptime fn` returning `< p: *i32 |- i32 >` spliced with `let p: u64 = 0xDEAD_BEEFu64` -> 100% safe `SIGSEGV` (`w98_1b_cmtt_implicit_port_type_confusion_sigsegv.fl`)

```flurry
comptime fn deref_code() -> < p: *i32 |- i32 > {
    '(p.*)
}

pub fn main() -> i32 {
    let p: u64 = 0xDEAD_BEEFu64;
    ~<deref_code()>
}
```

### Repro B — Local `const code: < p: *i32 |- i32 >` spliced with `let p: u64 = 0xDEAD_BEEFu64` -> 100% safe `SIGSEGV` (`w98_1c_cmtt_implicit_port_local_type_confusion_sigsegv.fl`)

```flurry
pub fn main() -> i32 {
    const code: < p: *i32 |- i32 > = '(p.*);
    let p: u64 = 0xDEAD_BEEFu64;
    ~<code>
}
```

### Repro C — `i32` transmuted into `Linear` `Ticket` via implicit CMTT splice port (`w98_1d_cmtt_implicit_port_linear_forgery.fl`)

```flurry
struct Ticket {
    code: i32,
}
impl Linear for Ticket {}

fn consume(t: Ticket) -> i32 {
    let Ticket { code } = t;
    code
}

comptime fn eat_ticket() -> < t: Ticket |- i32 > {
    '(consume(t))
}

pub fn main() -> i32 {
    let t: i32 = 42;
    ~<eat_ticket()>
}
```

## Expected vs Actual Output

- **Expected**: All three programs MUST be rejected at `luna check` (both for missing explicit substitution per `contexts-and-substitution.md:49` AND for type mismatch `expected *i32, found u64` / `expected Ticket, found i32`).
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` -> `luna-s1-perf2`, `--sysroot library`):
  - `w98_1b_cmtt_implicit_port_type_confusion_sigsegv.fl`:
    - `luna check`: **`exit 0`**
    - `--opt-level 0`: **`exit 139` (`SIGSEGV`)**, `--opt-level 2`: **`exit 139` (`SIGSEGV`)** — dereferences `0xDEAD_BEEF`!
  - `w98_1c_cmtt_implicit_port_local_type_confusion_sigsegv.fl`:
    - `luna check`: **`exit 0`**
    - `--opt-level 0`: **`exit 139` (`SIGSEGV`)**, `--opt-level 2`: **`exit 139` (`SIGSEGV`)**
  - `w98_1d_cmtt_implicit_port_linear_forgery.fl`:
    - `luna check`: **`exit 0`**
    - `--opt-level 0`: **`exit 42`**, `--opt-level 2`: **`exit 42`** — forges `Linear` `Ticket { code: 42 }` directly from `let t: i32 = 42`!

## Root Cause Analysis

In `compiler/fcu_elab/src/cmtt_elab.rs`:
1. Lines `460-472` validate port types (`unify_expected(elab, exp_ty, val_ty, span)`) ONLY for **explicit** substitutions `~[p = x]<code>` (`for sub in subs`).
2. When `subs` is empty (`~<code>`), lines `502-541` iterate over `frag.ports` and hit the `else if` fallback at lines `525-529`:
   ```rust
   } else if let Some(cur_loc) = elab.locals.lookup_name(port.name) {
       effective_bindings.push(PortBinding {
           port: port.name,
           local: cur_loc,
       });
   }
   ```
3. This branch performs **ZERO type unification** between `elab.current_local_ty(cur_loc)` (`u64` / `i32`) and the port's required type in `frag.context` / `expected_ctx` (`*i32` / `Ticket`), performs **ZERO** `check_local_initialized(cur_loc, span)` check, and bypasses `contexts-and-substitution.md:49` by capturing an arbitrary unrelated local that merely shares the identifier name.
4. `splice_body_fragment` then blindly substitutes `cur_loc`'s `LocalIdx` into the fragment's AST/IR where `*i32` or `Ticket` was expected; LLVM lowers `u64` / `i32` straight into the dereference / `consume` call!

## Formal Z3 Verification

Proven in `tmp/formals/deep-audit/round-84a05d05/w98_wave38/verify_w98_soundness.py` (`T1a`/`T1b`):
- `T1a` (`SAT`): with `explicit_sub = False, name_matches = True, port_ty = PtrI32, caller_local_ty = U64`, current splice accepts type confusion.
- `T1b` (`UNSAT`): unifying `port_ty == caller_local_ty` on implicit port bindings eliminates type confusion.

## Recommended Fix

In `compiler/fcu_elab/src/cmtt_elab.rs:525-540`:
1. Look up the port's declared type from `frag.context` (matching `port.fragment_local`) / `expected_ctx`.
2. Enforce `elab.check_local_initialized(cur_loc, span)?;` and `crate::exprs::unify_expected(elab, elab.current_local_ty(cur_loc), port_ty, span)?;` before pushing `PortBinding { port: port.name, local: cur_loc }`.
3. Per `docs/cmtt/contexts-and-substitution.md:47-50`, restrict implicit name capture to legitimate default correspondences (template-granted ports, pattern-bound contexts, implicit quote parameters) rather than arbitrary lexically shadowing locals.

# Issue 0325: Omitted Struct Fields with Declared Default Values Emit Zeroed `emit_unit` Instead of Evaluating the Default Expression (100%-Safe Null-Pointer `SIGSEGV` and `Linear` Forgery)

- **Severity**: Sev-0 (Critical Soundness & Semantic Miscompilation Breach)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `e8c9a978`. Originally: Open on `dev@c0029b89` (`luna-s1-perf2`)
- **Affected Subsystem**: `compiler/fcu_elab/src/exprs.rs:13414-13431` (struct literal elaboration for omitted fields with default initializers)

## Authoritative `docs/` Citations

- `docs/type/user-defined-types/structs.md:26-30`:
  > "每个字段必须有唯一初始化来源：显式输入优先，否则使用声明默认表达式；两者都没有则拒绝，不自动填零或调用默认 trait。
  > 按字段声明顺序处理初始化。每个字段先选择实际来源，再求值并按字段类型检查/适配。显式输入覆盖默认值时，默认表达式不执行。
  > 默认表达式在每次实际需要的构造中求值一次，不因定义中只有一份文本就跨实例共享结果。"
- `docs/type/user-defined-types/structs.md:178`:
  > "C 的省略初始化规则也不能作为 Flurry 补零依据；Zig 有声明默认字段值。"

## Root Cause Analysis

In `compiler/fcu_elab/src/exprs.rs:13414-13431`, when elaborating a struct construction `S { ... }` and a declared field `f` is omitted from the literal:

```rust
let has_default =
    struct_hir_defaults.get(fi).copied().unwrap_or(false);
if !has_default
    && hdr.kind == DeclKind::Struct
    && !elab.undo.in_speculative_probe()
{
    ...
    return Err(ElabError::Failed(diag));
}
ir_fields.push(elab.body.emit_unit(f_exp, range));
```

When `has_default == true`, elaboration suppresses the missing-field error (`E2270`), **never elaborates or evaluates the field's declared default expression**, and instead pushes `elab.body.emit_unit(f_exp, range)`! In LLVM codegen, `Unit` typed as `f_exp` lowers to `zeroinitializer` / `const_null`:

1. Non-zero scalar defaults (`magic: i32 = 42`) silently initialize to `0`.
2. Non-null pointer defaults (`ptr: *i32 = TARGET.ref`) silently initialize to **NULL (`0x0`)**, causing 100%-safe `SIGSEGV` / LLVM UB upon dereference.
3. `Linear` field defaults (`t: Ticket = make_ticket()`) fabricate a zeroed `Linear` value **without ever executing `make_ticket()`**, completely bypassing linearity invariants and side effects.
4. Note also that `hdr.kind == DeclKind::Struct` skips the check for `Union` constructions even when `!has_default`.

## Minimal Self-Contained Repros

### Repro A: 100%-Safe NULL Pointer Deref (`SIGSEGV` at `-O0`, UB `232` at `-O2`) + Silent Zeroing of `magic = 42`

(`tmp/formals/deep-audit/round-84a05d05/w96_wave36/w96_11a_struct_default_field_null_ptr_sigsegv.fl`)

```flurry
static TARGET: i32 = 99;

struct WithDefaults {
    magic: i32 = 42,
    ptr: *i32 = TARGET.ref,
}

fn main() -> i32 {
    let w: WithDefaults = WithDefaults {};
    return w.magic + w.ptr.*;
}
```

### Repro B: 100%-Safe `Linear` Value Fabrication Without Calling Default Producer

(`tmp/formals/deep-audit/round-84a05d05/w96_wave36/w96_11b_struct_default_field_linear_forgery.fl`)

```flurry
static CREATED: i32 = 0;

struct Ticket {
    id: i32,
}
impl Linear for Ticket {}

fn make_ticket() -> Ticket {
    CREATED = CREATED + 1;
    return Ticket { id: 77 };
}

fn consume(t: Ticket) -> i32 {
    let Ticket { id } = t;
    return id;
}

struct Holder {
    t: Ticket = make_ticket(),
}

fn main() -> i32 {
    let h: Holder = Holder {};
    let Holder { t } = h;
    let id: i32 = consume(t);
    return CREATED * 100 + id;
}
```

## Exact Expected vs Actual Output

Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-perf2`, `dev@c0029b89`) with `--sysroot library`:

- **Repro A (`w96_11a`)**:
  - **Expected**: `w.magic == 42`, `w.ptr == TARGET.ref` (`*w.ptr == 99`), exit code `141` (`42 + 99`).
  - **Actual**: `luna check` -> `EXIT 0`; `luna build --opt-level 0/2` -> `EXIT 0`; execution: **`O0 = 139 (SIGSEGV)`**, **`O2 = 232`** (O0-vs-O2 divergence from NULL deref UB!).
- **Repro B (`w96_11b`)**:
  - **Expected**: `make_ticket()` runs once (`CREATED == 1`, `id == 77`), exit code `177`.
  - **Actual**: `luna check` -> `EXIT 0`; execution: **`O0 = 0`**, **`O2 = 0`** (`make_ticket()` never called; zeroed `Linear` `Ticket` fabricated!).

## Formal Z3 Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w96_wave36/verify_w96_soundness.py` (`prove_0325_struct_default_field_emits_unit`):
- Buggy lowering (`emitted_val == 0 && !default_side_effect_ran`) yields **SAT** counterexamples for both NULL pointer fabrication (`0`) and unconstructed `Linear` values (`default_side_effect_ran = False`).
- Fixed lowering (elaborating and evaluating each omitted field's declared default expression in declaration order, instantiated with the struct's type/clause arguments) is **UNSAT** for both violations.
